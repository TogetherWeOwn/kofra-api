use kofra_api_core::ports::Storage as _;
use kofra_api_types::AccountAccess;
use kofra_store::{Db, Row, Value};
use serde::Deserialize;
use serde_json::json;
use worker::Env;

use super::catalog::FirstTerm;
use super::policy::{Policy, Terms};
use super::{
    BillingResult, Fault, Plan, db, nonce, now, price, stripe, stripe_config, usage, variable,
};
use crate::{Settings, StoragePlane};

#[derive(Deserialize)]
pub(super) struct Checkout {
    pub id: String,
    pub livemode: bool,
    pub status: String,
    pub customer: String,
    #[serde(deserialize_with = "Option::deserialize")]
    pub subscription: Option<String>,
    #[serde(deserialize_with = "Option::deserialize")]
    pub client_reference_id: Option<String>,
    pub metadata: CheckoutMetadata,
    #[serde(deserialize_with = "Option::deserialize")]
    pub url: Option<String>,
}

#[derive(Deserialize)]
pub(super) struct CheckoutMetadata {
    #[serde(
        default,
        deserialize_with = "kofra_api_types::bounded::deserialize_present"
    )]
    pub kofra_attempt: Option<String>,
}

impl Checkout {
    pub(super) fn check(
        &self,
        live: bool,
        customer: &str,
        workspace: &str,
        attempt: &str,
    ) -> BillingResult<()> {
        if self.livemode != live
            || self.customer != customer
            || self.client_reference_id.as_deref() != Some(workspace)
            || self.metadata.kofra_attempt.as_deref() != Some(attempt)
            || !stripe::checkout_id(&self.id, live)
        {
            return Err(Fault::Unavailable);
        }
        Ok(())
    }
}

#[derive(Deserialize)]
struct Customer {
    id: String,
    livemode: bool,
}

#[derive(Deserialize)]
struct CustomerInvoiceSettings {
    #[serde(flatten)]
    customer: Customer,
    invoice_settings: InvoiceSettings,
}

#[derive(Deserialize)]
struct InvoiceSettings {
    #[serde(deserialize_with = "Option::deserialize")]
    footer: Option<String>,
}

#[derive(Deserialize)]
struct Link {
    url: String,
    livemode: bool,
}

#[derive(Deserialize)]
struct Price {
    id: String,
    active: bool,
    livemode: bool,
    currency: String,
    product: String,
    billing_scheme: String,
    #[serde(deserialize_with = "Option::deserialize")]
    unit_amount_decimal: Option<String>,
    #[serde(deserialize_with = "Option::deserialize")]
    unit_amount: Option<i64>,
    #[serde(deserialize_with = "Option::deserialize")]
    transform_quantity: Option<serde_json::Value>,
    tax_behavior: String,
    recurring: Recurring,
}

#[derive(Deserialize)]
struct Recurring {
    interval: String,
    interval_count: u64,
    usage_type: String,
    #[serde(deserialize_with = "Option::deserialize")]
    meter: Option<String>,
}

async fn verify_price(
    stripe: &stripe::Stripe,
    id: &str,
    interval: &str,
    interval_count: u8,
    meter: Option<&str>,
    cents: f64,
    tax_inclusive: bool,
) -> BillingResult<String> {
    let p: Price = stripe.get(&format!("/prices/{id}")).await?;
    let actual = p
        .unit_amount_decimal
        .as_ref()
        .and_then(|value| value.parse::<f64>().ok())
        .or_else(|| p.unit_amount.map(|amount| amount as f64));
    if p.id != id
        || !stripe::object_id(&p.product, "prod_")
        || p.billing_scheme != "per_unit"
        || p.transform_quantity.is_some()
        || actual.is_none_or(|value| !value.is_finite() || (value - cents).abs() > 1e-9)
        || p.tax_behavior
            != if tax_inclusive {
                "inclusive"
            } else {
                "exclusive"
            }
        || !p.active
        || p.livemode != stripe.live
        || p.currency != "usd"
        || p.recurring.interval != interval
        || p.recurring.interval_count != u64::from(interval_count)
        || p.recurring.usage_type
            != if meter.is_some() {
                "metered"
            } else {
                "licensed"
            }
        || p.recurring.meter.as_deref() != meter
    {
        return Err(Fault::Unavailable);
    }
    Ok(p.product)
}

#[derive(Deserialize)]
struct Coupon {
    id: String,
    valid: bool,
    duration: String,
    #[serde(deserialize_with = "Option::deserialize")]
    currency: Option<String>,
    #[serde(deserialize_with = "Option::deserialize")]
    percent_off: Option<f64>,
    #[serde(deserialize_with = "Option::deserialize")]
    amount_off: Option<u64>,
    #[serde(
        default,
        deserialize_with = "kofra_api_types::bounded::deserialize_present"
    )]
    applies_to: Option<CouponScope>,
}

#[derive(Deserialize)]
struct CouponScope {
    products: Vec<String>,
}

fn needs_consent_before_recovery(started_at: i64, clock: i64) -> bool {
    clock < started_at + 23 * 3600
}

fn first_term_matches(
    full_cents: u64,
    expected_cents: u64,
    percent_off: Option<f64>,
    amount_off: Option<u64>,
    currency: Option<&str>,
) -> bool {
    let actual = match (percent_off, amount_off) {
        (Some(percent), None) => super::catalog::basis_points(percent)
            .filter(|&bps| bps > 0)
            .map(|bps| super::catalog::discounted(full_cents, bps)),
        (None, Some(amount)) if currency == Some("usd") => full_cents.checked_sub(amount),
        _ => None,
    };
    actual == Some(expected_cents)
}

async fn verify_first_term(
    stripe: &stripe::Stripe,
    first: &FirstTerm,
    product: &str,
    full_cents: u64,
) -> BillingResult<()> {
    if !stripe::object_id(&first.coupon_id, "") {
        return Err(Fault::Unavailable);
    }
    let coupon: Coupon = stripe
        .get(&format!(
            "/coupons/{}?expand%5B%5D=applies_to",
            first.coupon_id
        ))
        .await?;
    if coupon.id != first.coupon_id
        || !coupon.valid
        || coupon.duration != "once"
        || !coupon
            .applies_to
            .is_some_and(|scope| scope.products.as_slice() == [product])
        || !first_term_matches(
            full_cents,
            first.cents,
            coupon.percent_off,
            coupon.amount_off,
            coupon.currency.as_deref(),
        )
    {
        return Err(Fault::Unavailable);
    }
    Ok(())
}

pub(super) fn meter_id(env: &Env, setting: &str) -> BillingResult<String> {
    variable(env, setting)
        .filter(|id| stripe::object_id(id, "mtr_"))
        .ok_or(Fault::Unavailable)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Selection {
    plan: String,
    auto_renew_consent: bool,
    terms_revision: String,
    start_now: bool,
    tax_region: String,
}

pub(super) struct Disclosures<'a> {
    pub policy: &'a Policy,
    pub terms: &'a Terms,
    pub owner: &'a str,
    pub workspace: &'a str,
    pub tenant: &'a str,
}

impl Selection {
    fn check(&self, disclosures: &Disclosures<'_>, plan: &Plan) -> BillingResult<()> {
        if !self.auto_renew_consent
            || self.terms_revision != disclosures.terms.revision
            || !matches!(self.tax_region.as_str(), "EU" | "UK" | "other")
            || (plan.interval() == "year" && !disclosures.policy.annual_auto_renew)
        {
            return Err(Fault::Invalid);
        }
        Ok(())
    }
}

pub(super) async fn checkout(
    db: &impl Db,
    env: &Env,
    settings: &Settings,
    storage: &StoragePlane,
    body: &[u8],
    disclosures: Disclosures<'_>,
) -> BillingResult<serde_json::Value> {
    let Disclosures {
        workspace, tenant, ..
    } = disclosures;
    if body.len() > 512 {
        return Err(Fault::Invalid);
    }
    let selection: Selection = serde_json::from_slice(body).map_err(|_| Fault::Invalid)?;
    let plan = Plan::find(disclosures.policy, &selection.plan)?;
    selection.check(&disclosures, &plan)?;
    let tenant_state = storage
        .tenant(tenant)
        .await
        .map_err(|_| Fault::Unavailable)?;
    if tenant_state.access != AccountAccess::Full {
        return Err(Fault::AccountUnavailable);
    }
    let current = usage::current(storage, tenant).await;
    let storage_limit = current.as_ref().and_then(|usage| usage.storage_limit_bytes);
    if super::production(env)
        && (tenant_state.limits.storage_bytes != storage_limit
            || !super::plan_available(&plan, true, storage_limit))
    {
        return Err(Fault::NotFound);
    }
    if !usage::checkout_ready(storage, tenant, current.as_ref()).await {
        return Err(Fault::Unavailable);
    }
    let stripe = stripe_config(env)?;
    db::run(
        db,
        "INSERT OR IGNORE INTO billing_accounts (workspace_id)
         SELECT ?1 WHERE EXISTS (SELECT 1 FROM api_workspaces WHERE id = ?1 AND state = 'active')",
        vec![workspace.into()],
    )
    .await?;
    let lease = db::Lease::acquire_active(db, workspace).await?;
    let outcome = checkout_locked(
        &lease,
        env,
        settings,
        &stripe,
        plan,
        &selection,
        &disclosures,
    )
    .await;
    lease.finish(outcome).await
}

async fn checkout_locked(
    lease: &db::Lease<'_, impl Db>,
    env: &Env,
    settings: &Settings,
    stripe: &stripe::Stripe,
    plan: Plan,
    selection: &Selection,
    disclosures: &Disclosures<'_>,
) -> BillingResult<serde_json::Value> {
    let mut row = db::account(lease.db, lease.workspace)
        .await?
        .ok_or(Fault::Unavailable)?;
    if row.opt_text("subscription_id")?.is_some() {
        if !first_payment_expired(&row)? {
            return Err(Fault::Conflict);
        }
        let (set, args) = reset_checkout();
        lease
            .update(
                &format!("{set}, subscription_id = NULL, billing_ended_at = NULL"),
                args,
            )
            .await?;
        row = db::account(lease.db, lease.workspace)
            .await?
            .ok_or(Fault::Unavailable)?;
    }
    if let Some(attempt) = row.opt_text("attempt_id")?
        && row.opt_text("customer_id")?.is_none()
        && now() >= row.i64("attempt_started_at")? + 25 * 60
    {
        if needs_consent_before_recovery(row.i64("attempt_started_at")?, now()) {
            require_consent(lease.db, &attempt, selection).await?;
        }
        recover_customer(lease, stripe, &row).await?;
        // This attempt never had a customer, so it cannot have an open Checkout session. Its
        // Founders place stays held, so no other workspace can take it before the next attempt.
        lease
            .update(
                "plan = NULL, plan_snapshot = NULL, base_price_id = NULL, overage_price_id = NULL,
                 first_term_coupon_id = NULL, attempt_id = NULL, attempt_started_at = NULL,
                 status = 'none'",
                vec![],
            )
            .await?;
        row = db::account(lease.db, lease.workspace)
            .await?
            .ok_or(Fault::Unavailable)?;
    }
    let current = existing_checkout(stripe, &row).await?;
    if let Some(session) = current {
        session.check(
            stripe.live,
            &row.text("customer_id")?,
            lease.workspace,
            &row.text("attempt_id")?,
        )?;
        if session.status == "open" && row.text("plan")? == plan.id {
            require_consent(lease.db, &row.text("attempt_id")?, selection).await?;
            set_invoice_footer(stripe, &session.customer, disclosures.terms).await?;
            count_checkout(lease, env, &session.id, &plan.id).await;
            return checkout_link(session);
        }
        if session.status != "expired" {
            return Err(Fault::Conflict);
        }
        let (set, args) = reset_checkout();
        lease.update(set, args).await?;
        row = db::account(lease.db, lease.workspace)
            .await?
            .ok_or(Fault::Unavailable)?;
    }
    if row.opt_text("attempt_id")?.is_some()
        && row.opt_text("customer_id")?.is_some()
        && now() >= row.i64("attempt_started_at")? + 3660
    {
        let (set, args) = reset_checkout();
        lease.update(set, args).await?;
        row = db::account(lease.db, lease.workspace)
            .await?
            .ok_or(Fault::Unavailable)?;
    }
    let retry = row.opt_text("attempt_id")?.is_some();
    if retry && row.text("plan")? != plan.id {
        return Err(Fault::Conflict);
    }
    if !retry {
        let policy = disclosures.policy;
        let inclusive = policy
            .tax_inclusive_display_regions
            .contains(&selection.tax_region);
        let suffix = if inclusive { "_TAX_INCLUSIVE" } else { "" };
        let base = price(env, &format!("{}{suffix}", plan.setting))?;
        let overage = price(env, &format!("STRIPE_PRICE_DOWNLOAD_OVERAGE{suffix}"))?;
        if base == overage {
            return Err(Fault::Unavailable);
        }
        let base_meter = if plan.capacity_tb.is_some() {
            None
        } else {
            Some(meter_id(env, &plan.meter_setting())?)
        };
        let download_meter = meter_id(env, "STRIPE_METER_DOWNLOAD")?;
        let cents = plan.cents as f64
            / if base_meter.is_some() {
                1_000_000.0
            } else {
                1.0
            };
        let product = verify_price(
            stripe,
            &base,
            plan.interval(),
            plan.interval_count(),
            base_meter.as_deref(),
            cents,
            inclusive,
        )
        .await?;
        verify_price(
            stripe,
            &overage,
            "month",
            1,
            Some(&download_meter),
            policy.price_extra_per_gb * 0.1,
            inclusive,
        )
        .await?;
        let first = plan.first_term.as_ref();
        if let Some(first) = first {
            verify_first_term(stripe, first, &product, plan.cents).await?;
        }
        let attempt = nonce();
        let terms = serde_json::to_string(disclosures.terms).map_err(|_| Fault::Unavailable)?;
        let reserved = lease
            .reserve_checkout_with_consent(
                vec![
                    (&plan.id).into(),
                    base.into(),
                    overage.into(),
                    (&attempt).into(),
                    now().into(),
                    i64::from(plan.founders_cap.is_some()).into(),
                    plan.founders_cap
                        .map_or(Value::Null, |cap| i64::from(cap).into()),
                    first.map_or(Value::Null, |discount| (&discount.coupon_id).into()),
                    plan.founder_group().map_or(Value::Null, Value::from),
                    plan.snapshot()?.into(),
                ],
                vec![
                    attempt.into(),
                    disclosures.owner.into(),
                    (&selection.plan).into(),
                    (&selection.terms_revision).into(),
                    i64::from(selection.start_now).into(),
                    (&selection.tax_region).into(),
                    terms.into(),
                ],
            )
            .await?;
        if !reserved {
            return Err(Fault::Conflict);
        }
        row = db::account(lease.db, lease.workspace)
            .await?
            .ok_or(Fault::Unavailable)?;
    }
    let started = row.i64("attempt_started_at")?;
    // Stripe may discard POST idempotency keys after 24 hours. An unresolved
    // create past this window needs reconciliation before another purchase.
    if now() >= started + 23 * 3600 {
        return Err(Fault::Unavailable);
    }
    let attempt = row.text("attempt_id")?;
    require_consent(lease.db, &attempt, selection).await?;
    let customer = customer(lease, stripe, &row).await?;
    set_invoice_footer(stripe, &customer, disclosures.terms).await?;
    let plan_id = plan.id.clone();
    let session = create_checkout(
        stripe,
        settings,
        &row,
        lease.workspace,
        &customer,
        plan,
        started,
    )
    .await?;
    session.check(stripe.live, &customer, lease.workspace, &attempt)?;
    lease
        .update("checkout_id = ?4", vec![(&session.id).into()])
        .await?;
    count_checkout(lease, env, &session.id, &plan_id).await;
    checkout_link(session)
}

async fn count_checkout(lease: &db::Lease<'_, impl Db>, env: &Env, session: &str, plan: &str) {
    if !super::self_serve(env) {
        return;
    }
    let marked = lease
        .mark_checkout_counted(session)
        .await
        .unwrap_or_else(|_| {
            worker::console_error!("funnel: checkout mark failed; count dropped");
            false
        });
    if marked {
        crate::funnel::count(env, crate::funnel::Step::CheckoutStart, Some(plan));
    }
}

#[derive(Deserialize)]
pub(super) struct SessionList {
    pub data: Vec<Checkout>,
    pub has_more: bool,
}

impl SessionList {
    pub(super) fn only_checkout_for(
        self,
        live: bool,
        customer: &str,
        workspace: &str,
        subscription: &str,
    ) -> Option<Checkout> {
        let [session] = <[Checkout; 1]>::try_from(self.data).ok()?;
        let attempt = session.metadata.kofra_attempt.as_deref()?;
        let proven = !self.has_more
            && session.subscription.as_deref() == Some(subscription)
            && session.check(live, customer, workspace, attempt).is_ok();
        proven.then_some(session)
    }
}

async fn existing_checkout(stripe: &stripe::Stripe, row: &Row) -> BillingResult<Option<Checkout>> {
    if let Some(id) = row.opt_text("checkout_id")? {
        return get_checkout(stripe, &id).await.map(Some);
    }
    let Some(attempt) = row.opt_text("attempt_id")? else {
        return Ok(None);
    };
    let started = row.i64("attempt_started_at")?;
    if now() < started + 25 * 60 {
        return Ok(None);
    }
    let Some(customer) = row.opt_text("customer_id")? else {
        return Err(Fault::Unavailable);
    };
    if !stripe::object_id(&customer, "cus_") {
        return Err(Fault::Unavailable);
    }
    let since = started.saturating_sub(600);
    let sessions: SessionList = stripe
        .get(&format!(
            "/checkout/sessions?customer={customer}&created%5Bgte%5D={since}&limit=100"
        ))
        .await?;
    if sessions.has_more {
        return Err(Fault::Unavailable);
    }
    if let Some(session) = sessions
        .data
        .into_iter()
        .find(|s| s.metadata.kofra_attempt.as_deref() == Some(attempt.as_str()))
    {
        return Ok(Some(session));
    }
    if now() < started + 3660 {
        return Err(Fault::Conflict);
    }
    Ok(None)
}

async fn require_consent(db: &impl Db, attempt: &str, selection: &Selection) -> BillingResult<()> {
    let row = db::one(db,
        "SELECT attempt_id FROM billing_checkout_consent
         WHERE attempt_id = ?1 AND terms_revision = ?2 AND plan = ?3 AND start_now = ?4 AND tax_region = ?5",
        vec![attempt.into(), (&selection.terms_revision).into(), (&selection.plan).into(),
             i64::from(selection.start_now).into(), (&selection.tax_region).into()]
    ).await?;
    if row.is_none() {
        return Err(Fault::Conflict);
    }
    Ok(())
}

#[derive(Deserialize)]
struct CustomerSearch {
    data: Vec<Customer>,
    has_more: bool,
}

#[derive(Deserialize)]
struct CustomerList {
    data: Vec<ListedCustomer>,
    has_more: bool,
}

#[derive(Deserialize)]
struct ListedCustomer {
    #[serde(flatten)]
    customer: Customer,
    metadata: CustomerMetadata,
}

#[derive(Deserialize)]
struct CustomerMetadata {
    #[serde(
        default,
        deserialize_with = "kofra_api_types::bounded::deserialize_present"
    )]
    kofra_workspace: Option<String>,
}

/// Stripe repeats its first answer to a known key for at least a day, errors included, so a
/// later try needs a new key. The key changes every ten minutes. In the last two of them no
/// customer is created: a request sent under the old key can finish, and `listed_customer`
/// sees what it made before the next key is used.
///
/// Only a workspace's first attempt starts with the workspace's own key. A later attempt can
/// begin while Stripe still repeats an error under that key.
const CUSTOMER_KEY_SECONDS: i64 = 600;
const CUSTOMER_CREATE_SECONDS: i64 = 480;

fn customer_key(workspace: &str, attempt: &str, first: bool, age: i64) -> Option<String> {
    if age % CUSTOMER_KEY_SECONDS >= CUSTOMER_CREATE_SECONDS {
        return None;
    }
    Some(match age / CUSTOMER_KEY_SECONDS {
        0 if first => format!("customer-{workspace}"),
        window => format!("customer-{attempt}-{window}"),
    })
}

/// Every attempt saves its consent in the batch that creates it, and consents stay.
async fn first_attempt(lease: &db::Lease<'_, impl Db>, attempt: &str) -> BillingResult<bool> {
    let earlier = db::one(
        lease.db,
        "SELECT attempt_id FROM billing_checkout_consent
         WHERE workspace_id = ?1 AND attempt_id <> ?2 LIMIT 1",
        vec![lease.workspace.into(), attempt.into()],
    )
    .await?;
    Ok(earlier.is_none())
}

const DUPLICATE_CUSTOMERS: &str =
    "billing: checkout stopped; a workspace has more than one Stripe customer";

/// Stripe's search can miss customers made in the last hour. Its list cannot, but it has no
/// workspace filter, so this reads every customer created since then.
async fn listed_customer(
    stripe: &stripe::Stripe,
    workspace: &str,
    since: i64,
) -> BillingResult<Option<Customer>> {
    let mut found = None;
    let mut after = String::new();
    for _ in 0..10 {
        let page: CustomerList = stripe
            .get(&format!(
                "/customers?created%5Bgte%5D={since}&limit=100{after}"
            ))
            .await?;
        if page.has_more {
            let last = page.data.last().ok_or(Fault::Unavailable)?;
            if !stripe::object_id(&last.customer.id, "cus_") {
                return Err(Fault::Unavailable);
            }
            after = format!("&starting_after={}", last.customer.id);
        }
        for listed in page.data {
            if listed.metadata.kofra_workspace.as_deref() == Some(workspace)
                && found.replace(listed.customer).is_some()
            {
                worker::console_error!("{DUPLICATE_CUSTOMERS}");
                return Err(Fault::Unavailable);
            }
        }
        if !page.has_more {
            return Ok(found);
        }
    }
    worker::console_error!("billing: checkout stopped; too many recent Stripe customers to check");
    Err(Fault::Unavailable)
}

async fn save_customer(
    lease: &db::Lease<'_, impl Db>,
    stripe: &stripe::Stripe,
    customer: Customer,
) -> BillingResult<String> {
    if customer.livemode != stripe.live || !stripe::object_id(&customer.id, "cus_") {
        return Err(Fault::Unavailable);
    }
    lease
        .update("customer_id = ?4", vec![(&customer.id).into()])
        .await?;
    Ok(customer.id)
}

async fn recover_customer(
    lease: &db::Lease<'_, impl Db>,
    stripe: &stripe::Stripe,
    row: &Row,
) -> BillingResult<()> {
    if now() < row.i64("attempt_started_at")? + 23 * 3600 {
        customer(lease, stripe, row).await?;
        return Ok(());
    }
    // Stripe only guarantees the create key for 24 hours. Search for a
    // matching customer; don't create another one after an ambiguous result.
    if !stripe::object_id(lease.workspace, "ws_") {
        return Err(Fault::Unavailable);
    }
    let query = format!(
        "/customers/search?query=metadata%5B%27kofra_workspace%27%5D%3A%27{}%27&limit=2",
        lease.workspace
    );
    let search: CustomerSearch = stripe.get(&query).await?;
    if search.has_more || search.data.len() > 1 {
        worker::console_error!("{DUPLICATE_CUSTOMERS}");
        return Err(Fault::Unavailable);
    }
    let found = match search.data.into_iter().next() {
        Some(found) => Some(found),
        None => listed_customer(stripe, lease.workspace, now() - 2 * 3600).await?,
    };
    if let Some(found) = found {
        save_customer(lease, stripe, found).await?;
    }
    Ok(())
}

async fn customer(
    lease: &db::Lease<'_, impl Db>,
    stripe: &stripe::Stripe,
    row: &Row,
) -> BillingResult<String> {
    if let Some(id) = row.opt_text("customer_id")? {
        return if stripe::object_id(&id, "cus_") {
            Ok(id)
        } else {
            Err(Fault::Unavailable)
        };
    }
    let started = row.i64("attempt_started_at")?;
    let attempt = row.text("attempt_id")?;
    let first = first_attempt(lease, &attempt).await?;
    let age = || (now() - started).max(0);
    let key = || customer_key(lease.workspace, &attempt, first, age());
    let chosen = key();
    let found = if age() < CUSTOMER_CREATE_SECONDS {
        None
    } else {
        listed_customer(stripe, lease.workspace, started - 600).await?
    };
    let customer = match found {
        Some(found) => found,
        None => {
            // The scan takes time. By now another try may have made the customer, on a
            // page that was already read, so only the key's own window may still create one.
            lease.ensure_held().await?;
            let key = chosen
                .filter(|chosen| key().as_ref() == Some(chosen))
                .ok_or(Fault::Unavailable)?;
            stripe
                .post(
                    "/customers",
                    &[("metadata[kofra_workspace]", lease.workspace)],
                    Some(&key),
                )
                .await?
        }
    };
    save_customer(lease, stripe, customer).await
}

async fn create_checkout(
    stripe: &stripe::Stripe,
    settings: &Settings,
    row: &Row,
    workspace: &str,
    customer: &str,
    plan: Plan,
    started: i64,
) -> BillingResult<Checkout> {
    let success = format!("{}/billing?checkout=done", settings.console_origin);
    let cancel = format!("{}/billing?checkout=cancelled", settings.console_origin);
    let base = row.text("base_price_id")?;
    let overage = row.text("overage_price_id")?;
    let attempt = row.text("attempt_id")?;
    let expires = (started + 3600).to_string();
    let coupon = row.opt_text("first_term_coupon_id")?;
    let mut fields = vec![
        // Checkout collects the first licensed invoice. Stripe's
        // payment_behavior parameter belongs to the direct subscription
        // endpoint; Checkout activation is verified by the paid receipt.
        ("mode", "subscription"),
        ("customer", customer),
        ("client_reference_id", workspace),
        ("success_url", &success),
        ("cancel_url", &cancel),
        ("expires_at", &expires),
        ("metadata[kofra_attempt]", &attempt),
        ("allowed_payment_method_types[0]", "card"),
        ("payment_method_collection", "always"),
        ("automatic_tax[enabled]", "true"),
        ("adaptive_pricing[enabled]", "false"),
        ("billing_address_collection", "required"),
        ("customer_update[address]", "auto"),
        ("subscription_data[billing_mode][type]", "flexible"),
        ("line_items[0][price]", &base),
    ];
    if plan.capacity_tb.is_some() {
        fields.push(("line_items[0][quantity]", "1"));
    }
    if let Some(coupon) = &coupon {
        fields.push(("discounts[0][coupon]", coupon));
    }
    if plan.interval() == "month" {
        fields.push(("line_items[1][price]", &overage));
    }
    stripe
        .post(
            "/checkout/sessions",
            &fields,
            Some(&format!("checkout-{attempt}")),
        )
        .await
}

async fn set_invoice_footer(
    stripe: &stripe::Stripe,
    customer: &str,
    terms: &Terms,
) -> BillingResult<()> {
    if !stripe::object_id(customer, "cus_") {
        return Err(Fault::Unavailable);
    }
    let footer = terms.invoice_footer();
    // Set Stripe's default before creating Checkout, which finalizes the first
    // invoice itself. A separate set also covers customers created by older builds
    // and leaves the existing customer and Checkout create keys reusable.
    let updated: CustomerInvoiceSettings = stripe
        .post(
            &format!("/customers/{customer}"),
            &[("invoice_settings[footer]", &footer)],
            None,
        )
        .await?;
    if updated.customer.id != customer
        || updated.customer.livemode != stripe.live
        || updated.invoice_settings.footer.as_deref() != Some(&footer)
    {
        return Err(Fault::Unavailable);
    }
    Ok(())
}

pub(super) async fn get_checkout(stripe: &stripe::Stripe, id: &str) -> BillingResult<Checkout> {
    if !stripe::checkout_id(id, stripe.live) {
        return Err(Fault::Unavailable);
    }
    let session: Checkout = stripe.get(&format!("/checkout/sessions/{id}")).await?;
    if session.id != id || session.livemode != stripe.live {
        return Err(Fault::Unavailable);
    }
    Ok(session)
}

fn checkout_link(session: Checkout) -> BillingResult<serde_json::Value> {
    let url = session
        .url
        .filter(|url| stripe::hosted_url(url, "checkout.stripe.com"))
        .ok_or(Fault::Conflict)?;
    if session.status != "open" {
        return Err(Fault::Conflict);
    }
    Ok(json!({ "url": url }))
}

pub(super) async fn portal(
    db: &impl Db,
    env: &Env,
    settings: &Settings,
    workspace: &str,
) -> BillingResult<serde_json::Value> {
    let stripe = stripe_config(env)?;
    let row = db::account(db, workspace).await?.ok_or(Fault::NotFound)?;
    let customer = row
        .opt_text("customer_id")?
        .filter(|id| stripe::object_id(id, "cus_"))
        .ok_or(Fault::NotFound)?;
    let configuration = variable(env, "STRIPE_PORTAL_CONFIGURATION")
        .filter(|id| stripe::object_id(id, "bpc_"))
        .ok_or(Fault::Unavailable)?;
    let config: serde_json::Value = stripe
        .get(&format!("/billing_portal/configurations/{configuration}"))
        .await?;
    if config["livemode"] != stripe.live
        || config["active"] != true
        || config["features"]["subscription_cancel"]["enabled"] != false
        || config["features"]["subscription_update"]["enabled"] != false
    {
        return Err(Fault::Unavailable);
    }
    let ret = format!("{}/billing", settings.console_origin);
    let link: Link = stripe
        .post(
            "/billing_portal/sessions",
            &[
                ("customer", &customer),
                ("return_url", &ret),
                ("configuration", &configuration),
            ],
            None,
        )
        .await?;
    if link.livemode != stripe.live || !stripe::hosted_url(&link.url, "billing.stripe.com") {
        return Err(Fault::Unavailable);
    }
    Ok(json!({ "url": link.url }))
}

/// Stripe reported that the linked subscription's first payment expired. A `canceled`
/// account never counts: its subscription may have run without this database seeing it.
pub(super) fn first_payment_expired(row: &Row) -> BillingResult<bool> {
    Ok(row.text("status")? == "incomplete_expired"
        && row.i64("ever_billed")? == 0
        && row.opt_u64("contract_started_at")?.is_none()
        && row.opt_u64("payment_failed_at")?.is_none())
}

pub(super) fn reset_checkout() -> (&'static str, Vec<Value>) {
    (
        "plan = NULL, plan_snapshot = NULL, founder_group = NULL, base_price_id = NULL, overage_price_id = NULL, first_term_coupon_id = NULL,
      attempt_id = NULL, attempt_started_at = NULL, checkout_id = NULL, status = 'none',
      founding_state = CASE WHEN founding_state = 1 THEN 0 ELSE founding_state END",
        vec![],
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn session(attempt: &str) -> Checkout {
        serde_json::from_value(json!({
            "id": "cs_test_fixture", "livemode": false, "status": "complete",
            "customer": "cus_fixture", "subscription": "sub_fixture",
            "client_reference_id": "ws_fixture", "metadata": {"kofra_attempt": attempt},
            "url": null
        }))
        .unwrap()
    }

    #[test]
    fn only_a_first_payment_that_expired_can_be_replaced() {
        let replaceable =
            |status: &str, billed: i64, contract: Option<i64>, failed: Option<i64>| {
                first_payment_expired(&Row(vec![
                    ("status".into(), status.into()),
                    ("ever_billed".into(), billed.into()),
                    ("contract_started_at".into(), contract.into()),
                    ("payment_failed_at".into(), failed.into()),
                ]))
                .unwrap()
            };
        assert!(replaceable("incomplete_expired", 0, None, None));
        assert!(!replaceable("incomplete_expired", 1, None, None));
        assert!(!replaceable("incomplete_expired", 0, Some(1), None));
        assert!(!replaceable("incomplete_expired", 0, None, Some(1)));
        for status in [
            "none",
            "canceled",
            "active",
            "past_due",
            "unpaid",
            "checkout_pending",
            "suspended",
        ] {
            assert!(!replaceable(status, 0, None, None), "{status}");
        }
    }

    #[test]
    fn a_session_completes_only_the_persisted_attempt() {
        let check = |live, customer, workspace, attempt| {
            session("attempt_new").check(live, customer, workspace, attempt)
        };
        assert!(check(false, "cus_fixture", "ws_fixture", "attempt_new").is_ok());
        assert!(check(false, "cus_fixture", "ws_fixture", "attempt_old").is_err());
        assert!(check(false, "cus_other", "ws_fixture", "attempt_new").is_err());
        assert!(check(false, "cus_fixture", "ws_other", "attempt_new").is_err());
        assert!(check(true, "cus_fixture", "ws_fixture", "attempt_new").is_err());
    }

    #[test]
    fn only_one_matching_session_is_the_checkout_that_made_a_subscription() {
        let made_by = |data: Vec<Checkout>, has_more, live, customer, workspace, subscription| {
            SessionList { data, has_more }
                .only_checkout_for(live, customer, workspace, subscription)
                .map(|checkout| checkout.id)
        };
        let old = || session("attempt_old");
        let (cus, ws, sub) = ("cus_fixture", "ws_fixture", "sub_fixture");
        assert_eq!(
            made_by(vec![old()], false, false, cus, ws, sub).as_deref(),
            Some("cs_test_fixture")
        );
        let mut unmarked = old();
        unmarked.metadata.kofra_attempt = None;
        for unproven in [
            made_by(vec![], false, false, cus, ws, sub),
            made_by(vec![old(), old()], false, false, cus, ws, sub),
            made_by(vec![old()], true, false, cus, ws, sub),
            made_by(vec![old()], false, true, cus, ws, sub),
            made_by(vec![old()], false, false, "cus_other", ws, sub),
            made_by(vec![old()], false, false, cus, "ws_other", sub),
            made_by(vec![old()], false, false, cus, ws, "sub_other"),
            made_by(vec![unmarked], false, false, cus, ws, sub),
        ] {
            assert_eq!(unproven, None);
        }
    }

    #[test]
    fn first_term_percent_off_matches_catalog_rounding_on_half_cents() {
        for full_cents in 1..=1000_u64 {
            for bps in [50_u16, 125, 1250, 2500, 3333] {
                let expected = super::super::catalog::discounted(full_cents, bps);
                let pct = Some(f64::from(bps) / 100.0);
                assert!(
                    first_term_matches(full_cents, expected, pct, None, None),
                    "full_cents={full_cents} bps={bps} expected={expected}"
                );
                assert!(
                    !first_term_matches(full_cents, expected + 1, pct, None, None),
                    "off by +1 accepted: full_cents={full_cents} bps={bps} expected={expected}"
                );
                if expected > 0 {
                    assert!(
                        !first_term_matches(full_cents, expected - 1, pct, None, None),
                        "off by -1 accepted: full_cents={full_cents} bps={bps} expected={expected}"
                    );
                }
            }
        }
    }

    #[test]
    fn first_term_amount_off_requires_exact_usd_difference() {
        assert!(first_term_matches(1000, 750, None, Some(250), Some("usd")));
        assert!(first_term_matches(1000, 0, None, Some(1000), Some("usd")));
        assert!(!first_term_matches(1000, 749, None, Some(250), Some("usd")));
        assert!(!first_term_matches(1000, 751, None, Some(250), Some("usd")));
        assert!(!first_term_matches(1000, 750, None, Some(250), Some("eur")));
        assert!(!first_term_matches(1000, 750, None, Some(250), Some("USD")));
        assert!(!first_term_matches(1000, 750, None, Some(250), None));
        assert!(!first_term_matches(1000, 0, None, Some(1001), Some("usd")));
        assert!(!first_term_matches(
            1000,
            750,
            Some(25.0),
            Some(250),
            Some("usd")
        ));
        assert!(!first_term_matches(1000, 1000, None, None, Some("usd")));
    }

    #[test]
    fn a_customer_key_changes_only_after_a_pause() {
        let key = |age| customer_key("ws_fixture", "attempt", true, age);
        let later = |age| customer_key("ws_fixture", "attempt", false, age);
        assert_eq!(later(0).as_deref(), Some("customer-attempt-0"));
        assert_eq!(later(480), None);
        assert_eq!(later(600), key(600));
        assert_eq!(key(0).as_deref(), Some("customer-ws_fixture"));
        assert_eq!(key(479), key(0));
        for age in (480..600).chain(1080..1200) {
            assert_eq!(key(age), None, "{age}");
        }
        assert_eq!(key(600).as_deref(), Some("customer-attempt-1"));
        assert_eq!(key(1079), key(600));
        assert_eq!(key(1200).as_deref(), Some("customer-attempt-2"));
        assert_eq!(
            key(23 * 3600 - 1),
            None,
            "nothing is in flight when recovery searches"
        );
    }

    #[test]
    fn customer_recovery_past_retry_window_is_not_blocked_by_old_consent_revision() {
        let started = 1_795_000_000;
        assert!(needs_consent_before_recovery(started, started + 25 * 60));
        assert!(needs_consent_before_recovery(
            started,
            started + 23 * 3600 - 1
        ));
        assert!(!needs_consent_before_recovery(started, started + 23 * 3600));
    }

    #[test]
    fn checkout_invoice_settings_price_and_coupon_readers_enforce_field_presence() {
        // Checkout: subscription, client_reference_id, url are nullable & required;
        // metadata.kofra_attempt is optional & never null.
        let valid_checkout = json!({
            "id": "cs_test_fixture",
            "livemode": false,
            "status": "open",
            "customer": "cus_fixture",
            "subscription": null,
            "client_reference_id": null,
            "metadata": {},
            "url": null
        });
        let parsed: Checkout = serde_json::from_value(valid_checkout.clone()).unwrap();
        assert_eq!(parsed.subscription, None);
        assert_eq!(parsed.client_reference_id, None);
        assert_eq!(parsed.metadata.kofra_attempt, None);
        assert_eq!(parsed.url, None);

        for field in ["subscription", "client_reference_id", "url"] {
            let mut omitted = valid_checkout.clone();
            omitted.as_object_mut().unwrap().remove(field);
            assert!(
                serde_json::from_value::<Checkout>(omitted).is_err(),
                "{field}"
            );
        }
        let mut null_attempt = valid_checkout.clone();
        null_attempt["metadata"] = json!({"kofra_attempt": null});
        assert!(serde_json::from_value::<Checkout>(null_attempt).is_err());
        let mut expanded_sub = valid_checkout.clone();
        expanded_sub["subscription"] = json!({"id": "sub_fixture"});
        assert!(serde_json::from_value::<Checkout>(expanded_sub).is_err());
        assert!(
            serde_json::from_str::<Checkout>(
                r#"{"id":"cs_test_1","livemode":false,"status":"open","customer":"cus_1","subscription":null,"client_reference_id":null,"metadata":{"kofra_attempt":"a","kofra_attempt":"b"},"url":null}"#
            )
            .is_err()
        );

        // CustomerInvoiceSettings: invoice_settings.footer is nullable & required.
        let valid_customer = json!({
            "id": "cus_fixture",
            "livemode": false,
            "invoice_settings": {"footer": null}
        });
        let parsed: CustomerInvoiceSettings =
            serde_json::from_value(valid_customer.clone()).unwrap();
        assert_eq!(parsed.invoice_settings.footer, None);
        let mut missing_footer = valid_customer;
        missing_footer["invoice_settings"] = json!({});
        assert!(serde_json::from_value::<CustomerInvoiceSettings>(missing_footer).is_err());
        assert!(
            serde_json::from_str::<CustomerInvoiceSettings>(
                r#"{"id":"cus_1","livemode":false,"invoice_settings":{"footer":null,"footer":"x"}}"#
            )
            .is_err()
        );

        // Price & Recurring: unit_amount, unit_amount_decimal, transform_quantity, recurring.meter
        // are nullable & required.
        let valid_price = json!({
            "id": "price_fixture",
            "active": true,
            "livemode": false,
            "currency": "usd",
            "product": "prod_fixture",
            "billing_scheme": "per_unit",
            "unit_amount": null,
            "unit_amount_decimal": null,
            "transform_quantity": null,
            "tax_behavior": "exclusive",
            "recurring": {
                "interval": "year",
                "interval_count": 1,
                "usage_type": "licensed",
                "meter": null
            }
        });
        assert!(serde_json::from_value::<Price>(valid_price.clone()).is_ok());
        for field in ["unit_amount", "unit_amount_decimal", "transform_quantity"] {
            let mut omitted = valid_price.clone();
            omitted.as_object_mut().unwrap().remove(field);
            assert!(serde_json::from_value::<Price>(omitted).is_err(), "{field}");
        }
        let mut missing_meter = valid_price;
        missing_meter["recurring"]
            .as_object_mut()
            .unwrap()
            .remove("meter");
        assert!(serde_json::from_value::<Price>(missing_meter).is_err());
        assert!(
            serde_json::from_str::<Price>(
                r#"{"id":"price_1","active":true,"livemode":false,"currency":"usd","product":"prod_1","billing_scheme":"per_unit","unit_amount":100,"unit_amount":200,"unit_amount_decimal":null,"transform_quantity":null,"tax_behavior":"exclusive","recurring":{"interval":"year","interval_count":1,"usage_type":"licensed","meter":null}}"#
            )
            .is_err()
        );

        // Coupon: currency, percent_off, amount_off are nullable & required;
        // applies_to is optional (omitted when unexpanded/unrestricted) & never null.
        let valid_coupon = json!({
            "id": "cpn_fixture",
            "valid": true,
            "duration": "once",
            "currency": null,
            "percent_off": 25.0,
            "amount_off": null
        });
        let parsed: Coupon = serde_json::from_value(valid_coupon.clone()).unwrap();
        assert!(parsed.applies_to.is_none());
        let mut expanded_coupon = valid_coupon.clone();
        expanded_coupon["applies_to"] = json!({"products": ["prod_fixture"]});
        let parsed: Coupon = serde_json::from_value(expanded_coupon).unwrap();
        assert_eq!(parsed.applies_to.unwrap().products, ["prod_fixture"]);

        for field in ["currency", "percent_off", "amount_off"] {
            let mut omitted = valid_coupon.clone();
            omitted.as_object_mut().unwrap().remove(field);
            assert!(
                serde_json::from_value::<Coupon>(omitted).is_err(),
                "{field}"
            );
        }
        let mut null_applies = valid_coupon.clone();
        null_applies["applies_to"] = serde_json::Value::Null;
        assert!(serde_json::from_value::<Coupon>(null_applies).is_err());
        let mut bad_applies = valid_coupon;
        bad_applies["applies_to"] = json!("prod_fixture");
        assert!(serde_json::from_value::<Coupon>(bad_applies).is_err());
        assert!(
            serde_json::from_str::<Coupon>(
                r#"{"id":"cpn_1","valid":true,"duration":"once","currency":null,"percent_off":25.0,"percent_off":50.0,"amount_off":null}"#
            )
            .is_err()
        );
    }
}
