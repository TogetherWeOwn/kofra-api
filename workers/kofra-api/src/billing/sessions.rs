use kofra_store::{Db, Row, Value};
use serde::Deserialize;
use serde_json::json;
use worker::Env;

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
    pub subscription: Option<String>,
    pub client_reference_id: String,
    pub metadata: CheckoutMetadata,
    pub url: Option<String>,
}

#[derive(Deserialize)]
pub(super) struct CheckoutMetadata {
    pub kofra_attempt: String,
}

impl Checkout {
    pub(super) fn check(
        &self,
        stripe: &stripe::Stripe,
        customer: &str,
        workspace: &str,
        attempt: &str,
    ) -> BillingResult<()> {
        if self.livemode != stripe.live
            || self.customer != customer
            || self.client_reference_id != workspace
            || self.metadata.kofra_attempt != attempt
            || !stripe::object_id(&self.id, "cs_test_")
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
    recurring: Recurring,
}

#[derive(Deserialize)]
struct Recurring {
    interval: String,
    interval_count: u64,
    usage_type: String,
    meter: Option<String>,
}

async fn verify_price(
    stripe: &stripe::Stripe,
    id: &str,
    interval: &str,
    meter: Option<&str>,
) -> BillingResult<()> {
    let p: Price = stripe.get(&format!("/prices/{id}")).await?;
    if p.id != id
        || !p.active
        || p.livemode != stripe.live
        || p.currency != "usd"
        || p.recurring.interval != interval
        || p.recurring.interval_count != 1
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
    Ok(())
}

pub(super) fn meter_id(env: &Env, setting: &str) -> BillingResult<String> {
    variable(env, setting)
        .filter(|id| stripe::object_id(id, "mtr_"))
        .ok_or(Fault::Unavailable)
}

pub(super) fn storage_meter_setting(plan: Plan) -> &'static str {
    if plan.id == "team" {
        "STRIPE_METER_TEAM"
    } else {
        "STRIPE_METER_STORAGE"
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Selection {
    plan: String,
}

pub(super) async fn checkout(
    db: &impl Db,
    env: &Env,
    settings: &Settings,
    storage: &StoragePlane,
    workspace: &str,
    tenant: &str,
    body: &[u8],
) -> BillingResult<serde_json::Value> {
    if body.len() > 256 {
        return Err(Fault::Invalid);
    }
    let selection: Selection = serde_json::from_slice(body).map_err(|_| Fault::Invalid)?;
    let plan = Plan::lookup(&selection.plan)?;
    if !usage::checkout_ready(
        storage,
        tenant,
        usage::current(storage, tenant).await.as_ref(),
    )
    .await
    {
        return Err(Fault::Unavailable);
    }
    let stripe = stripe_config(env)?;
    db::run(
        db,
        "INSERT OR IGNORE INTO billing_accounts (workspace_id) VALUES (?1)",
        vec![workspace.into()],
    )
    .await?;
    let lease = db::Lease::acquire(db, workspace).await?;
    let outcome = checkout_locked(&lease, env, settings, &stripe, plan).await;
    lease.finish(outcome).await
}

async fn checkout_locked(
    lease: &db::Lease<'_, impl Db>,
    env: &Env,
    settings: &Settings,
    stripe: &stripe::Stripe,
    plan: Plan,
) -> BillingResult<serde_json::Value> {
    let mut row = db::account(lease.db, lease.workspace)
        .await?
        .ok_or(Fault::Unavailable)?;
    if row.opt_text("subscription_id")?.is_some() {
        return Err(Fault::Conflict);
    }
    if let Some(id) = row.opt_text("checkout_id")? {
        let session = get_checkout(stripe, &id).await?;
        session.check(
            stripe,
            &row.text("customer_id")?,
            lease.workspace,
            &row.text("attempt_id")?,
        )?;
        match session.status.as_str() {
            "open" if row.text("plan")? == plan.id => return checkout_link(session),
            "expired" => {}
            _ => return Err(Fault::Conflict),
        }
    } else if row.opt_text("attempt_id")?.is_some() && row.text("plan")? != plan.id {
        return Err(Fault::Conflict);
    }
    if row.opt_text("attempt_id")?.is_none() || row.opt_text("checkout_id")?.is_some() {
        let base = price(env, plan.setting)?;
        let overage = price(env, "STRIPE_PRICE_DOWNLOAD_OVERAGE")?;
        if base == overage {
            return Err(Fault::Unavailable);
        }
        let base_meter = if plan.capacity_tb.is_some() {
            None
        } else {
            Some(meter_id(env, storage_meter_setting(plan))?)
        };
        let download_meter = meter_id(env, "STRIPE_METER_DOWNLOAD")?;
        verify_price(stripe, &base, plan.interval, base_meter.as_deref()).await?;
        verify_price(stripe, &overage, "month", Some(&download_meter)).await?;
        lease
            .update(
                "plan = ?4, base_price_id = ?5, overage_price_id = ?6, attempt_id = ?7,
             attempt_started_at = ?8, checkout_id = NULL, status = 'checkout_pending'",
                vec![
                    plan.id.into(),
                    base.into(),
                    overage.into(),
                    nonce().into(),
                    now().into(),
                ],
            )
            .await?;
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
    let customer = customer(lease, stripe, &row, &attempt).await?;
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
    session.check(stripe, &customer, lease.workspace, &attempt)?;
    lease
        .update("checkout_id = ?4", vec![(&session.id).into()])
        .await?;
    checkout_link(session)
}

async fn customer(
    lease: &db::Lease<'_, impl Db>,
    stripe: &stripe::Stripe,
    row: &Row,
    attempt: &str,
) -> BillingResult<String> {
    if let Some(id) = row.opt_text("customer_id")? {
        return if stripe::object_id(&id, "cus_") {
            Ok(id)
        } else {
            Err(Fault::Unavailable)
        };
    }
    let customer: Customer = stripe
        .post(
            "/customers",
            &[("metadata[kofra_workspace]", lease.workspace)],
            Some(&format!("customer-{attempt}")),
        )
        .await?;
    if customer.livemode != stripe.live || !stripe::object_id(&customer.id, "cus_") {
        return Err(Fault::Unavailable);
    }
    lease
        .update("customer_id = ?4", vec![(&customer.id).into()])
        .await?;
    Ok(customer.id)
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
    let mut fields = vec![
        ("mode", "subscription"),
        ("customer", customer),
        ("client_reference_id", workspace),
        ("success_url", &success),
        ("cancel_url", &cancel),
        ("expires_at", &expires),
        ("metadata[kofra_attempt]", &attempt),
        ("payment_method_types[0]", "card"),
        ("payment_method_collection", "always"),
        ("subscription_data[billing_mode][type]", "flexible"),
        ("line_items[0][price]", &base),
    ];
    if plan.capacity_tb.is_some() {
        fields.push(("line_items[0][quantity]", "1"));
    }
    if plan.interval == "month" {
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

pub(super) async fn get_checkout(stripe: &stripe::Stripe, id: &str) -> BillingResult<Checkout> {
    if !stripe::object_id(id, "cs_test_") {
        return Err(Fault::Unavailable);
    }
    let session: Checkout = stripe.get(&format!("/checkout/sessions/{id}")).await?;
    if session.id != id {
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

pub(super) fn reset_checkout() -> (&'static str, Vec<Value>) {
    (
        "plan = NULL, base_price_id = NULL, overage_price_id = NULL,
      attempt_id = NULL, attempt_started_at = NULL, checkout_id = NULL, status = 'none'",
        vec![],
    )
}
