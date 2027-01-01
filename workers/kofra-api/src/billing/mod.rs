use catalog::Plan;

mod actions;
mod catalog;
mod db;
mod funding;
mod lifecycle;
mod margin;
mod notices;
mod policy;
pub(crate) mod reconcile;
mod sessions;
mod stripe;
pub(crate) mod teardown;
mod usage;
mod webhook;

use std::{collections::BTreeMap, rc::Rc};

use kofra_api_core::{
    auth,
    http::{Ingress, Request},
    ports::{Env as _, RateLimiter as _, Storage as _},
    scope::Role,
};
use kofra_api_types::AccountAccess;
use kofra_store::{Db, DbError, Row};
use serde_json::json;
use worker::{Env, Response, Result};

use crate::{Plain, Settings, config::StorageSetting, d1::D1Db, env::WorkerEnv, problem};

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

pub(super) const MAX_PERIOD_DAYS: i64 = 32;

const STATE: &str = "/billing/v1/state";
const CHECKOUT: &str = "/billing/v1/checkout";
const PORTAL: &str = "/billing/v1/portal";
const CANCEL: &str = "/billing/v1/cancel";
const WITHDRAW: &str = "/billing/v1/withdraw";
const WEBHOOK: &str = "/billing/v1/webhook";
pub(super) const FIRST_PUT: &str = "/billing/v1/first-put";
pub(super) const PUBLIC_WEBHOOK: &str = "/webhooks/stripe";

pub(super) fn routed(path: &str) -> bool {
    matches!(
        path,
        STATE | CHECKOUT | PORTAL | CANCEL | WITHDRAW | WEBHOOK | FIRST_PUT
    )
}

pub(super) async fn check_storage_write(
    env: &Env,
    db: &impl Db,
    workspace: &str,
) -> std::result::Result<(), kofra_api_core::problem::Problem> {
    use kofra_api_core::problem::Problem;
    let refused = async {
        let account = db::account(db, workspace).await?;
        if unenrolled_write_allowed(account.as_ref(), checkout_allowed(env, workspace))? {
            return Ok(None);
        }
        let policy = policy::Policy::read(env)?;
        if funding::write_allowed(account.as_ref(), &policy, now())? {
            return Ok(None);
        }
        write_refusal(account.as_ref()).map(Some)
    }
    .await;
    match refused {
        Ok(None) => Ok(()),
        Ok(Some(detail)) => Err(Problem::new("account_read_only").detail(detail)),
        Err(_) => Err(Problem::new("service_unavailable").retry_after(5)),
    }
}

fn write_refusal(account: Option<&Row>) -> BillingResult<&'static str> {
    Ok(if ever_paid(account)? {
        "This workspace has no verified payment for a current plan, so it cannot issue a key that can write; \
         check the plan and payment under Billing in the console."
    } else {
        "This workspace has no verified payment yet, so it cannot issue a key that can write; \
         complete checkout under Billing in the console."
    })
}

fn ever_paid(account: Option<&Row>) -> BillingResult<bool> {
    match account {
        None => Ok(false),
        Some(row) => Ok(row.i64("ever_billed")? != 0 || row.i64("payment_verified")? != 0),
    }
}

fn unenrolled_write_allowed(account: Option<&Row>, enrolled: bool) -> BillingResult<bool> {
    if enrolled {
        return Ok(false);
    }
    Ok(!ever_paid(account)?)
}

pub(super) fn enabled(env: &Env) -> bool {
    variable(env, "BILLING_ENABLED").as_deref() == Some("true")
}

pub(super) fn self_serve(env: &Env) -> bool {
    !production(env) && variable(env, "SELF_SERVE_ENABLED").as_deref() == Some("true")
}

fn production(env: &Env) -> bool {
    variable(env, "KOFRA_ENV").as_deref() == Some("production")
}

pub(super) fn public_webhook_enabled(env: &Env) -> bool {
    matches!(
        variable(env, "KOFRA_ENV").as_deref(),
        Some("staging" | "production")
    )
}

fn checkout_allowed(env: &Env, workspace: &str) -> bool {
    if !production(env) {
        return true;
    }
    let allowed = crate::billing_secret(env, "BILLING_ALLOWED_ACCOUNTS");
    production_checkout_allowed(allowed.as_deref(), workspace)
}

fn production_checkout_allowed(allowed: Option<&str>, workspace: &str) -> bool {
    allowed.is_some_and(|ids| ids.split(',').any(|id| id.trim() == workspace))
}

fn plan_available(plan: &Plan, live: bool, storage_limit_bytes: Option<i64>) -> bool {
    !live
        || plan
            .capacity_tb
            .and_then(|tb| i64::try_from(tb).ok()?.checked_mul(1_000_000_000_000))
            .is_some_and(|bytes| storage_limit_bytes == Some(bytes))
}

fn variable(env: &Env, key: &str) -> Option<String> {
    crate::billing_variable(env, key)
}

fn secret(env: &Env, name: &str) -> BillingResult<String> {
    crate::billing_secret(env, name).ok_or(Fault::Unavailable)
}

fn now() -> i64 {
    if cfg!(test) {
        return 1_795_082_400;
    }
    i64::try_from(WorkerEnv.now_ms() / 1000).unwrap_or(i64::MAX)
}

fn ended(status: &str) -> bool {
    matches!(status, "canceled" | "incomplete_expired")
}

// A paid cancellation can retain a future end date. Expired checkouts have no paid term.
fn visible_end(status: &str, at: i64, clock: i64) -> bool {
    match status {
        "incomplete_expired" => false,
        "canceled" => at > clock,
        _ => true,
    }
}

/// The console knows one ended status, and reads a missing card from its own field.
fn public_status(status: &str, started: bool) -> &str {
    match status {
        "card_missing" if started => "suspended",
        "card_missing" => "checkout_pending",
        status if ended(status) => "canceled",
        status => status,
    }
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

fn price(env: &Env, setting: &str) -> BillingResult<String> {
    variable(env, setting)
        .filter(|id| stripe::object_id(id, "price_") && !id.starts_with("price_placeholder"))
        .ok_or(Fault::Unavailable)
}

fn stripe_config(env: &Env) -> BillingResult<stripe::Stripe> {
    let key = secret(env, "STRIPE_SECRET_KEY")?;
    let webhook_secret = secret(env, "STRIPE_WEBHOOK_SECRET")?;
    let live = match variable(env, "KOFRA_ENV").as_deref() {
        Some("production") => true,
        Some("staging" | "local") => false,
        _ => return Err(Fault::Unavailable),
    };
    if !stripe::secret_key(&key, live) || !stripe::object_id(&webhook_secret, "whsec_") {
        return Err(Fault::Unavailable);
    }
    Ok(stripe::Stripe {
        key,
        webhook_secret,
        live,
        env: env.clone(),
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
    if p.path == FIRST_PUT && !self_serve(env) {
        return problem("not_found", None);
    }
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
    let policy = match policy::Policy::read(env) {
        Ok(policy) => policy,
        Err(err) => return render(Err(err)),
    };
    if matches!(p.path.as_str(), WEBHOOK | PUBLIC_WEBHOOK) {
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
        billing: None,
        smoke_workspace: settings.smoke_workspace.clone(),
        db: Rc::clone(db),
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
    if req.path == CHECKOUT && !checkout_allowed(env, &workspace) {
        return problem("not_found", None);
    }
    let Some(tenant) = principal.workspace.tenant_id else {
        return problem("account_unavailable", None);
    };
    if matches!(
        req.path.as_str(),
        CHECKOUT | PORTAL | CANCEL | WITHDRAW | FIRST_PUT
    ) {
        match ports
            .rate
            .take(
                &format!("ws:{workspace}"),
                &rate_limit(&req.path),
                WorkerEnv.now_ms(),
            )
            .await
        {
            Ok(decision) if decision.allowed => {}
            Ok(decision) => return problem("rate_limited", Some(decision.retry_after_secs)),
            Err(_) => return problem("service_unavailable", Some(5)),
        }
    }
    if req.path == CHECKOUT {
        match kofra_store::operator::fixture_kind(&**db, &workspace).await {
            Ok(fixture)
                if fixture_may_check_out(fixture, self_serve(env), || {
                    stripe_config(env).is_ok_and(|stripe| !stripe.live)
                }) => {}
            Ok(_) => return problem("account_read_only", None),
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
        FIRST_PUT => first_put(db, env, &ports.storage, &workspace, &tenant).await,
        _ => Err(Fault::NotFound),
    };
    render(result.map(Some))
}

fn rate_limit(path: &str) -> kofra_api_core::ratelimit::Policy {
    let (name, quota) = if path == FIRST_PUT {
        ("first_put", 30)
    } else {
        ("billing", 10)
    };
    kofra_api_core::ratelimit::Policy {
        name,
        quota,
        window_secs: 60,
    }
}

fn fixture_may_check_out(
    fixture: kofra_store::operator::Fixture,
    self_serve: bool,
    test_mode: impl FnOnce() -> bool,
) -> bool {
    use kofra_store::operator::Fixture;
    match fixture {
        Fixture::None => true,
        Fixture::Journey => self_serve && test_mode(),
        Fixture::Smoke => false,
    }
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
    let storage_limit = current.as_ref().and_then(|usage| usage.storage_limit_bytes);
    let configured =
        stripe_config(env).is_ok() && price(env, "STRIPE_PRICE_DOWNLOAD_OVERAGE").is_ok();
    let options = if checkout_allowed(env, workspace) {
        plan_options(db, env, policy, storage_limit).await?
    } else {
        Vec::new()
    };
    let can_start_checkout = configured
        && !options.is_empty()
        && (matches!(status.as_str(), "none" | "checkout_pending")
            || account
                .as_ref()
                .map(sessions::first_payment_expired)
                .transpose()?
                .unwrap_or(false));
    let (usage_ready, measured) =
        usage::overview(db, storage, workspace, tenant, current.as_ref()).await?;
    let ready = usage_ready
        && (!can_start_checkout
            || storage.tenant(tenant).await.is_ok_and(|tenant| {
                tenant.access == AccountAccess::Full
                    && (!production(env) || tenant.limits.storage_bytes == storage_limit)
            }));
    let preferred_plan = options
        .iter()
        .find(|option| option["founders_spots_left"].as_u64() != Some(0))
        .and_then(|option| option["id"].as_str());
    let active_plan = account
        .as_ref()
        .filter(|_| plan.is_some())
        .map(Plan::from_row)
        .transpose()?;
    let capacity_status =
        funding::capacity_status(account.as_ref(), active_plan.as_ref(), policy, now())?;
    let actions = actions::status(db, workspace, account.as_ref(), policy).await?;
    let started = account
        .as_ref()
        .map(|row| row.opt_u64("contract_started_at"))
        .transpose()?
        .flatten()
        .is_some();
    Ok(json!({
        "status": public_status(&status, started),
        "plan": active_plan.map(|plan| plan.label),
        "capacity_status": capacity_status,
        "card_missing": status == "card_missing",
        "checkout": ready && can_start_checkout,
        "checkout_unavailable": !ready,
        "portal": configured && customer.is_some(),
        "preferred_plan": preferred_plan,
        "options": options,
        "terms": terms,
        "actions": actions,
        "pricing": {
            "download_multiple": policy.download_multiple,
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

async fn plan_options(
    db: &impl Db,
    env: &Env,
    policy: &policy::Policy,
    storage_limit_bytes: Option<i64>,
) -> BillingResult<Vec<serde_json::Value>> {
    let mut options = Vec::new();
    let mut active_founders = BTreeMap::new();
    let live = production(env);
    for plan in Plan::choices(policy)
        .into_iter()
        .filter(|plan| plan_available(plan, live, storage_limit_bytes))
    {
        if price(env, &plan.setting).is_err() {
            continue;
        }
        let spots = if let Some((founders_id, limit)) = plan.founder_group().zip(plan.founders_cap)
        {
            let active = match active_founders.entry(founders_id.to_owned()) {
                std::collections::btree_map::Entry::Occupied(entry) => *entry.get(),
                std::collections::btree_map::Entry::Vacant(entry) => {
                    *entry.insert(db::founders_active(db, founders_id).await?)
                }
            };
            Some(u64::from(limit).saturating_sub(active))
        } else {
            None
        };
        let interval = plan.interval();
        let count = plan.interval_count();
        options.push(json!({
            "id": plan.id, "label": plan.label, "amount": plan.cents as f64 / 100.0,
            "interval": interval, "interval_count": count, "capacity_tb": plan.capacity_tb,
            "minimum_monthly": plan.minimum_monthly_cents.map(|cents| cents as f64 / 100.0),
            "first_term_amount": plan.first_term.map(|first| first.cents as f64 / 100.0),
            "downloads_tb": plan.capacity_tb.map(|tb| tb * policy.download_multiple),
            "founders_spots_left": spots,
        }));
    }
    Ok(options)
}

async fn first_put(
    db: &impl Db,
    env: &Env,
    storage: &crate::StoragePlane,
    workspace: &str,
    tenant: &str,
) -> BillingResult<serde_json::Value> {
    let account = db::account(db, workspace).await?;
    if let Some(row) = &account
        && row.opt_u64("first_put_at")?.is_some()
    {
        return Ok(json!({ "stored": true }));
    }
    let usage = usage::current(storage, tenant)
        .await
        .ok_or(Fault::Unavailable)?;
    if usage.object_count == 0 {
        return Ok(json!({ "stored": false }));
    }
    if account.is_some() {
        let marked = db::run(
            db,
            include_str!("mark-first-put.sql"),
            vec![workspace.into(), now().into()],
        )
        .await?;
        if let Some(row) = marked.rows.first() {
            crate::funnel::count(
                env,
                crate::funnel::Step::FirstPut,
                row.opt_text("plan")?.as_deref(),
            );
        }
    }
    Ok(json!({ "stored": true }))
}

pub(super) fn prepaid_plans(method: &str, catalog: &str) -> Result<Response> {
    if !method.eq_ignore_ascii_case("GET") {
        let mut response = problem("method_not_allowed", None)?;
        response.headers_mut().set("Allow", "GET")?;
        return Ok(response);
    }
    let Ok(body) = serde_json::from_str::<serde_json::Map<String, serde_json::Value>>(catalog)
    else {
        return problem("service_unavailable", Some(60));
    };
    let mut response = Response::from_json(&body)?;
    response.headers_mut().set("Cache-Control", "no-store")?;
    Ok(response)
}

pub(super) async fn plans(env: &Env, db: &D1Db) -> Result<Response> {
    let listed = async {
        policy::Terms::read(env)?;
        let policy = policy::Policy::read(env)?;
        let options = plan_options(db, env, &policy, None).await?;
        if options.is_empty() {
            return Err(Fault::Unavailable);
        }
        Ok(json!({
            "currency": "usd",
            "download_multiple": policy.download_multiple,
            "extra_per_gb": policy.price_extra_per_gb,
            "plans": options,
        }))
    }
    .await;
    match listed {
        Ok(body) => {
            let mut response = Response::from_json(&body)?;
            response
                .headers_mut()
                .set("Cache-Control", "public, max-age=300")?;
            Ok(response)
        }
        Err(Fault::BadConfig(_)) => problem("service_unavailable", Some(60)),
        Err(err) => render(Err(err)),
    }
}

pub(super) async fn scheduled(env: &Env, db: &D1Db, settings: &Settings) -> BillingResult<()> {
    policy::Terms::read(env)?;
    let policy = policy::Policy::read(env)?;
    let Some(storage) = crate::storage_plane(settings, env) else {
        return Err(Fault::Unavailable);
    };
    let mut first_err = None;
    let mut record = |result: BillingResult<()>| {
        if let Err(err) = result
            && first_err.is_none()
        {
            first_err = Some(err);
        }
    };
    record(lifecycle::schedule_due(db, &policy).await);
    record(notices::deliver(db, env, settings).await);
    if !matches!(settings.storage, StorageSetting::Stub) {
        record(usage::sample(db, &storage).await);
        if variable(env, "BILLING_METER_EVENTS_ENABLED").as_deref() == Some("true") {
            record(usage::report(db, env, &storage, &policy).await);
        }
    }
    first_err.map_or(Ok(()), Err)
}

#[cfg(test)]
mod tests {
    #[test]
    fn production_checkout_matches_only_enrolled_workspaces_during_the_owner_rollout() {
        use super::production_checkout_allowed;

        assert!(!production_checkout_allowed(None, "ws_first"));
        assert!(production_checkout_allowed(
            Some("ws_first,ws_second"),
            "ws_first"
        ));
        assert!(production_checkout_allowed(
            Some("ws_first, ws_second"),
            "ws_second"
        ));
        assert!(!production_checkout_allowed(
            Some("ws_first,ws_second"),
            "ws_fir"
        ));
        assert!(!production_checkout_allowed(Some("ws_first"), "ws_second"));
        assert!(!production_checkout_allowed(Some("off"), "ws_second"));
    }

    #[test]
    fn the_first_upload_poll_has_its_own_allowance() {
        let poll = super::rate_limit(super::FIRST_PUT);
        assert_ne!(poll.name, super::rate_limit(super::CHECKOUT).name);
        assert_eq!(poll.name, "first_put");
        assert!(u64::from(poll.quota) * 5 >= u64::from(poll.window_secs));
    }

    #[test]
    fn only_a_journey_fixture_in_test_mode_may_check_out() {
        use kofra_store::operator::Fixture;
        let may = |fixture, self_serve, test_mode| {
            super::fixture_may_check_out(fixture, self_serve, || test_mode)
        };
        assert!(may(Fixture::None, false, false));
        assert!(may(Fixture::Journey, true, true));
        assert!(!may(Fixture::Journey, true, false));
        assert!(!may(Fixture::Journey, false, true));
        assert!(!may(Fixture::Smoke, true, true));
    }

    #[test]
    fn live_checkout_offers_only_prepaid_plans_matching_the_storage_limit() {
        let plans = super::Plan::choices(&test_policy());
        assert!(plans.iter().any(|plan| plan.capacity_tb.is_none()));
        assert!(plans.iter().any(|plan| plan.capacity_tb.is_some()));
        for plan in plans {
            assert!(super::plan_available(&plan, false, None));
            assert!(!super::plan_available(&plan, true, None));
            assert!(!super::plan_available(&plan, true, Some(1_000_000_000_000)));
            assert_eq!(
                super::plan_available(&plan, true, Some(25_000_000_000_000)),
                plan.capacity_tb.is_some()
            );
        }
    }

    #[test]
    fn removing_an_unpaid_workspace_from_enrollment_restores_ordinary_writes() {
        let account = |billed: i64, verified: i64| {
            super::Row(vec![
                ("ever_billed".into(), billed.into()),
                ("payment_verified".into(), verified.into()),
            ])
        };
        assert!(super::unenrolled_write_allowed(None, false).unwrap());
        assert!(!super::unenrolled_write_allowed(None, true).unwrap());
        assert!(super::unenrolled_write_allowed(Some(&account(0, 0)), false).unwrap());
        assert!(!super::unenrolled_write_allowed(Some(&account(0, 0)), true).unwrap());
        assert!(!super::unenrolled_write_allowed(Some(&account(1, 0)), false).unwrap());
        assert!(!super::unenrolled_write_allowed(Some(&account(0, 1)), false).unwrap());
    }

    #[test]
    fn a_refused_write_key_names_first_checkout_or_payment_recovery() {
        let account = |billed: i64, verified: i64| {
            super::Row(vec![
                ("ever_billed".into(), billed.into()),
                ("payment_verified".into(), verified.into()),
            ])
        };
        let first = super::write_refusal(None).unwrap();
        assert!(first.contains("no verified payment yet"), "{first}");
        assert!(first.contains("complete checkout under Billing"), "{first}");
        assert_eq!(super::write_refusal(Some(&account(0, 0))).unwrap(), first);
        for (billed, verified) in [(1, 0), (0, 1), (1, 1)] {
            let lapsed = super::write_refusal(Some(&account(billed, verified))).unwrap();
            assert!(
                lapsed.contains("no verified payment for a current plan"),
                "{lapsed}"
            );
            assert!(lapsed.contains("under Billing in the console"), "{lapsed}");
        }
    }

    pub(super) fn test_policy() -> super::policy::Policy {
        serde_json::from_value(serde_json::json!({
            "MARGIN_FLOOR_PCT":50, "COST_STRIPE_FEE_PCT":0, "COST_STRIPE_FEE_PER_PAYMENT_USD":0,
            "COST_VAR_PER_TB_MONTH_USD":0.001, "COST_INGEST_PER_TB_USD":0.002,
            "COST_DOWNLOAD_PER_GB_USD":0.000001, "COST_WORKER_GET_PER_GB_USD":0.000001,
            "PRICE_EXTRA_PER_GB": 0.01, "DOWNLOAD_MULTIPLE": 3, "FOUNDING_DEFAULT_YEARS": 1,
            "PLANS": [
                {"id":"storage","label":"Metered test plan","monthly_cents":600,"minimum_monthly_cents":100,"terms":[{"months":1}]},
                {"id":"vault","label":"Test vault","monthly_cents":1000,"capacity_tb":25,"FOUNDERS_LIMIT":50,"FOUNDERS_DISCOUNT_PCT":10,
                 "terms":[{"months":12},{"months":36,"TERM_DISCOUNT_PCT":20,"first_term":{"FIRST_TERM_DISCOUNT_PCT":25,"coupon_id":"test_coupon"}}]}
            ],
            "REFUND_WINDOW_DAYS": 14, "RENEWAL_REMINDER_DAYS": 30, "ANNUAL_AUTO_RENEW": true, "DUNNING_RETRY_DAYS": 14,
            "READ_ONLY_BEFORE_END_DAYS": 30, "DATA_RETENTION_AFTER_END_DAYS": 30,
            "PRICE_CHANGE_NOTICE_DAYS": 30, "DELETION_WARNING_DAYS": [7, 1],
            "TAX_INCLUSIVE_DISPLAY_REGIONS": ["EU", "UK"], "BILLING_DATA_DELETE_ENABLED": true
        })).unwrap()
    }
}
