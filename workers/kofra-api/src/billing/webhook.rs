use super::funding::{self, Invoice};
use kofra_store::{Db, Row};
use serde::Deserialize;
use serde_json::Value;
use std::ops::Range;
use worker::Env;

use super::{
    BillingResult, Fault, Plan, db, ended, now,
    policy::{Policy, Terms},
    sessions, stripe, stripe_config,
};
use crate::Plain;

#[derive(Deserialize)]
struct Event {
    id: String,
    created: i64,
    livemode: bool,
    #[serde(rename = "type")]
    kind: String,
    data: EventData,
}

#[derive(Deserialize)]
struct EventData {
    object: Value,
    #[serde(default)]
    previous_attributes: Value,
}

enum Signal<'a> {
    Checkout(&'a str),
    Subscription(&'a str),
    Customer,
}

impl Event {
    fn parse(
        key: &str,
        signature: &str,
        raw: &[u8],
        live: bool,
        clock: i64,
    ) -> BillingResult<Self> {
        if !stripe::verify(key.as_bytes(), signature, raw, clock) {
            return Err(Fault::Invalid);
        }
        let event: Self = serde_json::from_slice(raw).map_err(|_| Fault::Invalid)?;
        if event.livemode != live
            || !stripe::object_id(&event.id, "evt_")
            || !(1..=clock + 300).contains(&event.created)
        {
            return Err(Fault::Invalid);
        }
        Ok(event)
    }

    fn signal(&self) -> BillingResult<Option<(&str, Signal<'_>)>> {
        let object = &self.data.object;
        let customer = object["customer"].as_str();
        let (customer, signal) = match self.kind.as_str() {
            "checkout.session.completed" | "checkout.session.expired" => (
                customer,
                Signal::Checkout(
                    object["id"]
                        .as_str()
                        .filter(|id| stripe::checkout_id(id, self.livemode))
                        .ok_or(Fault::Invalid)?,
                ),
            ),
            "customer.subscription.updated" | "customer.subscription.deleted" => (
                customer,
                Signal::Subscription(
                    object["id"]
                        .as_str()
                        .filter(|id| stripe::object_id(id, "sub_"))
                        .ok_or(Fault::Invalid)?,
                ),
            ),
            "invoice.paid" | "invoice.payment_failed" => {
                let parent = &object["parent"]["subscription_details"]["subscription"];
                let Some(id) = parent.as_str().or_else(|| object["subscription"].as_str()) else {
                    return Ok(None);
                };
                if !stripe::object_id(id, "sub_") {
                    return Err(Fault::Invalid);
                }
                (customer, Signal::Subscription(id))
            }
            "customer.updated" => (object["id"].as_str(), Signal::Customer),
            "customer.source.deleted"
            | "payment_method.detached"
            | "source.canceled"
            | "source.chargeable"
            | "source.failed" => {
                // Detachment can clear the customer on the event object.
                let previous = self.data.previous_attributes["customer"].as_str();
                let Some(customer) = previous.or(customer) else {
                    return Ok(None);
                };
                (Some(customer), Signal::Customer)
            }
            _ => return Ok(None),
        };
        let customer = customer
            .filter(|id| stripe::object_id(id, "cus_"))
            .ok_or(Fault::Invalid)?;
        Ok(Some((customer, signal)))
    }
}

pub(super) async fn handle(
    env: &Env,
    database: &impl Db,
    request: &Plain,
    policy: &Policy,
) -> BillingResult<Option<Value>> {
    let stripe = stripe_config(env)?;
    let mut signatures = request
        .headers
        .iter()
        .filter(|(name, _)| name.eq_ignore_ascii_case("stripe-signature"));
    let (_, signature) = signatures.next().ok_or(Fault::Invalid)?;
    if signatures.next().is_some() {
        return Err(Fault::Invalid);
    }
    let event = Event::parse(
        &stripe.webhook_secret,
        signature,
        &request.body,
        stripe.live,
        now(),
    )?;
    let Some((customer, signal)) = event.signal()? else {
        return Ok(None);
    };
    let record = db::one(
        database,
        "INSERT INTO billing_webhook_events (id, received_at) VALUES (?1, ?2)
         ON CONFLICT(id) DO UPDATE SET id = excluded.id RETURNING processed_at",
        vec![(&event.id).into(), now().into()],
    )
    .await?
    .ok_or(Fault::Unavailable)?;
    if record.opt_u64("processed_at")?.is_some() {
        return Ok(None);
    }
    if let Some(row) = db::one(
        database,
        "SELECT workspace_id, subscription_id, attempt_id FROM billing_accounts WHERE customer_id = ?1",
        vec![customer.into()],
    )
    .await?
    // A checkout links its subscription before it reads Stripe, so it sees this change itself.
    .filter(|row| {
        !matches!(signal, Signal::Customer) || !matches!(row.opt_text("subscription_id"), Ok(None))
    }) {
        let workspace = row.text("workspace_id")?;
        // Asked before the lease is taken, so that a sale never waits for the answer.
        let expired = match &signal {
            Signal::Subscription(id) if awaits_link(&row)? => Some(
                expired_checkout(&stripe, id, customer, &workspace)
                    .await?
                    .ok_or(Fault::Unavailable)?,
            ),
            _ => None,
        };
        let lease = db::Lease::acquire(database, &workspace).await?;
        let outcome = reconcile(
            &lease,
            &stripe,
            customer,
            signal,
            expired.as_ref(),
            policy,
            &event,
        )
        .await;
        let paid = match &outcome {
            Ok(()) if super::self_serve(env) => lease.mark_paid_counted().await,
            _ => Ok(None),
        };
        if let Ok(Some(plan)) = &paid {
            crate::funnel::count(env, crate::funnel::Step::Paid, plan.as_deref());
        }
        let outcome = match (outcome, paid) {
            (Ok(()), Err(err)) => Err(err),
            (outcome, _) => outcome,
        };
        lease.finish(outcome).await?;
    }
    // Stripe retries a non-2xx response. Reconciliation reads current Stripe
    // state under the workspace lease, so a crash before this mark is safe.
    db::run(
        database,
        "UPDATE billing_webhook_events SET processed_at = ?2
        WHERE id = ?1 AND processed_at IS NULL",
        vec![event.id.into(), now().into()],
    )
    .await?;
    Ok(None)
}

fn awaits_link(row: &Row) -> BillingResult<bool> {
    Ok(row.opt_text("subscription_id")?.is_none() && row.opt_text("attempt_id")?.is_some())
}

/// `expired` is the checkout that made the signal's subscription, if Stripe showed that its
/// first payment expired. The account may have moved on since, so the leased row decides.
/// Stripe lets a session's metadata be edited but not its ID, so both must differ from the
/// open checkout.
async fn reconcile(
    lease: &db::Lease<'_, impl Db>,
    stripe: &stripe::Stripe,
    customer: &str,
    signal: Signal<'_>,
    expired: Option<&sessions::Checkout>,
    policy: &Policy,
    event: &Event,
) -> BillingResult<()> {
    let row = db::account(lease.db, lease.workspace)
        .await?
        .ok_or(Fault::Unavailable)?;
    let linked_sub = row.opt_text("subscription_id")?;
    let linked_checkout = row.opt_text("checkout_id")?;
    let attempt = row.opt_text("attempt_id")?;
    let subscription_id = match signal {
        Signal::Customer => {
            let Some(id) = linked_sub else {
                return Ok(());
            };
            if row.opt_text("customer_id")?.as_deref() != Some(customer) {
                return Ok(());
            }
            id
        }
        Signal::Subscription(id) if linked_sub.as_deref() == Some(id) => id.to_owned(),
        Signal::Subscription(_) if awaits_link(&row)? => {
            let superseded = expired.zip(linked_checkout).is_some_and(|(made_by, open)| {
                made_by.id != open && made_by.metadata.kofra_attempt != attempt
            });
            if superseded && row.opt_text("customer_id")?.as_deref() == Some(customer) {
                return Ok(());
            }
            return Err(Fault::Unavailable);
        }
        Signal::Subscription(_) => return Ok(()),
        Signal::Checkout(id) => {
            let Some(attempt) = attempt else {
                return Ok(());
            };
            if linked_checkout
                .as_deref()
                .is_some_and(|linked| linked != id)
            {
                return Ok(());
            }
            let session = sessions::get_checkout(stripe, id).await?;
            if session.metadata.kofra_attempt.as_deref() != Some(&attempt) {
                return Ok(());
            }
            session.check(stripe.live, customer, lease.workspace, &attempt)?;
            if session.status == "expired" && linked_sub.is_none() {
                let (set, params) = sessions::reset_checkout();
                return lease.update(set, params).await;
            }
            if session.status != "complete" {
                return Err(Fault::Unavailable);
            }
            if db::one(lease.db, "SELECT attempt_id FROM billing_checkout_consent WHERE attempt_id = ?1 AND workspace_id = ?2",
                vec![attempt.into(), lease.workspace.into()]).await?.is_none() {
                return Err(Fault::Unavailable);
            }
            let sub = session
                .subscription
                .filter(|id| stripe::object_id(id, "sub_"))
                .ok_or(Fault::Unavailable)?;
            if linked_sub.as_deref().is_some_and(|linked| linked != sub) {
                return Err(Fault::Conflict);
            }
            lease
                .update(
                    "checkout_id = ?4, subscription_id = ?5",
                    vec![id.into(), (&sub).into()],
                )
                .await?;
            sub
        }
    };
    let plan = Plan::from_row(&row)?;
    let sub = get_subscription(stripe, &subscription_id, customer).await?;
    if sub.status != "active" {
        let status = match sub.status.as_str() {
            "past_due" => "past_due",
            "unpaid" => "unpaid",
            "canceled" => "canceled",
            "incomplete_expired" => "incomplete_expired",
            "incomplete" => "checkout_pending",
            _ => "suspended",
        };
        let existing_failed = row
            .opt_u64("payment_failed_at")?
            .and_then(|at| i64::try_from(at).ok());
        let failed_at = failure_timestamp(
            &event.kind,
            event.created,
            event.data.object["id"].as_str(),
            status,
            sub.latest_invoice.as_ref(),
            existing_failed,
            now(),
        );
        apply_status(lease, &sub, &row, status, failed_at, false).await?;
        if let Some(at) = payment_failure_notice_at(status, failed_at, existing_failed) {
            lease
                .queue_payment_failure_notice(&subscription_id, at)
                .await?;
        }
        if matches!(status, "past_due" | "unpaid")
            && let Ok(Some((item, storage_meter))) = verify_items(&sub, &row, &plan)
        {
            record_period(
                lease,
                item,
                storage_meter,
                customer,
                &subscription_id,
                &plan,
            )
            .await?;
        }
        return Ok(());
    }
    let checked = match verify_items(&sub, &row, &plan) {
        Ok(items) => items,
        Err(_) => return apply_status(lease, &sub, &row, "suspended", None, false).await,
    };
    let base_price = row.text("base_price_id")?;
    let paid_until = licensed_payment(&sub, &row, &plan, &base_price)?;
    let attach = checked.is_none() && plan.interval() == "year" && paid_until > now();
    let sub = if attach {
        attach_overage(lease, stripe, &row, &plan, &subscription_id, customer).await?
    } else {
        sub
    };
    reconcile_active(lease, stripe, &sub, &row, &plan, paid_until, policy).await
}

async fn reconcile_active(
    lease: &db::Lease<'_, impl Db>,
    stripe: &stripe::Stripe,
    sub: &Subscription,
    row: &Row,
    plan: &Plan,
    paid_until: i64,
    policy: &Policy,
) -> BillingResult<()> {
    let customer = sub.customer.as_str();
    let subscription_id = sub.id.as_str();
    let base_price = row.text("base_price_id")?;
    let Some((item, storage_meter)) = verify_items(sub, row, plan)? else {
        return apply_status(lease, sub, row, "checkout_pending", None, false).await;
    };
    let paid = row.i64("payment_verified")? == 1
        || sub
            .latest_invoice
            .as_ref()
            .is_some_and(Invoice::has_collected_payment);
    let eligible = sub.status == "active"
        && sub.collection_method == "charge_automatically"
        && if plan.capacity_tb.is_some() {
            let clock = now();
            paid_until > clock
                || funding::renewal_open(paid_until, policy.dunning_retry_days, clock)
                    && sub
                        .latest_invoice
                        .as_ref()
                        .is_some_and(|invoice| matches!(invoice.status.as_str(), "draft" | "open"))
        } else {
            sub.pause_collection.is_null() && sub.has_default_card(stripe).await?
        };
    if !eligible {
        // Losing a payment source or pausing collection pauses writes, while an
        // existing metered contract keeps cancellation rights and verified payment
        // evidence is persisted atomically with the status change.
        let status = if plan.capacity_tb.is_none()
            && sub.status == "active"
            && sub.collection_method == "charge_automatically"
            && sub.pause_collection.is_null()
        {
            "card_missing"
        } else if plan.capacity_tb.is_none() && row.opt_u64("contract_started_at")?.is_some() {
            "suspended"
        } else {
            "checkout_pending"
        };
        return apply_status(lease, sub, row, status, None, paid).await;
    }
    lease
        .update(
            "funded_through = ?4, payment_verified = ?5",
            vec![
                if plan.capacity_tb.is_some() {
                    paid_until.into()
                } else {
                    kofra_store::Value::Null
                },
                i64::from(paid).into(),
            ],
        )
        .await?;
    record_period(lease, item, storage_meter, customer, subscription_id, plan).await?;
    let base = sub
        .items
        .data
        .iter()
        .find(|item| item.price.id == base_price)
        .ok_or(Fault::Unavailable)?;
    let renewal = time::OffsetDateTime::from_unix_timestamp(base.current_period_end)
        .map_err(|_| Fault::Unavailable)?
        .date();
    queue_confirmation_if_first_activation(
        lease,
        row,
        subscription_id,
        plan,
        sub.start_date,
        renewal,
    )
    .await?;
    if plan.interval() == "year" && should_queue_renewal_reminder(sub) {
        let remind = base.current_period_end - policy.renewal_reminder_days * 86_400;
        if remind > item.current_period_start
            && let Some(cents) = base.price.unit_amount
        {
            let amount = format!("${}.{:02}", cents / 100, cents % 100);
            let message = format!(
                "Your {} plan renews on {renewal} at {amount} USD for the annual block. Your Stripe invoice shows the full amount including any applicable taxes and usage. Open Billing in the Kofra console to cancel.",
                plan.label,
            );
            lease
                .queue_notice(subscription_id, "renewal_reminder", remind, &message)
                .await?;
        }
    }
    apply_status(lease, sub, row, "active", None, false).await
}

fn licensed_payment(
    sub: &Subscription,
    row: &Row,
    plan: &Plan,
    base_price: &str,
) -> BillingResult<i64> {
    if plan.capacity_tb.is_none() {
        return Ok(0);
    }
    let base = sub
        .items
        .data
        .iter()
        .find(|item| item.price.id == base_price)
        .ok_or(Fault::Unavailable)?;
    let previous = row
        .opt_u64("funded_through")?
        .and_then(|value| i64::try_from(value).ok())
        .unwrap_or(0);
    if funding::licensed_receipt(
        sub.latest_invoice.as_ref(),
        base_price,
        base.current_period_start,
        base.current_period_end,
    ) {
        return Ok(previous.max(base.current_period_end));
    }
    Ok(previous)
}

async fn record_period(
    lease: &db::Lease<'_, impl Db>,
    item: &Item,
    storage_meter: Option<&str>,
    customer: &str,
    subscription: &str,
    plan: &Plan,
) -> BillingResult<()> {
    lease
        .record_period(db::Period {
            start: item.current_period_start,
            end: item.current_period_end,
            customer,
            subscription,
            plan: &plan.id,
            plan_snapshot: &plan.snapshot()?,
            download_meter: item.price.meter().ok_or(Fault::Unavailable)?,
            storage_meter,
        })
        .await
}

fn failure_timestamp(
    event_kind: &str,
    event_created: i64,
    event_object_id: Option<&str>,
    status: &str,
    latest_invoice: Option<&Invoice>,
    existing_failed_at: Option<i64>,
    clock: i64,
) -> Option<i64> {
    if !matches!(status, "past_due" | "unpaid") {
        return None;
    }
    let unpaid = latest_invoice.filter(|invoice| invoice.status != "paid");
    if event_kind == "invoice.payment_failed"
        && unpaid.is_some_and(|invoice| event_object_id == Some(invoice.id.as_str()))
    {
        return Some(event_created.min(clock));
    }
    if existing_failed_at.is_none() {
        return Some(clock);
    }
    None
}

fn payment_failure_notice_at(
    status: &str,
    failed_at: Option<i64>,
    existing_failed_at: Option<i64>,
) -> Option<i64> {
    if !matches!(status, "past_due" | "unpaid") {
        return None;
    }
    existing_failed_at.into_iter().chain(failed_at).min()
}

fn should_queue_renewal_reminder(sub: &Subscription) -> bool {
    !sub.cancel_at_period_end && sub.cancel_at.is_none()
}

async fn queue_confirmation_if_first_activation(
    lease: &db::Lease<'_, impl Db>,
    row: &Row,
    subscription_id: &str,
    plan: &Plan,
    start_date: i64,
    renewal: time::Date,
) -> BillingResult<()> {
    if row.opt_u64("contract_started_at")?.is_none()
        && let Some(attempt) = row.opt_text("attempt_id")?
    {
        let consent = db::one(
            lease.db,
            "SELECT terms_snapshot FROM billing_checkout_consent WHERE attempt_id = ?1",
            vec![attempt.into()],
        )
        .await?
        .ok_or(Fault::Unavailable)?;
        let terms: Terms = serde_json::from_str(&consent.text("terms_snapshot")?)
            .map_err(|_| Fault::Unavailable)?;
        let message = format!(
            "Your Kofra plan is {}. Your next renewal date is {renewal}.\n\nOpen Billing in the Kofra console to cancel or withdraw from your contract within the applicable withdrawal period.\n\n{}",
            plan.label,
            terms.plain_text(),
        );
        lease
            .queue_notice(
                subscription_id,
                "subscription_confirmation",
                start_date,
                &message,
            )
            .await?;
    }
    Ok(())
}

fn recorded_contract_start(status: &str, start_date: i64, clock: i64) -> Option<i64> {
    (status == "active" && (1..=clock + 300).contains(&start_date)).then_some(start_date)
}

fn scheduled_cancellation(sub: &Subscription) -> Option<i64> {
    sub.cancel_at
        .or_else(|| {
            sub.cancel_at_period_end
                .then(|| {
                    sub.items
                        .data
                        .iter()
                        .map(|item| item.current_period_end)
                        .max()
                })
                .flatten()
        })
        .filter(|&at| at > 0)
}

async fn apply_status(
    lease: &db::Lease<'_, impl Db>,
    sub: &Subscription,
    row: &Row,
    status: &str,
    failed_at: Option<i64>,
    persist_paid: bool,
) -> BillingResult<()> {
    let clock = now();
    let actually_paid = sub
        .latest_invoice
        .as_ref()
        .is_some_and(Invoice::has_collected_payment);
    let billed = actually_paid || row.i64("ever_billed")? == 1;
    let failed = if ended(status) || matches!(status, "past_due" | "unpaid") {
        let old = row
            .opt_u64("payment_failed_at")?
            .and_then(|at| i64::try_from(at).ok());
        old.into_iter()
            .chain(failed_at.map(|at| at.min(clock)))
            .min()
            .map_or(kofra_store::Value::Null, kofra_store::Value::from)
    } else {
        kofra_store::Value::Null
    };
    let ended_at = if ended(status) {
        row.get("billing_ended_at")?
            .clone()
            .or_timestamp(sub.ended_at.unwrap_or(clock).min(clock))
    } else {
        kofra_store::Value::Null
    };
    let start = recorded_contract_start(status, sub.start_date, clock)
        .map_or(kofra_store::Value::Null, kofra_store::Value::from);
    let cancel_scheduled = scheduled_cancellation(sub)
        .filter(|&at| super::visible_end(status, at, clock))
        .map_or(kofra_store::Value::Null, kofra_store::Value::from);
    let next = lifecycle_due(billed, &failed, &ended_at, clock);
    lease.update(
        "status = ?4, ever_billed = ?5, payment_failed_at = ?6, billing_ended_at = ?7, next_lifecycle_at = ?8,
         contract_started_at = coalesce(contract_started_at, ?9),
         cancellation_scheduled_at = ?10,
         payment_verified = CASE WHEN ?11 = 1 THEN 1 ELSE payment_verified END,
         founding_state = CASE WHEN founding_state = 1 AND ?4 = 'active' AND ?5 = 1 THEN 2 WHEN founding_state = 1 AND ?4 IN ('canceled', 'incomplete_expired') THEN 0 ELSE founding_state END,
         founder_group = CASE WHEN founding_state = 1 AND ?4 IN ('canceled', 'incomplete_expired') THEN NULL ELSE founder_group END",
        vec![status.into(), i64::from(billed).into(), failed, ended_at, next, start, cancel_scheduled, i64::from(persist_paid).into()],
    ).await
}

fn lifecycle_due(
    billed: bool,
    failed: &kofra_store::Value,
    ended: &kofra_store::Value,
    clock: i64,
) -> kofra_store::Value {
    if billed && (*failed != kofra_store::Value::Null || *ended != kofra_store::Value::Null) {
        clock.into()
    } else {
        kofra_store::Value::Null
    }
}

trait TimestampFallback {
    fn or_timestamp(self, fallback: i64) -> Self;
}
impl TimestampFallback for kofra_store::Value {
    fn or_timestamp(self, fallback: i64) -> Self {
        if self == Self::Null {
            fallback.into()
        } else {
            self
        }
    }
}

#[derive(Deserialize)]
struct Subscription {
    id: String,
    customer: String,
    livemode: bool,
    status: String,
    #[serde(deserialize_with = "Option::deserialize")]
    default_payment_method: Option<PaymentMethod>,
    #[serde(default)]
    default_source: DefaultSource,
    collection_method: String,
    #[serde(default)]
    pause_collection: Value,
    #[serde(deserialize_with = "Option::deserialize")]
    ended_at: Option<i64>,
    start_date: i64,
    #[serde(deserialize_with = "Option::deserialize")]
    cancel_at: Option<i64>,
    cancel_at_period_end: bool,
    #[serde(deserialize_with = "Option::deserialize")]
    latest_invoice: Option<Invoice>,
    items: Items,
}

impl Subscription {
    async fn has_default_card(&self, stripe: &stripe::Stripe) -> BillingResult<bool> {
        if let Some(method) = &self.default_payment_method {
            return Ok(method.kind == "card" && method.customer.as_deref() == Some(&self.customer));
        }
        let clock = now();
        if !matches!(
            self.default_source,
            DefaultSource::Missing | DefaultSource::Null(())
        ) {
            return Ok(self
                .default_source
                .is_card_for(&self.customer, stripe.live, clock));
        }
        let id = &self.customer;
        let customer: CustomerSource = stripe
            .get(&format!(
                "/customers/{id}?expand%5B%5D=invoice_settings.default_payment_method&expand%5B%5D=default_source"
            ))
            .await?;
        if customer.id != *id || customer.livemode != stripe.live {
            return Err(Fault::Unavailable);
        }
        if let Some(method) = &customer.invoice_settings.default_payment_method {
            return Ok(method.kind == "card" && method.customer.as_deref() == Some(id));
        }
        Ok(customer.default_source.is_card_for(id, stripe.live, clock))
    }
}

#[derive(Deserialize)]
struct PaymentMethod {
    #[serde(rename = "type")]
    kind: String,
    #[serde(deserialize_with = "Option::deserialize")]
    customer: Option<String>,
}

#[derive(Deserialize)]
struct CustomerSource {
    id: String,
    livemode: bool,
    invoice_settings: CustomerInvoiceSettings,
    #[serde(default)]
    default_source: DefaultSource,
}

#[derive(Deserialize)]
struct CustomerInvoiceSettings {
    #[serde(deserialize_with = "Option::deserialize")]
    default_payment_method: Option<PaymentMethod>,
}

#[derive(Default, Deserialize)]
#[serde(untagged)]
enum DefaultSource {
    #[default]
    #[serde(skip)]
    Missing,
    Null(()),
    Expanded(LegacySource),
    Other(serde::de::IgnoredAny),
}

#[derive(Deserialize)]
#[serde(tag = "object", rename_all = "snake_case")]
enum LegacySource {
    Card {
        id: String,
        customer: String,
        #[serde(default)]
        deleted: bool,
        #[serde(
            default,
            deserialize_with = "kofra_api_types::bounded::deserialize_present"
        )]
        exp_month: Option<u32>,
        #[serde(
            default,
            deserialize_with = "kofra_api_types::bounded::deserialize_present"
        )]
        exp_year: Option<i32>,
    },
    Source {
        id: String,
        customer: String,
        #[serde(
            default,
            deserialize_with = "kofra_api_types::bounded::deserialize_present"
        )]
        livemode: Option<bool>,
        #[serde(rename = "type")]
        kind: String,
        status: String,
        usage: String,
    },
}

fn card_unexpired(exp_month: Option<u32>, exp_year: Option<i32>, clock: i64) -> bool {
    match (exp_month, exp_year) {
        (Some(month), Some(year)) => {
            if !(1..=12).contains(&month) {
                return false;
            }
            let Ok(date) = time::OffsetDateTime::from_unix_timestamp(clock) else {
                return false;
            };
            (year, month) >= (date.year(), u32::from(u8::from(date.month())))
        }
        (None, None) => true,
        _ => false,
    }
}

impl DefaultSource {
    fn is_card_for(&self, owner: &str, live: bool, clock: i64) -> bool {
        match self {
            Self::Expanded(LegacySource::Card {
                id,
                customer,
                deleted,
                exp_month,
                exp_year,
            }) => {
                !deleted
                    && customer == owner
                    && stripe::object_id(id, "card_")
                    && card_unexpired(*exp_month, *exp_year, clock)
            }
            Self::Expanded(LegacySource::Source {
                id,
                customer,
                livemode,
                kind,
                status,
                usage,
            }) => {
                livemode.is_none_or(|mode| mode == live)
                    && customer == owner
                    && stripe::object_id(id, "src_")
                    && kind == "card"
                    && status == "chargeable"
                    && usage == "reusable"
            }
            _ => false,
        }
    }
}

#[derive(Deserialize)]
struct Items {
    data: Vec<Item>,
    has_more: bool,
}

#[derive(Deserialize)]
struct Item {
    price: ItemPrice,
    #[serde(
        default,
        deserialize_with = "kofra_api_types::bounded::deserialize_present"
    )]
    quantity: Option<u64>,
    current_period_start: i64,
    current_period_end: i64,
}

#[derive(Deserialize)]
struct ItemPrice {
    id: String,
    #[serde(deserialize_with = "Option::deserialize")]
    unit_amount: Option<u64>,
    recurring: ItemRecurrence,
}

#[derive(Deserialize)]
struct ItemRecurrence {
    #[serde(deserialize_with = "Option::deserialize")]
    meter: Option<String>,
}

impl ItemPrice {
    fn meter(&self) -> Option<&str> {
        self.recurring
            .meter
            .as_deref()
            .filter(|id| stripe::object_id(id, "mtr_"))
    }
}

/// The checkout that made `id`, if Stripe shows that its first payment expired.
/// Without that proof the subscription may belong to the open checkout, so Stripe must retry.
async fn expired_checkout(
    stripe: &stripe::Stripe,
    id: &str,
    customer: &str,
    workspace: &str,
) -> BillingResult<Option<sessions::Checkout>> {
    if get_subscription(stripe, id, customer).await?.status != "incomplete_expired" {
        return Ok(None);
    }
    let sessions: sessions::SessionList = stripe
        .get(&format!("/checkout/sessions?subscription={id}&limit=2"))
        .await?;
    Ok(sessions.only_checkout_for(stripe.live, customer, workspace, id))
}

async fn get_subscription(
    stripe: &stripe::Stripe,
    id: &str,
    customer: &str,
) -> BillingResult<Subscription> {
    let sub: Subscription = stripe
        .get(&format!("/subscriptions/{id}?expand%5B%5D=latest_invoice&expand%5B%5D=latest_invoice.payments&expand%5B%5D=default_payment_method&expand%5B%5D=default_source"))
        .await?;
    if sub.id != id || sub.customer != customer || sub.livemode != stripe.live {
        return Err(Fault::Unavailable);
    }
    Ok(sub)
}

#[derive(Deserialize)]
struct MeterSubscription {
    id: String,
    customer: String,
    livemode: bool,
    status: String,
    #[serde(deserialize_with = "Option::deserialize")]
    cancel_at: Option<i64>,
    items: Items,
}

impl MeterSubscription {
    fn meter_window(
        &self,
        id: &str,
        customer: &str,
        live: bool,
        meter: &str,
    ) -> BillingResult<Range<i64>> {
        if self.id != id
            || self.customer != customer
            || self.livemode != live
            || !matches!(self.status.as_str(), "active" | "past_due")
            || self.items.has_more
        {
            return Err(Fault::Unavailable);
        }
        let mut matches = self
            .items
            .data
            .iter()
            .filter(|item| item.price.meter() == Some(meter));
        let item = matches.next().ok_or(Fault::Unavailable)?;
        if matches.next().is_some() || item.current_period_start <= 0 {
            return Err(Fault::Unavailable);
        }
        let end = self.cancel_at.map_or(item.current_period_end, |at| {
            at.min(item.current_period_end)
        });
        Ok(item.current_period_start..end)
    }
}

pub(super) async fn meter_window(
    stripe: &stripe::Stripe,
    id: &str,
    customer: &str,
    meter: &str,
) -> BillingResult<Range<i64>> {
    if !stripe::object_id(id, "sub_") {
        return Err(Fault::Unavailable);
    }
    let path = format!("/subscriptions/{id}");
    let read = stripe.get::<MeterSubscription>(&path);
    let deadline = worker::Delay::from(std::time::Duration::from_secs(5));
    match futures_util::future::select(Box::pin(read), Box::pin(deadline)).await {
        futures_util::future::Either::Left((answer, _)) => {
            answer?.meter_window(id, customer, stripe.live, meter)
        }
        futures_util::future::Either::Right(_) => Err(Fault::Unavailable),
    }
}

/// Adds the download price to a paid annual plan. The key changes only once Stripe says that the
/// request under it has ended without adding the price. Until then a new key could add it twice.
async fn attach_overage(
    lease: &db::Lease<'_, impl Db>,
    stripe: &stripe::Stripe,
    row: &Row,
    plan: &Plan,
    subscription: &str,
    customer: &str,
) -> BillingResult<Subscription> {
    let overage = row.text("overage_price_id")?;
    let fields = [
        ("subscription", subscription),
        ("price", overage.as_str()),
        ("proration_behavior", "none"),
    ];
    let mut failures = db::overage_failures(row)?;
    for try_again in [true, false] {
        let key = stripe::CreateKey::annual_overage(subscription, failures);
        let answer = stripe.create::<serde_json::Value>(&key, &fields).await?;
        let sub = get_subscription(stripe, subscription, customer).await?;
        match answer {
            stripe::CreateResult::Done(_) => return Ok(sub),
            stripe::CreateResult::Failed(proof) => {
                if verify_items(&sub, row, plan)?.is_some() {
                    return Ok(sub);
                }
                failures = lease.record_overage_failure(failures, &proof).await?;
                if !try_again {
                    break;
                }
            }
        }
    }
    Err(Fault::Unavailable)
}

fn verify_items<'a>(
    sub: &'a Subscription,
    row: &Row,
    plan: &Plan,
) -> BillingResult<Option<(&'a Item, Option<&'a str>)>> {
    let base = row.text("base_price_id")?;
    let overage = row.text("overage_price_id")?;
    if sub.items.has_more || sub.items.data.len() > 2 || base == overage {
        return Err(Fault::Unavailable);
    }
    let Some(base) = sub.items.data.iter().find(|item| item.price.id == base) else {
        return Err(Fault::Unavailable);
    };
    let storage_meter = if plan.capacity_tb.is_some() {
        if base.quantity != Some(1) || base.price.recurring.meter.is_some() {
            return Err(Fault::Unavailable);
        }
        None
    } else {
        Some(base.price.meter().ok_or(Fault::Unavailable)?)
    };
    let metered = sub.items.data.iter().find(|item| item.price.id == overage);
    if let Some(metered) = metered {
        if metered.price.meter().is_none()
            || metered.price.meter() == storage_meter
            || metered.current_period_start <= 0
            || metered.current_period_end <= metered.current_period_start
            || metered.current_period_end - metered.current_period_start
                > super::MAX_PERIOD_DAYS * 86_400
            || (storage_meter.is_some()
                && (base.current_period_start != metered.current_period_start
                    || base.current_period_end != metered.current_period_end))
        {
            return Err(Fault::Unavailable);
        }
        return Ok(Some((metered, storage_meter)));
    }
    if sub.items.data.len() == 1 && plan.interval() == "year" {
        return Ok(None);
    }
    Err(Fault::Unavailable)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn meter_window_is_taken_from_the_matching_subscription_item() {
        let item = |meter, start, end| {
            serde_json::json!({
                "price": {"id": "price_fixture", "unit_amount": null, "recurring": {"meter": meter}},
                "current_period_start": start,
                "current_period_end": end
            })
        };
        let mut subscription = serde_json::json!({
            "id": "sub_fixture",
            "customer": "cus_fixture",
            "livemode": false,
            "status": "active",
            "cancel_at": null,
            "items": {"data": [item("mtr_storage", 50, 100), item("mtr_download", 60, 110)],
                      "has_more": false}
        });
        let window = |value: &Value| {
            let sub: MeterSubscription = serde_json::from_value(value.clone()).unwrap();
            sub.meter_window("sub_fixture", "cus_fixture", false, "mtr_download")
        };
        assert_eq!(window(&subscription).unwrap(), 60..110);
        subscription["cancel_at"] = 80.into();
        assert_eq!(window(&subscription).unwrap(), 60..80);

        for (field, different) in [
            ("id", "sub_other".into()),
            ("customer", "cus_other".into()),
            ("livemode", true.into()),
            ("status", "canceled".into()),
            (
                "items",
                serde_json::json!({"data": [item("mtr_download", 60, 110)], "has_more": true}),
            ),
            (
                "items",
                serde_json::json!({"data": [item("mtr_storage", 50, 100)], "has_more": false}),
            ),
            (
                "items",
                serde_json::json!({"data": [item("mtr_download", 60, 110), item("mtr_download", 30, 80)],
                                   "has_more": false}),
            ),
        ] {
            let mut answer = subscription.clone();
            answer[field] = different;
            assert!(window(&answer).is_err(), "{field}");
        }
    }
    fn subscription(invoice: Option<Value>, items: Value) -> Subscription {
        serde_json::from_value(serde_json::json!({
            "id": "sub_fixture", "customer": "cus_fixture", "livemode": false,
            "status": "active", "default_payment_method": null,
            "collection_method": "charge_automatically",
            "ended_at": null, "start_date": 1, "cancel_at": null, "cancel_at_period_end": false,
            "latest_invoice": invoice, "items": {"data": items, "has_more": false}
        }))
        .unwrap()
    }

    fn item(price: &str, meter: Option<&str>, quantity: Option<u64>, end: i64) -> Value {
        let mut object = serde_json::json!({
            "price": {"id": price, "unit_amount": 60_000, "recurring": {"meter": meter}},
            "current_period_start": 100, "current_period_end": end
        });
        if let Some(quantity) = quantity {
            object["quantity"] = quantity.into();
        }
        object
    }

    fn account(funded: Option<i64>) -> Row {
        Row(vec![
            ("base_price_id".into(), "price_base".into()),
            ("overage_price_id".into(), "price_over".into()),
            ("funded_through".into(), funded.into()),
        ])
    }

    fn receipt(price: &str, status: &str, paid: i64, end: i64) -> Value {
        serde_json::json!({
            "id": "in_fixture", "status": status, "amount_paid": paid,
            "collection_method": "charge_automatically", "total_taxes": [],
            "payments": {"has_more": false, "data": [{
                "status": "paid", "amount_paid": paid, "payment": {"type": "payment_intent"}}]},
            "lines": {"data": [{
                "amount": paid, "period": {"start": 100, "end": end},
                "pricing": {"price_details": {"price": price}}}]}
        })
    }

    #[test]
    fn lifecycle_work_is_due_only_for_a_subscription_that_was_paid() {
        use kofra_store::Value::{Int, Null};
        assert_eq!(lifecycle_due(true, &Int(10), &Null, 50), Int(50));
        assert_eq!(lifecycle_due(true, &Null, &Int(10), 50), Int(50));
        assert_eq!(lifecycle_due(true, &Null, &Null, 50), Null);
        assert_eq!(lifecycle_due(false, &Int(10), &Int(10), 50), Null);
    }

    #[test]
    fn an_overage_request_gets_a_new_key_only_after_a_failure() {
        assert_eq!(
            stripe::CreateKey::annual_overage("sub_fixture", db::OverageFailures::for_test(0))
                .as_str(),
            "annual-overage-sub_fixture"
        );
        assert_eq!(
            stripe::CreateKey::annual_overage("sub_fixture", db::OverageFailures::for_test(1))
                .as_str(),
            "annual-overage-sub_fixture-1"
        );
    }

    #[test]
    fn unpaid_coverage_never_extends_the_stored_period() {
        let policy = super::super::tests::test_policy();
        let vault = Plan::find(&policy, "vault-12m").unwrap();
        let items = serde_json::json!([item("price_base", None, Some(1), 200)]);
        let funded = |invoice, previous| {
            let sub = subscription(invoice, items.clone());
            licensed_payment(&sub, &account(previous), &vault, "price_base").unwrap()
        };
        assert_eq!(funded(None, Some(150)), 150);
        assert_eq!(funded(None, None), 0);
        assert_eq!(
            funded(Some(receipt("price_base", "open", 0, 200)), Some(150)),
            150
        );
        assert_eq!(
            funded(
                Some(receipt("price_download", "paid", 60_000, 200)),
                Some(150)
            ),
            150
        );
        assert_eq!(
            funded(Some(receipt("price_base", "paid", 60_000, 150)), Some(120)),
            120
        );
        assert_eq!(
            funded(Some(receipt("price_base", "paid", 60_000, 200)), Some(150)),
            200
        );
        assert_eq!(
            funded(Some(receipt("price_base", "paid", 60_000, 200)), Some(300)),
            300
        );
    }

    #[test]
    fn a_subscription_event_before_its_checkout_is_linked_is_retried() {
        struct Account(Vec<(String, kofra_store::Value)>);

        impl Db for Account {
            async fn run(
                &self,
                _: &kofra_store::Stmt,
            ) -> Result<kofra_store::Done, kofra_store::DbError> {
                Ok(kofra_store::Done {
                    rows: vec![Row(self.0.clone())],
                    changes: 0,
                })
            }

            async fn batch(
                &self,
                _: &[kofra_store::Stmt],
            ) -> Result<Vec<kofra_store::Done>, kofra_store::DbError> {
                Err(kofra_store::DbError::Other)
            }
        }

        let session = |id: &str, attempt: &str| -> sessions::Checkout {
            serde_json::from_value(serde_json::json!({
                "id": id, "livemode": false, "status": "complete",
                "customer": "cus_fixture", "subscription": "sub_fixture",
                "client_reference_id": "ws_1", "metadata": {"kofra_attempt": attempt},
                "url": null
            }))
            .unwrap()
        };
        let stripe = stripe::Stripe::offline(false);
        let policy = super::super::tests::test_policy();
        let event = Event::parse(KEY, &sign(INVOICE, CLOCK), INVOICE, false, CLOCK).unwrap();
        let handled = |subscription: Option<&str>, attempt: Option<&str>, expired: Option<&_>| {
            let text = |value: Option<&str>| value.map_or(kofra_store::Value::Null, Into::into);
            let db = Account(vec![
                ("subscription_id".into(), text(subscription)),
                ("checkout_id".into(), "cs_test_open".into()),
                ("attempt_id".into(), text(attempt)),
                ("customer_id".into(), "cus_fixture".into()),
            ]);
            pollster::block_on(reconcile(
                &db::Lease::held(&db, "ws_1"),
                &stripe,
                "cus_fixture",
                Signal::Subscription("sub_fixture"),
                expired,
                &policy,
                &event,
            ))
        };
        assert!(matches!(
            handled(None, Some("att_1"), None),
            Err(Fault::Unavailable)
        ));
        for (id, made_by) in [
            ("cs_test_open", "att_1"),
            ("cs_test_open", "att_0"),
            ("cs_test_old", "att_1"),
        ] {
            assert!(
                matches!(
                    handled(None, Some("att_1"), Some(&session(id, made_by))),
                    Err(Fault::Unavailable)
                ),
                "the open checkout may have made it: {id} {made_by}"
            );
        }
        assert!(
            handled(None, Some("att_1"), Some(&session("cs_test_old", "att_0"))).is_ok(),
            "an earlier checkout made it, and it expired"
        );
        assert!(handled(None, None, None).is_ok(), "no checkout to wait for");
        assert!(
            handled(Some("sub_other"), Some("att_1"), None).is_ok(),
            "another subscription is linked"
        );
    }

    /// A16c in the `verify-usage-totals` catalog, issue 234: false today. Drop
    /// `should_panic` once a fix makes it hold.
    #[test]
    #[should_panic(expected = "a paid renewal behind a newer invoice is lost")]
    fn a_paid_renewal_counts_even_when_a_newer_invoice_is_the_latest() {
        let vault = Plan::find(&super::super::tests::test_policy(), "vault-12m").unwrap();
        let newer = receipt("price_over", "paid", 60_000, 200);
        let sub = subscription(
            Some(newer),
            serde_json::json!([item("price_base", None, Some(1), 200)]),
        );
        assert_eq!(
            licensed_payment(&sub, &account(Some(100)), &vault, "price_base").unwrap(),
            200,
            "a paid renewal behind a newer invoice is lost"
        );
    }

    #[test]
    fn a_malformed_or_edited_price_is_not_a_usable_subscription() {
        let policy = super::super::tests::test_policy();
        let vault = Plan::find(&policy, "vault-12m").unwrap();
        let metered = Plan::find(&policy, "storage-1m").unwrap();
        let usable = |plan: &Plan, items: Value| {
            verify_items(&subscription(None, items), &account(None), plan).is_ok()
        };
        let base = || item("price_base", None, Some(1), 200);
        let over = || item("price_over", Some("mtr_download"), None, 200);
        assert!(usable(&vault, serde_json::json!([base(), over()])));
        assert!(!usable(
            &vault,
            serde_json::json!([item("price_edited", None, Some(1), 200), over()])
        ));
        assert!(!usable(
            &vault,
            serde_json::json!([item("price_base", None, Some(2), 200), over()])
        ));
        assert!(!usable(
            &vault,
            serde_json::json!([
                item("price_base", Some("mtr_storage"), Some(1), 200),
                over()
            ])
        ));
        assert!(!usable(
            &vault,
            serde_json::json!([base(), item("price_over", None, None, 200)])
        ));
        assert!(!usable(
            &vault,
            serde_json::json!([
                base(),
                item("price_over", Some("mtr_download"), None, 100 + 33 * 86_400)
            ])
        ));
        assert!(!usable(
            &vault,
            serde_json::json!([base(), over(), item("price_extra", None, None, 200)])
        ));
        assert!(!usable(&metered, serde_json::json!([base(), over()])));
        assert!(usable(
            &metered,
            serde_json::json!([item("price_base", Some("mtr_storage"), None, 200), over()])
        ));
        assert!(!usable(
            &metered,
            serde_json::json!([item("price_base", Some("mtr_storage"), None, 250), over()])
        ));
        let mut more = subscription(None, serde_json::json!([base(), over()]));
        more.items.has_more = true;
        assert!(verify_items(&more, &account(None), &vault).is_err());
    }

    #[test]
    fn failure_timestamp_survives_out_of_order_webhooks_and_clock_skew() {
        let unpaid: Invoice =
            serde_json::from_value(receipt("price_base", "open", 0, 200)).unwrap();
        assert_eq!(
            failure_timestamp(
                "customer.subscription.updated",
                1_050,
                Some("sub_fixture"),
                "past_due",
                Some(&unpaid),
                None,
                1_000,
            ),
            Some(1_000)
        );
        assert_eq!(
            failure_timestamp(
                "invoice.payment_failed",
                995,
                Some("in_fixture"),
                "past_due",
                Some(&unpaid),
                Some(1_000),
                1_005,
            ),
            Some(995)
        );
        assert_eq!(
            failure_timestamp(
                "invoice.payment_failed",
                1_250,
                Some("in_fixture"),
                "past_due",
                Some(&unpaid),
                None,
                1_000,
            ),
            Some(1_000)
        );
        assert_eq!(
            failure_timestamp(
                "invoice.payment_failed",
                1_000,
                Some("in_fixture"),
                "active",
                Some(&unpaid),
                None,
                1_000,
            ),
            None
        );
        assert_eq!(
            failure_timestamp(
                "customer.subscription.updated",
                1_050,
                Some("sub_fixture"),
                "past_due",
                Some(&unpaid),
                Some(990),
                1_100,
            ),
            None
        );
    }

    #[test]
    fn renewal_reminder_is_suppressed_when_cancel_at_is_set() {
        let mut sub = subscription(None, serde_json::json!([]));
        assert!(should_queue_renewal_reminder(&sub));
        sub.cancel_at = Some(2_000);
        assert!(!should_queue_renewal_reminder(&sub));
        sub.cancel_at = None;
        sub.cancel_at_period_end = true;
        assert!(!should_queue_renewal_reminder(&sub));
    }

    #[test]
    fn failure_timestamp_ignores_paid_latest_invoice_created_at() {
        let paid: Invoice =
            serde_json::from_value(receipt("price_base", "paid", 1000, 200)).unwrap();
        let old_failure = 1_763_546_400;
        let clock = 1_795_082_400;
        assert_eq!(
            failure_timestamp(
                "customer.subscription.updated",
                old_failure,
                Some("sub_fixture"),
                "past_due",
                Some(&paid),
                None,
                clock,
            ),
            Some(clock)
        );
        assert_eq!(
            failure_timestamp(
                "invoice.payment_failed",
                old_failure,
                Some("in_fixture"),
                "past_due",
                Some(&paid),
                None,
                clock,
            ),
            Some(clock)
        );
        assert_eq!(
            failure_timestamp(
                "invoice.payment_failed",
                old_failure,
                Some("in_fixture"),
                "past_due",
                Some(&paid),
                Some(clock),
                clock,
            ),
            None
        );
    }

    #[test]
    fn contract_start_preserves_exact_start_date_within_skew_and_cancel_at_persists() {
        let clock = 1_795_082_400;
        assert_eq!(
            recorded_contract_start("active", clock + 5, clock),
            Some(clock + 5)
        );
        assert_eq!(recorded_contract_start("active", clock + 301, clock), None);
        assert_eq!(recorded_contract_start("active", 0, clock), None);
        assert_eq!(recorded_contract_start("past_due", clock, clock), None);

        let mut sub = subscription(
            None,
            serde_json::json!([{
                "id": "si_1",
                "price": {"id": "price_base", "unit_amount": 60_000, "recurring": {"interval": "year", "interval_count": 1, "meter": null}},
                "current_period_start": clock,
                "current_period_end": clock + 365 * 86_400,
            }]),
        );
        assert_eq!(scheduled_cancellation(&sub), None);
        sub.cancel_at = Some(clock + 365 * 86_400);
        assert_eq!(scheduled_cancellation(&sub), Some(clock + 365 * 86_400));
        sub.cancel_at = None;
        sub.cancel_at_period_end = true;
        assert_eq!(scheduled_cancellation(&sub), Some(clock + 365 * 86_400));
    }

    use std::fmt::Write;

    use hmac::{Hmac, Mac};
    use sha2::Sha256;

    const KEY: &str = "local fixture signing key";
    const CLOCK: i64 = 1_798_000_000;
    const CHECKOUT: &[u8] = include_bytes!("fixtures/checkout-completed.json");
    const INVOICE: &[u8] = include_bytes!("fixtures/invoice-paid.json");

    fn sign(raw: &[u8], stamp: i64) -> String {
        let mut mac = Hmac::<Sha256>::new_from_slice(KEY.as_bytes()).unwrap();
        mac.update(format!("{stamp}.").as_bytes());
        mac.update(raw);
        let mut signature = format!("t={stamp},v1={:064x},v1=", 0);
        for byte in mac.finalize().into_bytes() {
            write!(signature, "{byte:02x}").unwrap();
        }
        signature
    }

    #[test]
    fn source_status_changes_refresh_the_linked_customer() {
        for kind in ["source.canceled", "source.chargeable", "source.failed"] {
            let event: Event = serde_json::from_value(serde_json::json!({
                "id":"evt_change","created":1,"livemode":false,"type":kind,
                "data":{"object":{"id":"src_fixture","customer":"cus_fixture"}}
            }))
            .unwrap();
            assert!(matches!(
                event.signal().unwrap(),
                Some(("cus_fixture", Signal::Customer))
            ));
        }
    }

    #[test]
    fn legacy_source_rejects_deleted_expired_and_wrong_livemode() {
        let clock = time::OffsetDateTime::new_utc(
            time::Date::from_calendar_date(2027, time::Month::January, 15).unwrap(),
            time::Time::MIDNIGHT,
        )
        .unix_timestamp();
        let valid_card: DefaultSource = serde_json::from_value(serde_json::json!({
            "id": "card_fixture", "object": "card", "customer": "cus_fixture",
            "exp_month": 1, "exp_year": 2027
        }))
        .unwrap();
        assert!(valid_card.is_card_for("cus_fixture", false, clock));

        for invalid in [
            serde_json::json!({
                "id": "card_fixture", "object": "card", "customer": "cus_fixture",
                "deleted": true, "exp_month": 12, "exp_year": 2028
            }),
            serde_json::json!({
                "id": "card_fixture", "object": "card", "customer": "cus_fixture",
                "exp_month": 12, "exp_year": 2026
            }),
            serde_json::json!({
                "id": "card_fixture", "object": "card", "customer": "cus_fixture",
                "exp_month": 1
            }),
            serde_json::json!({
                "id": "card_fixture", "object": "card", "customer": "cus_fixture",
                "exp_month": 13, "exp_year": 2028
            }),
            serde_json::json!({
                "id": "src_fixture", "object": "source", "customer": "cus_fixture",
                "livemode": true, "type": "card", "status": "chargeable", "usage": "reusable"
            }),
        ] {
            let source: DefaultSource = serde_json::from_value(invalid).unwrap();
            assert!(!source.is_card_for("cus_fixture", false, clock));
        }
        let matching_live: DefaultSource = serde_json::from_value(serde_json::json!({
            "id": "src_fixture", "object": "source", "customer": "cus_fixture",
            "livemode": false, "type": "card", "status": "chargeable", "usage": "reusable"
        }))
        .unwrap();
        assert!(matching_live.is_card_for("cus_fixture", false, clock));
    }

    #[test]
    fn signed_checkout_and_invoice_signals_use_the_expected_object_ids() {
        let got = Event::parse(KEY, &sign(CHECKOUT, CLOCK), CHECKOUT, false, CLOCK).unwrap();
        assert!(matches!(
            got.signal().unwrap(),
            Some(("cus_fixture", Signal::Checkout("cs_test_fixture")))
        ));
        let got = Event::parse(KEY, &sign(INVOICE, CLOCK), INVOICE, false, CLOCK).unwrap();
        assert!(matches!(
            got.signal().unwrap(),
            Some(("cus_fixture", Signal::Subscription("sub_fixture")))
        ));
    }

    #[test]
    fn a_customer_event_names_its_own_customer() {
        let signal = |object: &str| {
            let raw = format!(
                r#"{{"id":"evt_fixture","created":1,"livemode":false,"type":"customer.updated","data":{{"object":{object}}}}}"#
            );
            let raw = raw.as_bytes();
            let event = Event::parse(KEY, &sign(raw, CLOCK), raw, false, CLOCK).unwrap();
            event
                .signal()
                .map(|found| matches!(found, Some(("cus_fixture", Signal::Customer))))
                .ok()
        };
        assert_eq!(signal(r#"{"id":"cus_fixture"}"#), Some(true));
        assert_eq!(signal(r#"{"id":"sub_fixture"}"#), None);
        assert_eq!(signal(r#"{"customer":"cus_fixture"}"#), None);
    }

    #[test]
    fn signed_live_checkout_requires_live_mode_and_a_live_checkout_id() {
        let raw = std::str::from_utf8(CHECKOUT)
            .unwrap()
            .replace("\"livemode\": false", "\"livemode\": true");
        let live = raw.replace("cs_test_fixture", "cs_live_fixture");
        let event = Event::parse(
            KEY,
            &sign(live.as_bytes(), CLOCK),
            live.as_bytes(),
            true,
            CLOCK,
        )
        .unwrap();
        assert!(matches!(
            event.signal().unwrap(),
            Some(("cus_fixture", Signal::Checkout("cs_live_fixture")))
        ));
        assert!(
            Event::parse(
                KEY,
                &sign(live.as_bytes(), CLOCK),
                live.as_bytes(),
                false,
                CLOCK
            )
            .is_err()
        );
        let mixed = Event::parse(
            KEY,
            &sign(raw.as_bytes(), CLOCK),
            raw.as_bytes(),
            true,
            CLOCK,
        )
        .unwrap();
        assert!(matches!(mixed.signal(), Err(Fault::Invalid)));
    }

    #[test]
    fn signature_verification_refuses_changed_bytes_expired_timestamps_and_other_modes() {
        let signature = sign(CHECKOUT, CLOCK);
        for (raw, live, now) in [
            (INVOICE, false, CLOCK),
            (&CHECKOUT[1..], false, CLOCK),
            (CHECKOUT, false, CLOCK + 301),
            (CHECKOUT, false, CLOCK - 301),
            (CHECKOUT, true, CLOCK),
        ] {
            assert!(matches!(
                Event::parse(KEY, &signature, raw, live, now),
                Err(Fault::Invalid)
            ));
        }
        let repeated = format!("{signature},t={CLOCK}");
        assert!(matches!(
            Event::parse(KEY, &repeated, CHECKOUT, false, CLOCK),
            Err(Fault::Invalid)
        ));
    }

    #[test]
    fn purchase_confirmation_queues_once_on_first_activation_even_after_out_of_order_status() {
        use std::cell::RefCell;

        struct RecordingDb {
            terms_snapshot: String,
            notices: RefCell<Vec<(String, String, i64, String)>>,
        }

        impl Db for RecordingDb {
            async fn run(
                &self,
                stmt: &kofra_store::Stmt,
            ) -> Result<kofra_store::Done, kofra_store::DbError> {
                if stmt.sql.contains("FROM billing_checkout_consent") {
                    return Ok(kofra_store::Done {
                        rows: vec![Row(vec![(
                            "terms_snapshot".into(),
                            self.terms_snapshot.clone().into(),
                        )])],
                        changes: 0,
                    });
                }
                if stmt
                    .sql
                    .contains("INSERT OR IGNORE INTO billing_lifecycle_jobs")
                {
                    let sub = match &stmt.params[3] {
                        kofra_store::Value::Text(s) => s.clone(),
                        _ => panic!("subscription param"),
                    };
                    let kind = match &stmt.params[4] {
                        kofra_store::Value::Text(s) => s.clone(),
                        _ => panic!("kind param"),
                    };
                    let due = match stmt.params[5] {
                        kofra_store::Value::Int(n) => n,
                        _ => panic!("due param"),
                    };
                    let body = match &stmt.params[6] {
                        kofra_store::Value::Text(s) => s.clone(),
                        _ => panic!("body param"),
                    };
                    self.notices.borrow_mut().push((sub, kind, due, body));
                    return Ok(kofra_store::Done {
                        rows: Vec::new(),
                        changes: 1,
                    });
                }
                panic!("unexpected SQL: {}", stmt.sql);
            }

            async fn batch(
                &self,
                _: &[kofra_store::Stmt],
            ) -> Result<Vec<kofra_store::Done>, kofra_store::DbError> {
                Err(kofra_store::DbError::Other)
            }
        }

        let terms = serde_json::json!({
            "seller_legal_name": "Test Seller",
            "seller_address": "1 Test Street",
            "support_email": "support@example.com",
            "clauses": [{ "title": "Withdrawal", "text": "Cancel any time." }],
            "revision": "rev_1"
        })
        .to_string();
        let db = RecordingDb {
            terms_snapshot: terms,
            notices: RefCell::new(Vec::new()),
        };
        let lease = db::Lease::held(&db, "ws_1");
        let plan = Plan::find(&super::super::tests::test_policy(), "vault-12m").unwrap();
        let renewal = time::Date::from_calendar_date(2027, time::Month::November, 1).unwrap();
        let make_row = |started: Option<i64>, attempt: Option<&str>, status: &str| {
            Row(vec![
                (
                    "contract_started_at".into(),
                    started.map_or(kofra_store::Value::Null, kofra_store::Value::Int),
                ),
                (
                    "attempt_id".into(),
                    attempt.map_or(kofra_store::Value::Null, Into::into),
                ),
                ("status".into(), status.into()),
            ])
        };

        // First activation with out-of-order status still queues purchase confirmation once.
        let first = make_row(None, Some("att_1"), "past_due");
        pollster::block_on(queue_confirmation_if_first_activation(
            &lease,
            &first,
            "sub_1",
            &plan,
            1_795_000_000,
            renewal,
        ))
        .unwrap();
        assert_eq!(db.notices.borrow().len(), 1);
        let (sub, kind, due, body) = &db.notices.borrow()[0];
        assert_eq!(sub, "sub_1");
        assert_eq!(kind, "subscription_confirmation");
        assert_eq!(*due, 1_795_000_000);
        assert!(body.contains(&plan.label));
        assert!(body.contains("2027-11-01"));
        assert!(body.contains("Cancel any time."));

        // Subsequent renewals (contract_started_at set) or missing attempt_id do not re-queue.
        for skip in [
            make_row(Some(1_795_000_000), Some("att_1"), "active"),
            make_row(None, None, "checkout_pending"),
        ] {
            pollster::block_on(queue_confirmation_if_first_activation(
                &lease,
                &skip,
                "sub_1",
                &plan,
                1_795_000_000,
                renewal,
            ))
            .unwrap();
        }
        assert_eq!(db.notices.borrow().len(), 1);
    }

    #[test]
    fn payment_failure_notice_retries_from_stored_timestamp_without_shifting_billing_state() {
        use std::cell::RefCell;

        let invoice_json = serde_json::json!({
            "id": "in_unpaid",
            "status": "open",
            "amount_paid": 0,
            "created": 1_795_000_000,
            "collection_method": "charge_automatically",
            "total_taxes": [],
            "payments": { "has_more": false, "data": [] },
            "lines": { "data": [] }
        });
        let invoice: Invoice = serde_json::from_value(invoice_json.clone()).unwrap();
        let clock = 1_795_000_600;
        let stored_failed = Some(1_795_000_000);
        let new_failed = failure_timestamp(
            "customer.subscription.updated",
            clock,
            Some("sub_1"),
            "past_due",
            Some(&invoice),
            stored_failed,
            clock,
        );
        assert_eq!(new_failed, None);
        assert_eq!(
            payment_failure_notice_at("past_due", new_failed, stored_failed),
            stored_failed
        );
        assert_eq!(
            payment_failure_notice_at("unpaid", None, stored_failed),
            stored_failed
        );
        assert_eq!(
            payment_failure_notice_at("past_due", Some(1_795_000_300), stored_failed),
            stored_failed
        );
        assert_eq!(
            payment_failure_notice_at("past_due", Some(1_794_999_500), stored_failed),
            Some(1_794_999_500)
        );
        assert_eq!(
            payment_failure_notice_at("canceled", None, stored_failed),
            None
        );
        assert_eq!(
            payment_failure_notice_at("suspended", None, stored_failed),
            None
        );

        // Verify apply_status preserves the stored payment_failed_at verbatim on retry.
        struct CaptureUpdate(RefCell<Vec<kofra_store::Value>>);
        impl Db for CaptureUpdate {
            async fn run(
                &self,
                stmt: &kofra_store::Stmt,
            ) -> Result<kofra_store::Done, kofra_store::DbError> {
                *self.0.borrow_mut() = stmt.params.clone();
                Ok(kofra_store::Done {
                    rows: Vec::new(),
                    changes: 1,
                })
            }

            async fn batch(
                &self,
                _: &[kofra_store::Stmt],
            ) -> Result<Vec<kofra_store::Done>, kofra_store::DbError> {
                Err(kofra_store::DbError::Other)
            }
        }
        let db = CaptureUpdate(RefCell::new(Vec::new()));
        let lease = db::Lease::held(&db, "ws_1");
        let sub = subscription(
            Some(invoice_json),
            serde_json::json!([item("price_base", None, Some(1), 200)]),
        );
        let row = Row(vec![
            ("ever_billed".into(), 1_i64.into()),
            ("payment_failed_at".into(), 1_795_000_000_i64.into()),
            ("billing_ended_at".into(), kofra_store::Value::Null),
        ]);
        pollster::block_on(apply_status(
            &lease, &sub, &row, "past_due", new_failed, false,
        ))
        .unwrap();
        // Param 5 (SQL ?6) is payment_failed_at; it stays at the original 1_795_000_000.
        assert_eq!(db.0.borrow()[5], kofra_store::Value::Int(1_795_000_000));
    }

    #[test]
    fn paused_collection_persists_payment_verification_atomically_with_suspension() {
        use std::cell::RefCell;
        struct RecordDb(RefCell<Vec<(String, Vec<kofra_store::Value>)>>);
        impl Db for RecordDb {
            async fn run(
                &self,
                stmt: &kofra_store::Stmt,
            ) -> Result<kofra_store::Done, kofra_store::DbError> {
                self.0
                    .borrow_mut()
                    .push((stmt.sql.clone(), stmt.params.clone()));
                Ok(kofra_store::Done {
                    rows: Vec::new(),
                    changes: 1,
                })
            }
            async fn batch(
                &self,
                _: &[kofra_store::Stmt],
            ) -> Result<Vec<kofra_store::Done>, kofra_store::DbError> {
                Err(kofra_store::DbError::Other)
            }
        }
        struct FailDb(RefCell<usize>);
        impl Db for FailDb {
            async fn run(
                &self,
                _: &kofra_store::Stmt,
            ) -> Result<kofra_store::Done, kofra_store::DbError> {
                *self.0.borrow_mut() += 1;
                Err(kofra_store::DbError::Other)
            }
            async fn batch(
                &self,
                _: &[kofra_store::Stmt],
            ) -> Result<Vec<kofra_store::Done>, kofra_store::DbError> {
                Err(kofra_store::DbError::Other)
            }
        }
        let policy = super::super::tests::test_policy();
        let plan = Plan::find(&policy, "storage-1m").unwrap();
        let start = now() - 60;
        let invoice_json = serde_json::json!({
            "id": "in_paid",
            "status": "paid",
            "amount_paid": 1000,
            "collection_method": "charge_automatically",
            "lines": {"data": [], "has_more": false},
            "total_taxes": [{"amount": 0}],
            "payments": {
                "has_more": false,
                "data": [{"status": "paid", "amount_paid": 1000, "payment": {"type": "payment_intent"}}]
            }
        });
        let mut sub_json = serde_json::json!({
            "id": "sub_fixture",
            "customer": "cus_fixture",
            "livemode": false,
            "status": "active",
            "collection_method": "charge_automatically",
            "default_payment_method": {"type": "card", "customer": "cus_fixture"},
            "pause_collection": {"behavior": "void"},
            "ended_at": null,
            "start_date": start,
            "cancel_at": null,
            "cancel_at_period_end": false,
            "latest_invoice": invoice_json,
            "items": {
                "has_more": false,
                "data": [
                    item("price_base", Some("mtr_storage"), None, 100 + 30 * 86_400),
                    item("price_over", Some("mtr_download"), None, 100 + 30 * 86_400)
                ]
            }
        });
        let sub: Subscription = serde_json::from_value(sub_json.take()).unwrap();
        let row = Row(vec![
            ("status".into(), "active".into()),
            ("base_price_id".into(), "price_base".into()),
            ("overage_price_id".into(), "price_over".into()),
            ("storage_meter_id".into(), "mtr_storage".into()),
            ("download_meter_id".into(), "mtr_download".into()),
            ("ever_billed".into(), 0_i64.into()),
            ("payment_verified".into(), 0_i64.into()),
            ("payment_failed_at".into(), kofra_store::Value::Null),
            ("billing_ended_at".into(), kofra_store::Value::Null),
            ("contract_started_at".into(), start.into()),
        ]);

        let db = RecordDb(RefCell::new(Vec::new()));
        pollster::block_on(reconcile_active(
            &db::Lease::held(&db, "ws_1"),
            &stripe::Stripe::offline(false),
            &sub,
            &row,
            &plan,
            0,
            &policy,
        ))
        .unwrap();
        let writes = db.0.borrow();
        assert_eq!(writes.len(), 1, "expected a single atomic fenced update");
        assert!(writes[0].0.contains("payment_verified = CASE WHEN ?11 = 1"));
        assert_eq!(writes[0].1[3], kofra_store::Value::Text("suspended".into()));
        assert_eq!(writes[0].1[4], kofra_store::Value::Int(1));
        assert_eq!(writes[0].1[10], kofra_store::Value::Int(1));

        let fail = FailDb(RefCell::new(0));
        let err = pollster::block_on(reconcile_active(
            &db::Lease::held(&fail, "ws_1"),
            &stripe::Stripe::offline(false),
            &sub,
            &row,
            &plan,
            0,
            &policy,
        ));
        assert!(err.is_err());
        assert_eq!(*fail.0.borrow(), 1);
    }

    #[derive(Clone)]
    struct ActionRecord {
        kind: String,
        requested_at: i64,
        manual_review: Option<i64>,
    }

    struct ActionState {
        contract_started_at: Option<i64>,
        cancellation_scheduled_at: Option<i64>,
        actions: Vec<ActionRecord>,
    }

    struct ActionDb(std::cell::RefCell<ActionState>);

    impl ActionDb {
        fn account_row(&self) -> Row {
            let state = self.0.borrow();
            Row(vec![
                ("status".into(), "active".into()),
                ("attempt_id".into(), kofra_store::Value::Null),
                ("subscription_id".into(), "sub_fixture".into()),
                ("base_price_id".into(), "price_base".into()),
                ("overage_price_id".into(), "price_over".into()),
                ("ever_billed".into(), 1i64.into()),
                ("payment_verified".into(), 1i64.into()),
                (
                    "contract_started_at".into(),
                    state.contract_started_at.into(),
                ),
                (
                    "cancellation_scheduled_at".into(),
                    state.cancellation_scheduled_at.into(),
                ),
            ])
        }
    }

    impl Db for ActionDb {
        async fn run(
            &self,
            stmt: &kofra_store::Stmt,
        ) -> Result<kofra_store::Done, kofra_store::DbError> {
            let mut state = self.0.borrow_mut();
            if stmt.sql == super::super::actions::PENDING_ACTION_SQL {
                let rows = state
                    .actions
                    .iter()
                    .find(|action| action.manual_review != Some(0))
                    .map(|action| Row(vec![("kind".into(), action.kind.as_str().into())]))
                    .into_iter()
                    .collect();
                return Ok(kofra_store::Done { rows, changes: 0 });
            }
            if stmt
                .sql
                .starts_with("UPDATE billing_customer_actions SET manual_review = 0")
            {
                let refund_end = match stmt.params.get(4) {
                    Some(&kofra_store::Value::Int(at)) => at,
                    _ => return Err(kofra_store::DbError::Other),
                };
                let mut changes = 0;
                for action in &mut state.actions {
                    if action.kind == "cancel"
                        && action.manual_review.is_none()
                        && action.requested_at > refund_end
                    {
                        action.manual_review = Some(0);
                        changes += 1;
                    }
                }
                return Ok(kofra_store::Done {
                    rows: Vec::new(),
                    changes,
                });
            }
            if stmt
                .sql
                .contains("contract_started_at = coalesce(contract_started_at, ?9)")
            {
                if state.contract_started_at.is_none()
                    && let Some(&kofra_store::Value::Int(start)) = stmt.params.get(8)
                {
                    state.contract_started_at = Some(start);
                }
                state.cancellation_scheduled_at = match stmt.params.get(9) {
                    Some(&kofra_store::Value::Int(at)) => Some(at),
                    _ => None,
                };
            }
            Ok(kofra_store::Done {
                rows: Vec::new(),
                changes: 1,
            })
        }

        async fn batch(
            &self,
            _: &[kofra_store::Stmt],
        ) -> Result<Vec<kofra_store::Done>, kofra_store::DbError> {
            Err(kofra_store::DbError::Other)
        }
    }

    fn active_subscription(start: i64, period_end: i64, cancel_at: Option<i64>) -> Subscription {
        let day = 86_400;
        let clock = now();
        serde_json::from_value(serde_json::json!({
            "id": "sub_fixture",
            "customer": "cus_fixture",
            "livemode": false,
            "status": "active",
            "default_payment_method": null,
            "collection_method": "charge_automatically",
            "ended_at": null,
            "start_date": start,
            "cancel_at": cancel_at,
            "cancel_at_period_end": false,
            "latest_invoice": null,
            "items": {
                "data": [
                    {
                        "price": {"id": "price_base", "unit_amount": 60_000, "recurring": {"meter": null}},
                        "quantity": 1,
                        "current_period_start": start,
                        "current_period_end": period_end
                    },
                    {
                        "price": {"id": "price_over", "unit_amount": null, "recurring": {"meter": "mtr_download"}},
                        "current_period_start": clock - day,
                        "current_period_end": clock + 27 * day
                    }
                ],
                "has_more": false
            }
        }))
        .unwrap()
    }

    #[test]
    fn legacy_unclassified_cancel_stays_pending_when_refund_window_shrinks() {
        let day = 86_400;
        let start = now() - 20 * day;
        let period_end = start + 365 * day;
        let mut policy = super::super::tests::test_policy();
        policy.refund_window_days = 7;
        let plan = Plan::find(&policy, "vault-12m").unwrap();
        let db = ActionDb(std::cell::RefCell::new(ActionState {
            contract_started_at: Some(start),
            cancellation_scheduled_at: None,
            actions: vec![ActionRecord {
                kind: "cancel".into(),
                requested_at: start + 10 * day,
                manual_review: None,
            }],
        }));
        let sub = active_subscription(start, period_end, None);
        let row = db.account_row();
        pollster::block_on(reconcile_active(
            &db::Lease::for_test(&db, "ws_fixture"),
            &stripe::Stripe::offline(false),
            &sub,
            &row,
            &plan,
            period_end,
            &policy,
        ))
        .unwrap();
        let after = pollster::block_on(super::super::actions::status(
            &db,
            "ws_fixture",
            Some(&db.account_row()),
            &policy,
        ))
        .unwrap();
        assert_eq!(
            after["pending"], true,
            "legacy cancel accepted under a wider refund window must stay pending"
        );
    }

    #[test]
    fn legacy_unclassified_cancel_stays_pending_when_contract_start_arrives_later() {
        let day = 86_400;
        let start = now() - 20 * day;
        let period_end = start + 365 * day;
        let policy = super::super::tests::test_policy();
        let plan = Plan::find(&policy, "vault-12m").unwrap();
        let db = ActionDb(std::cell::RefCell::new(ActionState {
            contract_started_at: None,
            cancellation_scheduled_at: None,
            actions: vec![ActionRecord {
                kind: "cancel".into(),
                requested_at: start + 19 * day,
                manual_review: None,
            }],
        }));
        let sub = active_subscription(start, period_end, None);
        for step in 0..2 {
            let row = db.account_row();
            pollster::block_on(reconcile_active(
                &db::Lease::for_test(&db, "ws_fixture"),
                &stripe::Stripe::offline(false),
                &sub,
                &row,
                &plan,
                period_end,
                &policy,
            ))
            .unwrap();
            let after = pollster::block_on(super::super::actions::status(
                &db,
                "ws_fixture",
                Some(&db.account_row()),
                &policy,
            ))
            .unwrap();
            assert_eq!(
                after["pending"], true,
                "legacy cancel accepted without contract_started_at must stay pending after webhook {step}"
            );
        }
        assert_eq!(db.0.borrow().contract_started_at, Some(start));
    }

    #[test]
    fn active_reconciliation_recovers_interrupted_writes_and_clears_resumed_automatic_cancel() {
        let day = 86_400;
        let start = now() - 20 * day;
        let period_end = start + 365 * day;
        let policy = super::super::tests::test_policy();
        let plan = Plan::find(&policy, "vault-12m").unwrap();
        let db = ActionDb(std::cell::RefCell::new(ActionState {
            contract_started_at: Some(start),
            cancellation_scheduled_at: None,
            actions: Vec::new(),
        }));
        let scheduled = active_subscription(start, period_end, Some(period_end));
        let row = db.account_row();
        pollster::block_on(reconcile_active(
            &db::Lease::for_test(&db, "ws_fixture"),
            &stripe::Stripe::offline(false),
            &scheduled,
            &row,
            &plan,
            period_end,
            &policy,
        ))
        .unwrap();
        let recovered = pollster::block_on(super::super::actions::status(
            &db,
            "ws_fixture",
            Some(&db.account_row()),
            &policy,
        ))
        .unwrap();
        assert_eq!(recovered["pending"], true);
        assert_eq!(recovered["ends_at"], period_end);

        db.0.borrow_mut().actions.push(ActionRecord {
            kind: "cancel".into(),
            requested_at: start + 19 * day,
            manual_review: Some(0),
        });
        let active = active_subscription(start, period_end, None);
        let row = db.account_row();
        pollster::block_on(reconcile_active(
            &db::Lease::for_test(&db, "ws_fixture"),
            &stripe::Stripe::offline(false),
            &active,
            &row,
            &plan,
            period_end,
            &policy,
        ))
        .unwrap();
        let resumed = pollster::block_on(super::super::actions::status(
            &db,
            "ws_fixture",
            Some(&db.account_row()),
            &policy,
        ))
        .unwrap();
        assert_eq!(resumed["pending"], false);
        assert!(resumed["ends_at"].is_null());
    }

    #[test]
    fn webhook_subscription_readers_enforce_field_presence_expansion_and_unique_keys() {
        let valid_sub = serde_json::json!({
            "id": "sub_fixture",
            "customer": "cus_fixture",
            "livemode": false,
            "status": "active",
            "default_payment_method": {"type": "card", "customer": null},
            "collection_method": "charge_automatically",
            "ended_at": null,
            "start_date": 100,
            "cancel_at": null,
            "cancel_at_period_end": false,
            "latest_invoice": null,
            "items": {
                "has_more": false,
                "data": [{
                    "price": {
                        "id": "price_over",
                        "unit_amount": null,
                        "recurring": {"meter": null}
                    },
                    "current_period_start": 100,
                    "current_period_end": 200
                }]
            }
        });
        let parsed: Subscription = serde_json::from_value(valid_sub.clone()).unwrap();
        assert_eq!(parsed.ended_at, None);
        assert_eq!(parsed.cancel_at, None);
        assert_eq!(parsed.items.data[0].quantity, None);
        assert_eq!(
            parsed.default_payment_method.as_ref().unwrap().customer,
            None
        );

        // Required nullable fields on Subscription cannot be omitted.
        for field in [
            "default_payment_method",
            "ended_at",
            "cancel_at",
            "latest_invoice",
        ] {
            let mut omitted = valid_sub.clone();
            omitted.as_object_mut().unwrap().remove(field);
            assert!(
                serde_json::from_value::<Subscription>(omitted).is_err(),
                "{field}"
            );
        }

        // Unexpanded strings for expanded fields fail closed.
        let mut unexpanded_pm = valid_sub.clone();
        unexpanded_pm["default_payment_method"] = "pm_fixture".into();
        assert!(serde_json::from_value::<Subscription>(unexpanded_pm).is_err());

        let mut unexpanded_inv = valid_sub.clone();
        unexpanded_inv["latest_invoice"] = "in_fixture".into();
        assert!(serde_json::from_value::<Subscription>(unexpanded_inv).is_err());

        // PaymentMethod.customer is nullable & required; expanded object or omission fails.
        let mut omitted_pm_cus = valid_sub.clone();
        omitted_pm_cus["default_payment_method"] = serde_json::json!({"type": "card"});
        assert!(serde_json::from_value::<Subscription>(omitted_pm_cus).is_err());

        let mut expanded_pm_cus = valid_sub.clone();
        expanded_pm_cus["default_payment_method"] =
            serde_json::json!({"type": "card", "customer": {"id": "cus_fixture"}});
        assert!(serde_json::from_value::<Subscription>(expanded_pm_cus).is_err());

        // Item.quantity is optional (omitted on metered items) and never null.
        let mut null_qty = valid_sub.clone();
        null_qty["items"]["data"][0]["quantity"] = Value::Null;
        assert!(serde_json::from_value::<Subscription>(null_qty).is_err());

        // ItemPrice.unit_amount and ItemRecurrence.meter are nullable & required.
        let mut omitted_amount = valid_sub.clone();
        omitted_amount["items"]["data"][0]["price"]
            .as_object_mut()
            .unwrap()
            .remove("unit_amount");
        assert!(serde_json::from_value::<Subscription>(omitted_amount).is_err());

        let mut omitted_meter = valid_sub;
        omitted_meter["items"]["data"][0]["price"]["recurring"]
            .as_object_mut()
            .unwrap()
            .remove("meter");
        assert!(serde_json::from_value::<Subscription>(omitted_meter).is_err());

        // MeterSubscription.cancel_at is nullable & required.
        let valid_meter = serde_json::json!({
            "id": "sub_fixture",
            "customer": "cus_fixture",
            "livemode": false,
            "status": "active",
            "cancel_at": null,
            "items": {
                "has_more": false,
                "data": [{
                    "price": {
                        "id": "price_over",
                        "unit_amount": null,
                        "recurring": {"meter": "mtr_download"}
                    },
                    "current_period_start": 100,
                    "current_period_end": 200
                }]
            }
        });
        assert!(serde_json::from_value::<MeterSubscription>(valid_meter.clone()).is_ok());
        let mut omitted_cancel = valid_meter;
        omitted_cancel.as_object_mut().unwrap().remove("cancel_at");
        assert!(serde_json::from_value::<MeterSubscription>(omitted_cancel).is_err());

        // Repeated keys in raw bytes are rejected.
        let dup_cancel = r#"{
            "id": "sub_fixture", "customer": "cus_fixture", "livemode": false,
            "status": "active", "cancel_at": null, "cancel_at": 150,
            "items": {"has_more": false, "data": []}
        }"#;
        assert!(serde_json::from_str::<MeterSubscription>(dup_cancel).is_err());

        let dup_qty = r#"{
            "id": "sub_fixture", "customer": "cus_fixture", "livemode": false,
            "status": "active", "default_payment_method": null,
            "collection_method": "charge_automatically", "ended_at": null,
            "start_date": 100, "cancel_at": null, "cancel_at_period_end": false,
            "latest_invoice": null,
            "items": {"has_more": false, "data": [{
                "price": {"id": "price_base", "unit_amount": 6000, "recurring": {"meter": null}},
                "quantity": 1, "quantity": 2,
                "current_period_start": 100, "current_period_end": 200
            }]}
        }"#;
        assert!(serde_json::from_str::<Subscription>(dup_qty).is_err());
    }
}
