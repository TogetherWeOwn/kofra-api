use kofra_store::{Db, Row};
use serde::Deserialize;
use worker::Env;

use super::{BillingResult, Fault, Plan, db, ended, now, policy::Policy, stripe, stripe_config};

const DAY: i64 = 86_400;

pub(super) const PENDING_ACTION_SQL: &str = "SELECT kind FROM billing_customer_actions
    WHERE workspace_id = ?1 AND subscription_id = ?2
      AND manual_review IS NOT 0 LIMIT 1";

pub(super) async fn status(
    db: &impl Db,
    workspace: &str,
    account: Option<&Row>,
    policy: &Policy,
) -> BillingResult<serde_json::Value> {
    let Some(row) = account else {
        return Ok(serde_json::json!({"cancel": false, "withdraw": false, "pending": false}));
    };
    let status = row.text("status")?;
    let started = row.opt_u64("contract_started_at")?.is_some();
    let can_cancel = row.opt_text("subscription_id")?.is_some() && cancelable(&status, started);
    let ends_at = row
        .opt_u64("cancellation_scheduled_at")?
        .and_then(|at| i64::try_from(at).ok())
        .filter(|&at| super::visible_end(&status, at, now()));
    let pending = if ends_at.is_some() && !ended(&status) {
        true
    } else if let Some(subscription) = row.opt_text("subscription_id")? {
        db::one(
            db,
            PENDING_ACTION_SQL,
            vec![workspace.into(), subscription.into()],
        )
        .await?
        .is_some()
    } else {
        false
    };
    Ok(serde_json::json!({
        "cancel": can_cancel,
        "withdraw": can_cancel && can_withdraw(row, policy)?,
        "pending": pending,
        "ends_at": ends_at,
    }))
}

fn cancelable(status: &str, started: bool) -> bool {
    !ended(status)
        && !matches!(status, "none" | "checkout_pending")
        && (status != "card_missing" || started)
}

fn can_withdraw(row: &Row, policy: &Policy) -> BillingResult<bool> {
    let start = row
        .opt_u64("contract_started_at")?
        .and_then(|time| i64::try_from(time).ok());
    Ok(within_refund_window(
        start,
        policy.refund_window_days,
        now(),
    ))
}

fn within_refund_window(start: Option<i64>, window_days: i64, clock: i64) -> bool {
    start.is_some_and(|start| clock >= start && clock - start <= window_days * DAY)
}

fn committed_end(
    interval: &str,
    contract_start: i64,
    period_start: i64,
    period_end: i64,
    clock: i64,
) -> BillingResult<Option<i64>> {
    if interval == "year" && period_start != contract_start {
        return Ok(None);
    }
    if period_end <= clock {
        return Err(Fault::Unavailable);
    }
    Ok(Some(period_end))
}

pub(super) async fn request(
    db: &impl Db,
    env: &Env,
    workspace: &str,
    owner: &str,
    kind: &str,
    policy: &Policy,
) -> BillingResult<serde_json::Value> {
    let lease = db::Lease::acquire(db, workspace).await?;
    let outcome = async {
        let row = db::account(db, workspace).await?.ok_or(Fault::NotFound)?;
        let subscription = row.opt_text("subscription_id")?.ok_or(Fault::Conflict)?;
        let started = row.opt_u64("contract_started_at")?.is_some();
        if !cancelable(&row.text("status")?, started)
            || (kind == "withdraw" && !can_withdraw(&row, policy)?)
        {
            return Err(Fault::Conflict);
        }
        let scheduled = if kind == "cancel"
            && !can_withdraw(&row, policy)?
            && row.opt_u64("contract_started_at")?.is_some()
        {
            schedule_end(&lease, env, &row, &subscription).await?
        } else {
            false
        };
        // Recorded last: `status` reports a recorded request as received, so one that failed at
        // Stripe must leave no record.
        lease
            .record_customer_action(&subscription, owner, kind, !scheduled)
            .await?;
        Ok(serde_json::json!({"received": true}))
    }
    .await;
    lease.finish(outcome).await
}

#[derive(Deserialize)]
struct RemoteSubscription {
    id: String,
    customer: String,
    livemode: bool,
    #[serde(deserialize_with = "Option::deserialize")]
    cancel_at: Option<i64>,
    items: RemoteItems,
}
#[derive(Deserialize)]
struct RemoteItems {
    data: Vec<RemoteItem>,
    has_more: bool,
}
#[derive(Deserialize)]
struct RemoteItem {
    price: RemotePrice,
    current_period_start: i64,
    current_period_end: i64,
}
#[derive(Deserialize)]
struct RemotePrice {
    id: String,
}

async fn schedule_end(
    lease: &db::Lease<'_, impl Db>,
    env: &Env,
    row: &Row,
    subscription: &str,
) -> BillingResult<bool> {
    let stripe = stripe_config(env)?;
    let customer = row.text("customer_id")?;
    if !stripe::object_id(subscription, "sub_") || !stripe::object_id(&customer, "cus_") {
        return Err(Fault::Unavailable);
    }
    let path = format!("/subscriptions/{subscription}");
    let current: RemoteSubscription = stripe.get(&path).await?;
    if current.id != subscription
        || current.customer != customer
        || current.livemode != stripe.live
        || current.items.has_more
    {
        return Err(Fault::Unavailable);
    }
    let base_id = row.text("base_price_id")?;
    let base = current
        .items
        .data
        .iter()
        .find(|item| item.price.id == base_id)
        .ok_or(Fault::Unavailable)?;
    let plan = Plan::from_row(row)?;
    let Some(end) = committed_end(
        plan.interval(),
        row.i64("contract_started_at")?,
        base.current_period_start,
        base.current_period_end,
        now(),
    )?
    else {
        return Ok(false);
    };
    if current.cancel_at != Some(end) {
        let end_value = end.to_string();
        // No idempotency key: Stripe repeats its first answer to a known key for at least a day.
        // If the plan was resumed since then, that answer names an end date that is gone.
        let changed: RemoteSubscription = stripe
            .post(&path, &[("cancel_at", &end_value)], None)
            .await?;
        if changed.id != subscription
            || changed.customer != customer
            || changed.livemode != stripe.live
            || changed.cancel_at != Some(end)
        {
            return Err(Fault::Unavailable);
        }
    }
    lease
        .update("cancellation_scheduled_at = ?4", vec![end.into()])
        .await?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_standing_subscription_can_be_canceled() {
        for status in ["active", "past_due", "unpaid", "suspended"] {
            assert!(cancelable(status, true), "{status}");
            assert!(cancelable(status, false), "{status}");
        }
        assert!(cancelable("card_missing", true), "card_missing started");
        assert!(!cancelable("card_missing", false), "card_missing unstarted");
        for status in ["none", "checkout_pending", "canceled", "incomplete_expired"] {
            assert!(!cancelable(status, true), "{status}");
            assert!(!cancelable(status, false), "{status}");
        }
    }

    #[test]
    fn withdrawal_is_open_for_the_refund_window_from_the_contract_start() {
        assert!(within_refund_window(Some(100), 14, 100));
        assert!(within_refund_window(Some(100), 14, 100 + 14 * DAY));
        assert!(!within_refund_window(Some(100), 14, 100 + 14 * DAY + 1));
        assert!(!within_refund_window(Some(100), 14, 99));
        assert!(!within_refund_window(None, 14, 100));
    }

    #[test]
    fn a_cancellation_outside_the_refund_window_runs_to_the_end_of_the_paid_period() {
        let end = |interval, period_start, period_end| {
            committed_end(interval, 100, period_start, period_end, 150).unwrap()
        };
        assert_eq!(end("month", 100, 200), Some(200));
        assert_eq!(end("month", 160, 260), Some(260));
        assert_eq!(end("year", 100, 400), Some(400));
        assert_eq!(end("year", 400, 700), None);
        assert!(committed_end("month", 100, 100, 150, 150).is_err());
        assert!(committed_end("month", 100, 100, 120, 150).is_err());
    }

    #[test]
    fn remote_subscription_requires_explicit_nullable_cancel_at_and_rejects_repeated_keys() {
        let base = |cancel_field: &str| {
            format!(
                r#"{{
                    "id": "sub_fixture",
                    "customer": "cus_fixture",
                    "livemode": false,
                    {cancel_field}
                    "items": {{
                        "data": [{{
                            "price": {{"id": "price_base"}},
                            "current_period_start": 100,
                            "current_period_end": 200
                        }}],
                        "has_more": false
                    }}
                }}"#
            )
        };
        let null_sub: RemoteSubscription =
            serde_json::from_str(&base(r#""cancel_at": null,"#)).unwrap();
        assert_eq!(null_sub.cancel_at, None);
        let set_sub: RemoteSubscription =
            serde_json::from_str(&base(r#""cancel_at": 200,"#)).unwrap();
        assert_eq!(set_sub.cancel_at, Some(200));
        assert!(serde_json::from_str::<RemoteSubscription>(&base("")).is_err());
        assert!(
            serde_json::from_str::<RemoteSubscription>(&base(r#""cancel_at": "200","#)).is_err()
        );
        assert!(
            serde_json::from_str::<RemoteSubscription>(&base(
                r#""cancel_at": null, "cancel_at": 200,"#
            ))
            .is_err()
        );
    }
}
