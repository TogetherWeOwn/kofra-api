//! The billing interface is private to the console binding. Only webhooks use
//! Stripe's signature in place of the existing owner assertion.
mod actions;
mod db;
mod funding;
mod lifecycle;
mod notices;
mod policy;
mod sessions;
mod stripe;
mod usage;
mod webhook;

use std::rc::Rc;

use kofra_api_core::{
    auth,
    http::{Ingress, Request},
    ports::{Env as _, RateLimiter as _},
    scope::Role,
};
use kofra_store::{Db, DbError};
use serde_json::json;
use worker::{Env, Response, Result};

use crate::{
    Plain, Settings,
    config::{Deployment, StorageSetting},
    d1::D1Db,
    env::WorkerEnv,
    problem,
};

type BillingResult<T> = std::result::Result<T, Fault>;

#[derive(Debug)]
pub(super) enum Fault {
    Unavailable,
    Invalid,
    Conflict,
    NotFound,
    AccountUnavailable,
    BadConfig(&'static str),
}

impl From<worker::Error> for Fault {
    fn from(_: worker::Error) -> Self {
        Self::Unavailable
    }
}

impl From<DbError> for Fault {
    fn from(_: DbError) -> Self {
        Self::Unavailable
    }
}

const STATE: &str = "/billing/v1/state";
const CHECKOUT: &str = "/billing/v1/checkout";
const PORTAL: &str = "/billing/v1/portal";
const CANCEL: &str = "/billing/v1/cancel";
const WITHDRAW: &str = "/billing/v1/withdraw";
const WEBHOOK: &str = "/billing/v1/webhook";

pub(super) fn routed(path: &str) -> bool {
    matches!(
        path,
        STATE | CHECKOUT | PORTAL | CANCEL | WITHDRAW | WEBHOOK
    )
}

pub(super) fn enabled(env: &Env) -> bool {
    variable(env, "BILLING_ENABLED").as_deref() == Some("true")
}

fn variable(env: &Env, key: &str) -> Option<String> {
    crate::billing_variable(env, key)
}

fn secret(env: &Env, name: &str) -> BillingResult<String> {
    crate::billing_secret(env, name).ok_or(Fault::Unavailable)
}

fn now() -> i64 {
    i64::try_from(WorkerEnv.now_ms() / 1000).unwrap_or(i64::MAX)
}

fn nonce() -> String {
    let mut bytes = [0; 16];
    WorkerEnv.fill_random(&mut bytes);
    use std::fmt::Write;
    let mut value = String::with_capacity(32);
    for byte in bytes {
        let _ = write!(value, "{byte:02x}");
    }
    value
}

#[derive(Clone)]
struct Plan {
    id: String,
    label: String,
    setting: String,
    interval: &'static str,
    interval_count: u8,
    capacity_tb: Option<u64>,
}

impl Plan {
    fn lookup(id: &str) -> BillingResult<Self> {
        if let Some((label, setting)) = match id {
            "storage" => Some(("Storage", "STRIPE_PRICE_STORAGE_METERED")),
            "team" => Some(("Team", "STRIPE_PRICE_TEAM_METERED")),
            _ => None,
        } {
            return Ok(Self {
                id: id.into(),
                label: label.into(),
                setting: setting.into(),
                interval: "month",
                interval_count: 1,
                capacity_tb: None,
            });
        }
        let (capacity, term) = id
            .strip_prefix("block_")
            .and_then(|value| value.split_once('_'))
            .ok_or(Fault::Invalid)?;
        let tb = capacity
            .parse::<u64>()
            .ok()
            .filter(|tb| (1..=10_000).contains(tb) && tb.to_string() == capacity)
            .ok_or(Fault::Invalid)?;
        let years = match term {
            "1y" => 1,
            "2y" => 2,
            "3y" => 3,
            _ => return Err(Fault::Invalid),
        };
        Ok(Self {
            id: id.into(),
            label: format!("{tb} TB Founding Storage Block · {years}-year term"),
            setting: format!("STRIPE_PRICE_BLOCK_{tb}_{years}Y"),
            interval: "year",
            interval_count: years,
            capacity_tb: Some(tb),
        })
    }

    fn offer<'a>(&self, policy: &'a policy::Policy) -> Option<&'a policy::Offer> {
        let tb = self.capacity_tb?;
        policy
            .founding_offers
            .iter()
            .find(|offer| offer.capacity_tb == tb && offer.term_years == self.interval_count)
    }

    fn amount(&self, policy: &policy::Policy) -> BillingResult<f64> {
        match self.capacity_tb {
            None if self.id == "team" => Ok(policy.price_team_per_tb),
            None => Ok(policy.price_storage_per_tb),
            Some(_) => self
                .offer(policy)
                .map(|offer| offer.amount_usd)
                .ok_or(Fault::Invalid),
        }
    }
}

fn price(env: &Env, setting: &str) -> BillingResult<String> {
    variable(env, setting)
        .filter(|id| stripe::object_id(id, "price_") && !id.starts_with("price_placeholder"))
        .ok_or(Fault::Unavailable)
}

fn stripe_config(env: &Env) -> BillingResult<stripe::Stripe> {
    let key = secret(env, "STRIPE_SECRET_KEY")?;
    let webhook_secret = secret(env, "STRIPE_WEBHOOK_SECRET")?;
    if !(stripe::object_id(&key, "sk_test_") || stripe::object_id(&key, "rk_test_"))
        || !stripe::object_id(&webhook_secret, "whsec_")
    {
        return Err(Fault::Unavailable);
    }
    Ok(stripe::Stripe {
        key,
        webhook_secret,
        live: false,
    })
}

fn render(result: BillingResult<Option<serde_json::Value>>) -> Result<Response> {
    match result {
        Ok(Some(body)) => {
            let mut response = Response::from_json(&body)?;
            response.headers_mut().set("Cache-Control", "no-store")?;
            Ok(response)
        }
        Ok(None) => Ok(Response::empty()?.with_status(204)),
        Err(Fault::Unavailable) => problem("service_unavailable", Some(5)),
        Err(Fault::BadConfig(setting)) => {
            let mut response = Response::from_json(&json!({
                "code": "billing_configuration_missing",
                "message": format!("Billing requires a valid {setting}.")
            }))?
            .with_status(503);
            response.headers_mut().set("Cache-Control", "no-store")?;
            Ok(response)
        }
        Err(Fault::Invalid) => problem("validation_failed", None),
        Err(Fault::NotFound) => problem("not_found", None),
        Err(Fault::AccountUnavailable) => problem("account_unavailable", None),
        Err(Fault::Conflict) => {
            let mut response = Response::empty()?.with_status(409);
            response.headers_mut().set("Cache-Control", "no-store")?;
            Ok(response)
        }
    }
}

pub(super) async fn handle(
    env: &Env,
    db: &Rc<D1Db>,
    settings: &Settings,
    p: Plain,
) -> Result<Response> {
    let method = if p.path == STATE { "GET" } else { "POST" };
    if p.method != method {
        let mut response = problem("method_not_allowed", None)?;
        response.headers_mut().set("Allow", method)?;
        return Ok(response);
    }
    let terms = match policy::Terms::read(env) {
        Ok(terms) => terms,
        Err(err) => return render(Err(err)),
    };
    if settings.deployment == Deployment::Production {
        return render(Err(Fault::Unavailable));
    }
    let policy = match policy::Policy::read(env) {
        Ok(policy) => policy,
        Err(err) => return render(Err(err)),
    };
    if p.path == WEBHOOK {
        return render(webhook::handle(env, &**db, &p, &policy).await);
    }
    let Some(storage) = crate::storage_plane(settings, env) else {
        return problem("service_unavailable", Some(5));
    };
    let ports = crate::ApiPorts {
        directory: kofra_store::api::SqlDirectory::new(Rc::clone(db)),
        idempotency: kofra_store::api::SqlIdempotency::new(Rc::clone(db)),
        audit: kofra_store::api::SqlAudit::new(Rc::clone(db)),
        rate: kofra_store::api::SqlRate::new(Rc::clone(db)),
        storage,
        env: WorkerEnv,
    };
    let req = Request {
        method: p.method,
        path: p.path,
        query: p.query,
        headers: p.headers,
        body: p.body,
        client_ip: None,
        ingress: Ingress::Console,
    };
    let principal = match auth::authenticate(
        &ports,
        Some(&settings.console_key),
        &req,
        WorkerEnv.now_ms(),
    )
    .await
    {
        Ok(principal) if principal.role == Role::Owner => principal,
        Ok(_) => return problem("role_forbidden", None),
        Err(err) => return problem(err.code, None),
    };
    let owner = principal.user_id;
    let workspace = principal.workspace.id;
    let Some(tenant) = principal.workspace.tenant_id else {
        return problem("account_unavailable", None);
    };
    if matches!(req.path.as_str(), CHECKOUT | PORTAL | CANCEL | WITHDRAW) {
        let limit = kofra_api_core::ratelimit::Policy {
            name: "billing",
            quota: 10,
            window_secs: 60,
        };
        match ports
            .rate
            .take(&format!("ws:{workspace}"), &limit, WorkerEnv.now_ms())
            .await
        {
            Ok(decision) if decision.allowed => {}
            Ok(decision) => return problem("rate_limited", Some(decision.retry_after_secs)),
            Err(_) => return problem("service_unavailable", Some(5)),
        }
    }
    let db = &**db;
    let result = match req.path.as_str() {
        STATE => {
            state(
                db,
                env,
                &ports.storage,
                &workspace,
                &tenant,
                &policy,
                &terms,
            )
            .await
        }
        CHECKOUT => {
            sessions::checkout(
                db,
                env,
                settings,
                &ports.storage,
                &req.body,
                sessions::Disclosures {
                    policy: &policy,
                    terms: &terms,
                    owner: &owner,
                    workspace: &workspace,
                    tenant: &tenant,
                },
            )
            .await
        }
        PORTAL => sessions::portal(db, env, settings, &workspace).await,
        CANCEL => actions::request(db, env, &workspace, &owner, "cancel", &policy).await,
        WITHDRAW => actions::request(db, env, &workspace, &owner, "withdraw", &policy).await,
        _ => Err(Fault::NotFound),
    };
    render(result.map(Some))
}

async fn state(
    db: &impl Db,
    env: &Env,
    storage: &crate::StoragePlane,
    workspace: &str,
    tenant: &str,
    policy: &policy::Policy,
    terms: &policy::Terms,
) -> BillingResult<serde_json::Value> {
    let account = db::account(db, workspace).await?;
    let status = account
        .as_ref()
        .map(|row| row.text("status"))
        .transpose()?
        .unwrap_or_else(|| "none".into());
    let plan = account
        .as_ref()
        .map(|row| row.opt_text("plan"))
        .transpose()?
        .flatten();
    let customer = account
        .as_ref()
        .map(|row| row.opt_text("customer_id"))
        .transpose()?
        .flatten();
    let current = usage::current(storage, tenant).await;
    let ready = usage::checkout_ready(storage, tenant, current.as_ref()).await;
    let configured =
        stripe_config(env).is_ok() && price(env, "STRIPE_PRICE_DOWNLOAD_OVERAGE").is_ok();
    let mut founding = policy.founding_offers.iter().collect::<Vec<_>>();
    founding.sort_by_key(|offer| {
        (
            offer.term_years != policy.founding_default_years,
            offer.term_years,
            offer.capacity_tb,
        )
    });
    let options: Vec<_> =
        founding
            .into_iter()
            .map(|offer| format!("block_{}_{}y", offer.capacity_tb, offer.term_years))
            .chain(["storage".to_owned(), "team".to_owned()])
            .filter_map(|id| Plan::lookup(&id).ok())
            .filter(|plan| price(env, &plan.setting).is_ok())
            .filter_map(|plan| {
                plan.amount(policy).ok().map(|amount| json!({
            "id": plan.id, "label": plan.label, "amount": amount, "interval": plan.interval,
            "interval_count": plan.interval_count, "capacity_tb": plan.capacity_tb,
            "first_term_amount": plan.offer(policy).and_then(|offer| offer.first_term.as_ref()).map(|first| first.amount_usd),
            "downloads_tb": plan.capacity_tb.map(|tb| tb * policy.download_multiple),
        }))
            })
            .collect();
    let active_plan = plan.as_deref().and_then(|id| Plan::lookup(id).ok());
    let capacity_status =
        funding::capacity_status(account.as_ref(), active_plan.as_ref(), policy, now())?;
    let measured = usage::display(db, storage, workspace, tenant).await?;
    let actions = actions::status(db, workspace, account.as_ref(), policy).await?;
    Ok(json!({
        "status": status,
        "plan": active_plan.map(|plan| plan.label),
        "capacity_status": capacity_status,
        "checkout": ready && configured && (status == "none" || status == "checkout_pending"),
        "checkout_unavailable": !ready,
        "portal": configured && customer.is_some(),
        "preferred_plan": options.first().and_then(|option| option["id"].as_str()),
        "options": options,
        "terms": terms,
        "actions": actions,
        "pricing": {
            "minimum_monthly": policy.minimum_monthly, "download_multiple": policy.download_multiple,
            "extra_per_gb": policy.price_extra_per_gb, "annual_auto_renew": policy.annual_auto_renew,
            "refund_window_days": policy.refund_window_days, "tax_inclusive_regions": policy.tax_inclusive_display_regions,
        },
        "usage": {
            "stored_bytes": current.map(|snapshot| snapshot.stored_bytes),
            "stored_gb_month": measured.storage_mb.map(|mb| mb / 1000),
            "requests": measured.requests,
        },
    }))
}

pub(super) async fn scheduled(env: &Env, db: &D1Db, settings: &Settings) -> BillingResult<()> {
    if settings.deployment == Deployment::Production {
        return Ok(());
    }
    policy::Terms::read(env)?;
    let policy = policy::Policy::read(env)?;
    let Some(storage) = crate::storage_plane(settings, env) else {
        return Err(Fault::Unavailable);
    };
    lifecycle::schedule_due(db, &policy).await?;
    notices::deliver(db, env, settings).await?;
    if matches!(settings.storage, StorageSetting::Stub) {
        return Ok(());
    }
    usage::sample(db, &storage).await?;
    if variable(env, "BILLING_METER_EVENTS_ENABLED").as_deref() == Some("true") {
        usage::report(db, env, &storage, &policy).await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    pub(super) fn test_policy() -> super::policy::Policy {
        serde_json::from_value(serde_json::json!({
            "PRICE_STORAGE_PER_TB": 6, "PRICE_TEAM_PER_TB": 9, "PRICE_EXTRA_PER_GB": 0.01,
            "DOWNLOAD_MULTIPLE": 3, "MINIMUM_MONTHLY": 1, "FOUNDING_DEFAULT_YEARS": 1, "FOUNDING_BLOCK_LIMIT": 50,
            "FOUNDING_OFFERS": [{"capacity_tb":25,"term_years":1,"amount_usd":1200}],
            "REFUND_WINDOW_DAYS": 14, "RENEWAL_REMINDER_DAYS": 30, "ANNUAL_AUTO_RENEW": true, "DUNNING_RETRY_DAYS": 14,
            "READ_ONLY_BEFORE_END_DAYS": 30, "DATA_RETENTION_AFTER_END_DAYS": 30,
            "PRICE_CHANGE_NOTICE_DAYS": 30, "DELETION_WARNING_DAYS": [7, 1],
            "TAX_INCLUSIVE_DISPLAY_REGIONS": ["EU", "UK"], "BILLING_DATA_DELETE_ENABLED": true
        })).unwrap()
    }
}
