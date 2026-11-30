//! The billing interface is private to the console binding. Only webhooks use
//! Stripe's signature in place of the existing owner assertion.
mod db;
mod sessions;
mod stripe;
mod usage;
mod webhook;

use std::rc::Rc;

use kofra_api_core::{
    auth,
    http::{Ingress, Request},
    ports::Env as _,
    scope::Role,
};
use kofra_store::{Db, DbError};
use serde_json::json;
use worker::{Env, Response, Result};

use crate::{Plain, Settings, config::Deployment, d1::D1Db, env::WorkerEnv, problem};

type BillingResult<T> = std::result::Result<T, Fault>;

#[derive(Debug)]
pub(super) enum Fault {
    Unavailable,
    Invalid,
    Conflict,
    NotFound,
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
const WEBHOOK: &str = "/billing/v1/webhook";

pub(super) fn routed(path: &str) -> bool {
    matches!(path, STATE | CHECKOUT | PORTAL | WEBHOOK)
}

pub(super) fn enabled(env: &Env) -> bool {
    variable(env, "BILLING_ENABLED").as_deref() == Some("true")
        && matches!(
            variable(env, "KOFRA_ENV").as_deref(),
            Some("local" | "staging")
        )
}

fn variable(env: &Env, key: &str) -> Option<String> {
    env.var(key).ok().map(|value| value.to_string())
}

fn secret(env: &Env, name: &str) -> BillingResult<String> {
    env.secret(name)
        .map(|value| value.to_string())
        .map_err(|_| Fault::Unavailable)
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

#[derive(Clone, Copy)]
struct Plan {
    id: &'static str,
    label: &'static str,
    setting: &'static str,
    interval: &'static str,
    capacity_tb: Option<u64>,
    minimum_mb: u64,
}

const PLANS: [Plan; 8] = [
    Plan::block(
        "block_10_monthly",
        "10 TB Founding Storage Block · Monthly",
        "STRIPE_PRICE_BLOCK_10_MONTHLY",
        "month",
        10,
    ),
    Plan::block(
        "block_10_annual",
        "10 TB Founding Storage Block · Annual",
        "STRIPE_PRICE_BLOCK_10_ANNUAL",
        "year",
        10,
    ),
    Plan::block(
        "block_25_monthly",
        "25 TB Founding Storage Block · Monthly",
        "STRIPE_PRICE_BLOCK_25_MONTHLY",
        "month",
        25,
    ),
    Plan::block(
        "block_25_annual",
        "25 TB Founding Storage Block · Annual",
        "STRIPE_PRICE_BLOCK_25_ANNUAL",
        "year",
        25,
    ),
    Plan::block(
        "block_50_monthly",
        "50 TB Founding Storage Block · Monthly",
        "STRIPE_PRICE_BLOCK_50_MONTHLY",
        "month",
        50,
    ),
    Plan::block(
        "block_50_annual",
        "50 TB Founding Storage Block · Annual",
        "STRIPE_PRICE_BLOCK_50_ANNUAL",
        "year",
        50,
    ),
    Plan {
        id: "storage",
        label: "Storage",
        setting: "STRIPE_PRICE_STORAGE_METERED",
        interval: "month",
        capacity_tb: None,
        minimum_mb: 166_667,
    },
    Plan {
        id: "team",
        label: "Team",
        setting: "STRIPE_PRICE_TEAM_METERED",
        interval: "month",
        capacity_tb: None,
        minimum_mb: 1_000_000,
    },
];

impl Plan {
    const fn block(
        id: &'static str,
        label: &'static str,
        setting: &'static str,
        interval: &'static str,
        tb: u64,
    ) -> Self {
        Self {
            id,
            label,
            setting,
            interval,
            capacity_tb: Some(tb),
            minimum_mb: 0,
        }
    }

    fn lookup(id: &str) -> BillingResult<Self> {
        PLANS
            .iter()
            .copied()
            .find(|p| p.id == id)
            .ok_or(Fault::Invalid)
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
        Err(Fault::Invalid) => problem("validation_failed", None),
        Err(Fault::NotFound) => problem("not_found", None),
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
    if p.path == WEBHOOK {
        return render(webhook::handle(env, &**db, &p).await);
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
    let workspace = principal.workspace.id;
    let Some(tenant) = principal.workspace.tenant_id else {
        return problem("account_unavailable", None);
    };
    let db = &**db;
    let result = match req.path.as_str() {
        STATE => state(db, env, &ports.storage, &workspace, &tenant).await,
        CHECKOUT => {
            sessions::checkout(
                db,
                env,
                settings,
                &ports.storage,
                &workspace,
                &tenant,
                &req.body,
            )
            .await
        }
        PORTAL => sessions::portal(db, env, settings, &workspace).await,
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
    let options: Vec<_> = PLANS
        .iter()
        .filter(|plan| price(env, plan.setting).is_ok())
        .map(|plan| json!({ "id": plan.id, "label": plan.label }))
        .collect();
    let measured = usage::display(db, storage, workspace, tenant).await?;
    Ok(json!({
        "status": status,
        "plan": plan.and_then(|id| Plan::lookup(&id).ok()).map(|plan| plan.label),
        "checkout": ready && configured && (status == "none" || status == "checkout_pending"),
        "checkout_unavailable": !ready,
        "portal": configured && customer.is_some(),
        "options": options,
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
    let Some(storage) = crate::storage_plane(settings, env) else {
        return Err(Fault::Unavailable);
    };
    usage::sample(db, &storage).await?;
    if variable(env, "BILLING_METER_EVENTS_ENABLED").as_deref() == Some("true") {
        usage::report(db, env, &storage).await?;
    }
    Ok(())
}
