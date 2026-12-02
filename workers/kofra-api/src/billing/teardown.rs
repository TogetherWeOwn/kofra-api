//! Journey fixture teardown, before its erase (`crate::journey_teardown`).
//! A journey fixture pays in Stripe test mode, which leaves a test
//! subscription and billing records; the fixture erase refuses a workspace
//! with billing records. This ends each workspace's test subscription and
//! deletes its billing records, so the normal erase can run.
//!
//! Test mode only: with a live key it refuses before reading anything else.
//! The caller has checked that every member of these workspaces is a journey
//! fixture; each delete repeats that check, so a workspace that gained
//! another member keeps its records.

use kofra_store::{Db, Stmt, Value};
use serde::Deserialize;
use serde_json::json;
use worker::Env;

use super::{BillingResult, Fault, db, stripe_config};

/// The deletes, children first (`journey-teardown.sql`).
const DELETES: &str = include_str!("journey-teardown.sql");

/// The statements of [`DELETES`]: each ends with `;` at a line end; comment
/// lines are dropped.
fn deletes() -> impl Iterator<Item = String> {
    DELETES
        .split(";\n")
        .map(|part| {
            part.lines()
                .filter(|line| !line.starts_with("--"))
                .collect::<Vec<_>>()
                .join("\n")
        })
        .filter(|sql| !sql.trim().is_empty())
}

#[derive(Deserialize)]
struct Subscription {
    status: String,
}

#[derive(Deserialize)]
struct SubscriptionItem {
    id: String,
}

#[derive(Deserialize)]
struct SubscriptionList {
    data: Vec<SubscriptionItem>,
    has_more: bool,
}

/// The member-set condition of the workspace close, on `?1` (the workspace)
/// and `?2` (the journey address pattern): at least one member, and every
/// member an account whose address matches (a member without an account row
/// does not match). `journey-teardown.sql` repeats it in each delete; keep
/// them the same.
const ONLY_JOURNEY: &str = "EXISTS (SELECT 1 FROM api_members WHERE workspace_id = ?1) \
     AND NOT EXISTS (SELECT 1 FROM api_members AS m WHERE m.workspace_id = ?1 \
       AND NOT EXISTS (SELECT 1 FROM account_users AS u \
         WHERE u.id = m.user_id AND u.email_key LIKE ?2))";

/// A Stripe subscription is over (nothing more can be charged).
fn ended(status: &str) -> bool {
    matches!(status, "canceled" | "incomplete_expired")
}

/// Ends `sub` in Stripe test mode and confirms it is over.
async fn end_subscription(stripe: &super::stripe::Stripe, sub: &str) -> BillingResult<bool> {
    if !super::stripe::object_id(sub, "sub_") {
        return Err(Fault::Unavailable);
    }
    let path = format!("/subscriptions/{sub}");
    // A subscription Stripe no longer has is over.
    let Some(current) = stripe.get_existing::<Subscription>(&path).await? else {
        return Ok(false);
    };
    if ended(&current.status) {
        return Ok(false);
    }
    let after: Subscription = stripe.delete(&path).await?;
    if !ended(&after.status) {
        return Err(Fault::Unavailable);
    }
    Ok(true)
}

/// Ends the test-mode Stripe state of `workspaces` and deletes their billing
/// records. Answers the counts. For each workspace, in order:
///
/// 1. Close it, in one statement that also requires every member to be a
///    journey fixture (members are only ever added when a workspace is
///    created; a closed one serves no request).
/// 2. Take its billing lease, so no checkout or webhook runs alongside.
/// 3. List every Checkout session and subscription of its Stripe customer:
///    expire open sessions, end every subscription and confirm it is over.
///    Anything Stripe cannot list or confirm keeps every record.
/// 4. Delete the records, guarded again; a skipped account delete is a
///    conflict, never a success.
pub(crate) async fn journey(
    env: &Env,
    database: &impl Db,
    workspaces: &[String],
) -> BillingResult<serde_json::Value> {
    let journey = format!(
        "{}_%@{}",
        kofra_account::email::JOURNEY_PREFIX,
        kofra_account::email::FIXTURE_DOMAIN
    );
    let guard = |workspace: &str| vec![Value::from(workspace), Value::from(journey.as_str())];
    let mut ended_count = 0_u64;
    let mut deleted = 0_u64;
    for workspace in workspaces {
        let closed = db::run(
            database,
            &format!("UPDATE api_workspaces SET state = 'closed' WHERE id = ?1 AND {ONLY_JOURNEY}"),
            guard(workspace),
        )
        .await?;
        if closed.changes != 1 {
            return Err(Fault::Conflict);
        }
        if db::account(database, workspace).await?.is_none() {
            continue;
        }
        // Stripe settings only for a workspace with billing records: a
        // fixture that never paid needs none.
        let stripe = stripe_config(env)?;
        if stripe.live {
            return Err(Fault::BadConfig("test-mode Stripe keys"));
        }
        let lease = db::Lease::acquire(database, workspace).await?;
        let cleared = async {
            let row = db::account(database, workspace)
                .await?
                .ok_or(Fault::Unavailable)?;
            // Every Stripe object of the workspace's customer, not only the
            // ones the records name: a create whose answer was lost left none
            // there. Anything Stripe cannot list in full keeps the records.
            let mut ended = 0_u64;
            if let Some(customer) = row.opt_text("customer_id")? {
                if !super::stripe::object_id(&customer, "cus_") {
                    return Err(Fault::Unavailable);
                }
                let sessions: super::sessions::SessionList = stripe
                    .get(&format!("/checkout/sessions?customer={customer}&limit=100"))
                    .await?;
                if sessions.has_more {
                    return Err(Fault::Unavailable);
                }
                for session in sessions.data {
                    if session.client_reference_id.as_deref() != Some(workspace.as_str()) {
                        return Err(Fault::Unavailable);
                    }
                    if session.status == "open" {
                        let expired: super::sessions::Checkout = stripe
                            .post(
                                &format!("/checkout/sessions/{}/expire", session.id),
                                &[],
                                None,
                            )
                            .await?;
                        if expired.status != "expired" {
                            return Err(Fault::Unavailable);
                        }
                    }
                }
                let subscriptions: SubscriptionList = stripe
                    .get(&format!(
                        "/subscriptions?customer={customer}&status=all&limit=100"
                    ))
                    .await?;
                if subscriptions.has_more {
                    return Err(Fault::Unavailable);
                }
                for sub in subscriptions.data {
                    if end_subscription(&stripe, &sub.id).await? {
                        ended += 1;
                    }
                }
            } else if row.opt_text("subscription_id")?.is_some()
                || row.opt_text("checkout_id")?.is_some()
            {
                // A session or subscription always has a stored customer.
                return Err(Fault::Unavailable);
            }
            let mut args = guard(workspace);
            args.push(Value::from(lease.token()));
            args.push(Value::from(super::now()));
            let statements: Vec<Stmt> = deletes().map(|sql| Stmt::new(sql, args.clone())).collect();
            let results = database.batch(&statements).await?;
            // The last statement deletes the account (and with it the lease).
            if results.last().is_none_or(|done| done.changes != 1) {
                return Err(Fault::Conflict);
            }
            Ok((ended, results.iter().map(|done| done.changes).sum::<u64>()))
        }
        .await;
        // Releases the lease on every path (a no-op once the row is gone).
        let (ended, rows) = lease.finish(cleared).await?;
        ended_count += ended;
        deleted += rows;
    }
    Ok(json!({ "subscriptions_ended": ended_count, "billing_rows_deleted": deleted }))
}

#[cfg(test)]
mod tests {
    #[test]
    fn eight_deletes_children_first() {
        let tables: Vec<String> = super::deletes()
            .map(|sql| sql.split_whitespace().nth(2).unwrap_or_default().to_owned())
            .collect();
        assert_eq!(
            tables,
            [
                "billing_meter_delivery",
                "billing_meter_reports",
                "billing_usage_periods",
                "billing_storage_daily",
                "billing_lifecycle_jobs",
                "billing_customer_actions",
                "billing_checkout_consent",
                "billing_accounts"
            ]
        );
    }
}
