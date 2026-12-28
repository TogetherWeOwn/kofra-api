#[cfg(target_arch = "wasm32")]
const _: () = assert!(
    !kofra_api_core::confirm::TEST_SUPPORT,
    "the test-support feature of kofra-api-core is on in a Worker build"
);

const _: () = assert!(kofra_api_core::idempotency::LEASE_MS > HANDLER_DEADLINE_MS);

mod billing;
pub mod breach;
pub mod config;
mod cost_samples;
pub mod d1;
pub mod env;
mod fixture_erase;
mod funnel;
mod journey_teardown;
pub mod mail;
mod operator;
mod outbound;
mod private_fetch;
pub mod route;
pub mod storage;
mod token_canary;
pub mod turnstile;

use std::rc::Rc;
use std::time::Duration;

use futures_util::future::{Either, select};
use kofra_account::Accounts;
use kofra_api_core::{Api, http::Ingress, idempotency::HANDLER_DEADLINE_MS, problem::Problem};
use kofra_store::{
    account::{SqlStore, SqlThrottle},
    api::{SqlAudit, SqlDirectory, SqlIdempotency, SqlRate},
};
use worker::js_sys::{Function, Reflect};
use worker::wasm_bindgen::{JsCast, JsValue};
use worker::{Context, Env, Request, Response, Result, ScheduleContext, ScheduledEvent, event};

use crate::{
    breach::Breach,
    config::{BadSetting, Settings, StorageSetting},
    d1::D1Db,
    env::WorkerEnv,
    mail::{WaitUntil, WorkerMailer},
    route::Target,
    storage::{StoragePlane, TenancyPlane},
};

pub const CONSOLE_MARK: &str = "KOFRA_CONSOLE_INGRESS";

pub const THROTTLE_KEY: &[u8] = b"throttle keys";
pub const MAIL_TAG_KEY: &[u8] = b"mail log tags";

fn is_console_smoke(smoke_workspace: Option<&str>, workspace: &str) -> bool {
    smoke_workspace == Some(workspace)
}

fn fixture_may_write(
    kind: kofra_store::operator::Fixture,
    journey_paid: impl FnOnce() -> bool,
) -> bool {
    use kofra_store::operator::Fixture;
    match kind {
        Fixture::None => true,
        Fixture::Journey => journey_paid(),
        Fixture::Smoke => false,
    }
}

pub struct ApiPorts {
    directory: SqlDirectory<Rc<D1Db>>,
    idempotency: SqlIdempotency<Rc<D1Db>>,
    audit: SqlAudit<Rc<D1Db>>,
    rate: SqlRate<Rc<D1Db>>,
    billing: Option<(Rc<D1Db>, Env)>,
    smoke_workspace: Option<String>,
    db: Rc<D1Db>,
    storage: StoragePlane,
    env: WorkerEnv,
}

impl kofra_api_core::ports::Ports for ApiPorts {
    type Directory = SqlDirectory<Rc<D1Db>>;
    type Idempotency = SqlIdempotency<Rc<D1Db>>;
    type Audit = SqlAudit<Rc<D1Db>>;
    type Rate = SqlRate<Rc<D1Db>>;
    type Storage = StoragePlane;
    type Env = WorkerEnv;
    fn directory(&self) -> &Self::Directory {
        &self.directory
    }
    fn idempotency(&self) -> &Self::Idempotency {
        &self.idempotency
    }
    fn audit(&self) -> &Self::Audit {
        &self.audit
    }
    fn rate(&self) -> &Self::Rate {
        &self.rate
    }
    fn storage(&self) -> &Self::Storage {
        &self.storage
    }
    async fn check_storage_write(&self, workspace: &str) -> std::result::Result<(), Problem> {
        if is_console_smoke(self.smoke_workspace.as_deref(), workspace) {
            return Err(Problem::new("account_read_only")
                .detail("The release smoke workspace cannot issue upload keys."));
        }
        match kofra_store::operator::fixture_kind(&*self.db, workspace).await {
            Ok(kind)
                if fixture_may_write(kind, || {
                    self.billing
                        .as_ref()
                        .is_some_and(|(_, env)| billing::self_serve(env))
                }) => {}
            Ok(_) => {
                return Err(Problem::new("account_read_only")
                    .detail("A release smoke fixture cannot issue upload keys."));
            }
            Err(_) => return Err(Problem::new("service_unavailable").retry_after(5)),
        }
        match &self.billing {
            Some((db, env)) => billing::check_storage_write(env, &**db, workspace).await,
            None => Ok(()),
        }
    }
    fn env(&self) -> &Self::Env {
        &self.env
    }
}

pub struct AccountPorts {
    store: SqlStore<Rc<D1Db>>,
    mailer: WorkerMailer,
    tenancy: TenancyPlane,
    throttle: SqlThrottle<Rc<D1Db>>,
    breach: Breach,
    captcha: turnstile::Turnstile,
    env: WorkerEnv,
}

impl kofra_account::ports::Ports for AccountPorts {
    type Store = SqlStore<Rc<D1Db>>;
    type Mailer = WorkerMailer;
    type Tenancy = TenancyPlane;
    type Throttle = SqlThrottle<Rc<D1Db>>;
    type Breach = Breach;
    type Captcha = turnstile::Turnstile;
    type Env = WorkerEnv;
    fn store(&self) -> &Self::Store {
        &self.store
    }
    fn mailer(&self) -> &Self::Mailer {
        &self.mailer
    }
    fn tenancy(&self) -> &Self::Tenancy {
        &self.tenancy
    }
    fn throttle(&self) -> &Self::Throttle {
        &self.throttle
    }
    fn breach(&self) -> &Self::Breach {
        &self.breach
    }
    fn captcha(&self) -> &Self::Captcha {
        &self.captcha
    }
    fn env(&self) -> &Self::Env {
        &self.env
    }
}

thread_local! {
    /// The settings this isolate accepted. An isolate runs one Worker
    /// version, whose variables and secrets cannot change, so they are read
    /// and checked once instead of on every request.
    static SETTINGS: std::cell::OnceCell<Rc<Settings>> = const { std::cell::OnceCell::new() };
}

fn settings(env: &Env) -> std::result::Result<Rc<Settings>, BadSetting> {
    if let Some(s) = SETTINGS.with(|cell| cell.get().cloned()) {
        return Ok(s);
    }
    let s = Rc::new(Settings::parse(|name| {
        let v = Reflect::get(env, &JsValue::from_str(name)).ok()?;
        v.as_string()
    })?);
    Ok(SETTINGS.with(|cell| Rc::clone(cell.get_or_init(|| s))))
}

fn private_fetch_binding(env: &Env) -> Result<Function> {
    Ok(Reflect::get(env, &JsValue::from_str("KOFRA_PRIVATE_FETCH"))?.dyn_into()?)
}

fn operator_setting(env: &Env) -> Option<String> {
    Reflect::get(env, &JsValue::from_str(operator::TOKEN_SETTING))
        .ok()?
        .as_string()
}

fn token_canary_settings(env: &Env) -> Option<(&'static str, String)> {
    if !env
        .var("TOKEN_CANARY_ENABLED")
        .is_ok_and(|v| v.to_string() == "true")
    {
        return None;
    }
    let host = match env.var("KOFRA_ENV").ok()?.to_string().as_str() {
        "production" => "api.kofra.app",
        "staging" => "api-staging.kofra.app",
        _ => return None,
    };
    if env.var("PUBLIC_API_HOST").ok()?.to_string() != host {
        return None;
    }
    Some((host, env.secret("TOKEN_CANARY_CONFIG").ok()?.to_string()))
}

fn billing_variable_name(name: &str) -> bool {
    matches!(
        name,
        "BILLING_ENABLED"
            | "BILLING_METER_EVENTS_ENABLED"
            | "BILLING_DATA_DELETE_ENABLED"
            | "SELF_SERVE_ENABLED"
            | "KOFRA_ENV"
            | "KOFRA_BILLING_POLICY"
            | "KOFRA_BILLING_TERMS"
            | "STRIPE_PORTAL_CONFIGURATION"
    ) || name.starts_with("STRIPE_PRICE_")
        || name.starts_with("STRIPE_METER_")
}

fn billing_secret_name(name: &str) -> bool {
    matches!(
        name,
        "STRIPE_SECRET_KEY"
            | "STRIPE_WEBHOOK_SECRET"
            | "BILLING_ALLOWED_ACCOUNTS"
            | "SELLER_LEGAL_NAME"
            | "SELLER_ADDRESS"
            | "SELLER_JURISDICTION"
            | "SUPPORT_EMAIL"
            | "BACKUP_PURGE_DAYS"
    )
}

fn billing_variable(env: &Env, name: &str) -> Option<String> {
    if billing_variable_name(name) {
        env.var(name).ok().map(|value| value.to_string())
    } else {
        None
    }
}

fn billing_secret(env: &Env, name: &str) -> Option<String> {
    if billing_secret_name(name) {
        env.secret(name).ok().map(|value| value.to_string())
    } else {
        None
    }
}

fn database(env: &Env) -> Option<Rc<D1Db>> {
    env.d1("DB").ok().map(|db| Rc::new(D1Db::new(db)))
}

fn storage_plane(s: &Settings, env: &Env) -> Option<StoragePlane> {
    use kofra_api_core::ports::Env as _;
    match &s.storage {
        StorageSetting::Stub => Some(StoragePlane::stub(WorkerEnv.now_ms())),
        StorageSetting::Mgmt { tokens } => env
            .service("STORAGE_MGMT")
            .ok()
            .map(|_| StoragePlane::mgmt(env.clone(), tokens.clone(), &s.s3_endpoint)),
    }
}

fn api(db: &Rc<D1Db>, s: &Settings, storage: StoragePlane, env: &Env) -> Api<ApiPorts> {
    Api::new(
        ApiPorts {
            directory: SqlDirectory::new(Rc::clone(db)),
            idempotency: SqlIdempotency::new(Rc::clone(db)),
            audit: SqlAudit::new(Rc::clone(db)),
            rate: SqlRate::new(Rc::clone(db)),
            billing: billing::enabled(env).then(|| (Rc::clone(db), env.clone())),
            smoke_workspace: s.smoke_workspace.clone(),
            db: Rc::clone(db),
            storage,
            env: WorkerEnv,
        },
        s.api(),
    )
}

fn tenancy_plane(s: &Settings, env: &Env) -> TenancyPlane {
    match &s.storage {
        StorageSetting::Stub => TenancyPlane::Off,
        StorageSetting::Mgmt { tokens } => match env.service("STORAGE_MGMT") {
            Ok(_) => TenancyPlane::mgmt(env.clone(), tokens.clone()),
            Err(_) => {
                worker::console_error!("page: tenancy no STORAGE_MGMT binding");
                TenancyPlane::Off
            }
        },
    }
}

fn accounts(db: &Rc<D1Db>, s: &Settings, env: &Env, ctx: WaitUntil) -> Accounts<AccountPorts> {
    Accounts::new(
        AccountPorts {
            store: SqlStore::new(Rc::clone(db)),
            mailer: WorkerMailer::new(
                s.mail.clone(),
                s.subkey(MAIL_TAG_KEY),
                env.clone(),
                ctx,
                Rc::clone(db),
            ),
            tenancy: tenancy_plane(s, env),
            throttle: SqlThrottle::new(Rc::clone(db), s.subkey(THROTTLE_KEY)),
            breach: Breach {
                enabled: s.breach_check,
                env: env.clone(),
            },
            captcha: turnstile::Turnstile {
                secret: s
                    .open_signup
                    .as_ref()
                    .map(|open| open.turnstile_secret.clone()),
                hostname: s.accounts().rp_id,
                env: env.clone(),
            },
            env: WorkerEnv,
        },
        &s.account_secret,
        s.accounts(),
    )
}

/// Whether `EMAIL` is a binding that can send (an object with a `send`
/// method): workers-rs does not check the binding's type.
fn has_email_binding(env: &Env) -> bool {
    Reflect::get(env, &JsValue::from_str("EMAIL"))
        .ok()
        .filter(JsValue::is_object)
        .and_then(|b| Reflect::get(&b, &JsValue::from_str("send")).ok())
        .is_some_and(|f| f.is_function())
}

/// Whether `entry.mjs` marked this request as coming through the console's
/// binding: the mark is a function, which no configuration can produce.
fn is_console(env: &Env) -> bool {
    Reflect::get(env, &JsValue::from_str(CONSOLE_MARK)).is_ok_and(|v| v.is_function())
}

struct Plain {
    method: String,
    path: String,
    query: String,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

async fn read_body(req: &mut Request) -> Result<Option<Vec<u8>>> {
    use futures_util::StreamExt;
    if !route::body_allowed(req.headers().get("Content-Length")?.as_deref()) {
        return Ok(None);
    }
    let Ok(mut stream) = req.stream() else {
        return Ok(Some(Vec::new()));
    };
    let mut body = Vec::new();
    while let Some(chunk) = stream.next().await {
        if !route::extend_within_limit(&mut body, &chunk?) {
            return Ok(None);
        }
    }
    Ok(Some(body))
}

/// The request's headers for a service. With `wanted`, only those names (one
/// lookup each): reading every header across the JS boundary costs time per
/// header, and the edge adds many that no service reads.
fn plain_headers(
    headers: &worker::Headers,
    wanted: Option<&[&str]>,
) -> Result<Vec<(String, String)>> {
    let Some(names) = wanted else {
        return Ok(headers.entries().collect());
    };
    let mut out = Vec::with_capacity(names.len());
    for name in names {
        if let Some(value) = headers.get(name)? {
            out.push(((*name).to_owned(), value));
        }
    }
    Ok(out)
}

async fn plain(
    mut req: Request,
    method: String,
    url: &worker::Url,
    wanted: Option<&[&str]>,
) -> Result<Option<Plain>> {
    let headers = plain_headers(req.headers(), wanted)?;
    let Some(body) = read_body(&mut req).await? else {
        return Ok(None);
    };
    Ok(Some(Plain {
        method,
        path: url.path().to_owned(),
        query: url.query().unwrap_or_default().to_owned(),
        headers,
        body,
    }))
}

fn respond(status: u16, headers: &[(String, String)], body: Vec<u8>) -> Result<Response> {
    let response = Response::builder().with_status(status).fixed(body);
    for (n, v) in headers {
        response.headers().append(n, v)?;
    }
    Ok(response)
}

fn set_body_bytes(response: &mut Response) {
    if let worker::ResponseBody::Body(bytes) = response.body() {
        let length = bytes.len().to_string();
        let _ = response
            .headers_mut()
            .set(route::BODY_BYTES_HEADER, &length);
    }
}

fn problem(code: &'static str, retry_after: Option<u32>) -> Result<Response> {
    let mut p = Problem::new(code);
    if let Some(s) = retry_after {
        p = p.retry_after(s);
    }
    refuse(p)
}

fn refusal(p: &Problem, request_id: &str) -> kofra_api_core::http::Response {
    let mut r = p.render(request_id);
    r.set_header("Kofra-Request-Id", request_id);
    r.set_header("Cache-Control", "no-store");
    r
}

fn refuse(p: Problem) -> Result<Response> {
    use kofra_api_core::ports::Env as _;
    let mut random = [0_u8; 10];
    WorkerEnv.fill_random(&mut random);
    let id = kofra_api_core::ids::make("req", WorkerEnv.now_ms(), random);
    let r = refusal(&p, &id);
    respond(r.status, &r.headers, r.body)
}

async fn with_deadline<F, T>(work: F) -> Option<T>
where
    F: std::future::Future<Output = T>,
{
    let timer = worker::Delay::from(Duration::from_millis(HANDLER_DEADLINE_MS));
    match select(Box::pin(work), Box::pin(timer)).await {
        Either::Left((out, _)) => Some(out),
        Either::Right(_) => None,
    }
}

/// An error is answered here as
/// `internal_error`: returned to the runtime, its text (which can hold the
/// request URL) would be logged and the client would get no request ID.
#[event(fetch)]
async fn fetch(req: Request, env: Env, ctx: Context) -> Result<Response> {
    let mut operation = "unrouted";
    let answered = answer(req, env, ctx, &mut operation).await;
    let mut resp = match answered {
        Ok(resp) => resp,
        // A fixed text if even that fails: the macro logs what it gets.
        Err(_) => problem("internal_error", None)
            .map_err(|_| worker::Error::RustError("internal_error answer failed".into()))?,
    };
    // Transfer log metadata before the runtime turns a fixed body into a stream.
    // A header error only affects the log line.
    let _ = resp.headers_mut().set(route::OPERATION_HEADER, operation);
    set_body_bytes(&mut resp);
    Ok(resp)
}

async fn answer(
    req: Request,
    env: Env,
    ctx: Context,
    operation: &mut &'static str,
) -> Result<Response> {
    let ingress = if is_console(&env) {
        Ingress::Console
    } else {
        Ingress::Public
    };
    let url = req.url()?;
    let path = url.path();
    // workers-rs maps unknown methods to GET. Keep the actual method so
    // an unsupported method cannot be handled as a read.
    let mut method = req.inner().method();
    method.make_ascii_uppercase();
    let target = route::target(ingress, path);
    *operation = route::operation(target, &method, path);
    let self_serve = billing::self_serve(&env) && billing::enabled(&env);
    if target == Target::Plans
        && !self_serve
        && let Ok(catalog) = env.var("KOFRA_PREPAID_PLANS")
    {
        return billing::prepaid_plans(&method, &catalog.to_string());
    }
    let billing_closed = target == Target::Billing
        && (!billing::enabled(&env)
            || (ingress == Ingress::Public && !billing::public_webhook_enabled(&env)));
    let plans_closed = (target == Target::Plans
        || (target == Target::Billing && path == billing::FIRST_PUT))
        && !self_serve;
    if target == Target::NotFound {
        return refuse(kofra_api_core::router::not_found(&method, path));
    }
    if billing_closed || plans_closed {
        return problem("not_found", None);
    }
    if target == Target::Operator
        && let Some(refused) = operator::gate(&req, operator_setting(&env).as_deref())
    {
        return refused;
    }
    if target == Target::Operator && path == journey_teardown::PATH && !billing::enabled(&env) {
        return problem("not_found", None);
    }
    let s = match settings(&env) {
        Ok(s) => s,
        Err(BadSetting(name)) => {
            worker::console_error!("config: refused setting {name}");
            return problem("internal_error", None);
        }
    };
    let Some(db) = database(&env) else {
        worker::console_error!("config: no DB binding");
        return problem("internal_error", None);
    };
    let client_ip = route::client_ip(ingress, || req.headers().get("CF-Connecting-IP"))?;
    let wanted = (target == Target::Api).then_some(&kofra_api_core::http::READ_HEADERS[..]);
    let Some(p) = plain(req, method, &url, wanted).await? else {
        return problem("payload_too_large", None);
    };
    match target {
        Target::Api => {
            let Some(storage) = storage_plane(&s, &env) else {
                worker::console_error!("config: no STORAGE_MGMT binding");
                return problem("internal_error", None);
            };
            let api = api(&db, &s, storage, &env);
            let request = kofra_api_core::http::Request {
                method: p.method,
                path: p.path,
                query: p.query,
                headers: p.headers,
                body: p.body,
                client_ip,
                ingress,
            };
            match with_deadline(api.handle(request)).await {
                Some(r) => respond(r.status, &r.headers, r.body),
                None => {
                    worker::console_error!("api: handler deadline passed");
                    problem("service_unavailable", Some(5))
                }
            }
        }
        Target::Account => {
            if s.mail.sends() && !has_email_binding(&env) {
                worker::console_error!("config: MAIL_MODE sends but there is no EMAIL binding");
                return problem("internal_error", None);
            }
            let acc = accounts(&db, &s, &env, WaitUntil::Fetch(Rc::new(ctx)));
            let request = kofra_account::handler::Request {
                method: p.method,
                path: p.path,
                headers: p.headers,
                body: p.body,
                from_console: ingress == Ingress::Console,
            };
            match with_deadline(kofra_account::handler::handle(&acc, &request)).await {
                Some(r) => respond(r.status, &r.headers, r.body),
                None => {
                    worker::console_error!("account: handler deadline passed");
                    problem("service_unavailable", Some(5))
                }
            }
        }
        Target::Billing => match with_deadline(billing::handle(&env, &db, &s, p)).await {
            Some(result) => result,
            None => problem("service_unavailable", Some(5)),
        },
        Target::Operator if p.path == journey_teardown::PATH => {
            match with_deadline(journey_teardown::handle(&env, &db, &p.method, &p.body)).await {
                Some(result) => result,
                None => problem("service_unavailable", Some(5)),
            }
        }
        Target::Operator if p.path == fixture_erase::PATH => {
            let Some(plane) = storage_plane(&s, &env) else {
                worker::console_error!("config: no STORAGE_MGMT binding");
                return problem("internal_error", None);
            };
            match with_deadline(fixture_erase::handle(
                &db,
                plane.as_mgmt(),
                &p.method,
                &p.body,
            ))
            .await
            {
                Some(result) => result,
                None => problem("service_unavailable", Some(5)),
            }
        }
        Target::Plans => {
            if p.method != "GET" {
                let mut response = problem("method_not_allowed", None)?;
                response.headers_mut().set("Allow", "GET")?;
                return Ok(response);
            }
            let cache = worker::Cache::default();
            let key = format!(
                "https://{}{}",
                url.host_str().unwrap_or_default(),
                route::PLANS
            );
            if let Ok(Some(hit)) = cache.get(key.as_str(), false).await {
                return Ok(hit);
            }
            let mut response = match with_deadline(billing::plans(&env, &db)).await {
                Some(result) => result?,
                None => return problem("service_unavailable", Some(5)),
            };
            if response.status_code() == 200 {
                // Cloning converts both responses to streams, so capture the
                // size on the original before sending a copy to the cache.
                set_body_bytes(&mut response);
                if let Ok(copy) = response.cloned() {
                    let _ = cache.put(key.as_str(), copy).await;
                }
            }
            Ok(response)
        }
        Target::Operator => match with_deadline(operator::handle(&db, &s, &env, p)).await {
            Some(result) => result,
            None => problem("service_unavailable", Some(5)),
        },
        Target::NotFound => problem("not_found", None),
    }
}

async fn with_outbox_purged<T>(db: &impl kofra_store::Db, now: u64, next: impl FnOnce() -> T) -> T {
    if kofra_store::purge::outbox(db, now).await.is_err() {
        worker::console_error!("cron: outbox purge failed");
    }
    next()
}

#[event(scheduled)]
async fn scheduled(event: ScheduledEvent, env: Env, ctx: ScheduleContext) {
    let Some(db) = database(&env) else {
        worker::console_error!("cron: no DB binding");
        return;
    };
    let now = {
        use kofra_api_core::ports::Env as _;
        WorkerEnv.now_ms()
    };
    let s = match with_outbox_purged(&*db, now, || settings(&env)).await {
        Ok(s) => s,
        Err(BadSetting(name)) => {
            worker::console_error!("cron: refused setting {name}");
            return;
        }
    };
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let scheduled_at = event.schedule().max(0.0) as u64;
    let hourly = scheduled_at % 3_600_000 < 60_000;
    let acc = accounts(&db, &s, &env, WaitUntil::Scheduled(Rc::new(ctx)));
    match acc.send_removal_notices(None).await {
        Ok(0) => {}
        Ok(sent) => worker::console_log!("cron: retried {sent} removal notices"),
        Err(_) => worker::console_error!("cron: removal notices failed"),
    }
    match acc.send_event_notices(None).await {
        Ok(0) => {}
        Ok(sent) => worker::console_log!("cron: retried {sent} security notices"),
        Err(_) => worker::console_error!("cron: security notices failed"),
    }
    match acc.retry_provisioning(10).await {
        Ok(outcomes) if hourly || outcomes.active + outcomes.pending + outcomes.closed > 0 => {
            worker::console_log!(
                "{}",
                serde_json::json!({
                    "event": "provisioning_retries",
                    "active": outcomes.active,
                    "pending": outcomes.pending,
                    "closed": outcomes.closed,
                })
            );
        }
        Ok(_) => {}
        Err(_) => worker::console_error!("cron: provisioning retry failed"),
    }
    if billing::enabled(&env) && hourly && billing::scheduled(&env, &db, &s).await.is_err() {
        worker::console_error!("cron: billing work failed");
    }
    if hourly {
        let clear_client_data = env
            .var("AUDIT_CLIENT_DATA_RETENTION_ENABLED")
            .is_ok_and(|value| value.to_string() == "true");
        match kofra_store::purge::run(&*db, now, clear_client_data).await {
            Ok(counts) if clear_client_data => worker::console_log!(
                "cron: purge deleted {:?}, redacted api_audit={} account_security_events={}",
                counts.deleted,
                counts.api_audit_redacted,
                counts.account_security_events_redacted
            ),
            Ok(counts) => worker::console_log!("cron: purge deleted {:?}", counts.deleted),
            Err(_) => worker::console_error!("cron: purge failed"),
        }
    }
    if env
        .var("COST_TELEMETRY_ENABLED")
        .is_ok_and(|value| value.to_string() == "true")
        && let Some(midnight) = cost_samples::sample_cutoff(scheduled_at, now)
        && matches!(s.storage, StorageSetting::Mgmt { .. })
        && let Some(storage) = storage_plane(&s, &env)
        && cost_samples::sample(&*db, &storage, midnight, now)
            .await
            .is_err()
    {
        worker::console_error!("cost telemetry: workspace samples unavailable");
    }
    if let Some((host, config)) = token_canary_settings(&env)
        && let Some(storage) = storage_plane(&s, &env)
    {
        token_canary::scheduled(
            &api(&db, &s, storage, &env),
            &env,
            host,
            &config,
            s.smoke_workspace.as_deref(),
        )
        .await;
    }
}

#[cfg(test)]
mod tests {
    use kofra_store::operator::Fixture;

    use super::*;

    struct Trace(std::cell::RefCell<Vec<&'static str>>);

    impl kofra_store::Db for Trace {
        async fn run(
            &self,
            _stmt: &kofra_store::Stmt,
        ) -> Result<kofra_store::Done, kofra_store::DbError> {
            self.0.borrow_mut().push("purge");
            Ok(kofra_store::Done {
                rows: Vec::new(),
                changes: 0,
            })
        }

        async fn batch(
            &self,
            _stmts: &[kofra_store::Stmt],
        ) -> Result<Vec<kofra_store::Done>, kofra_store::DbError> {
            Err(kofra_store::DbError::Other)
        }
    }

    #[test]
    fn expired_mail_is_deleted_before_the_settings_are_read() {
        let db = Trace(Default::default());
        pollster::block_on(with_outbox_purged(&db, 1, || {
            db.0.borrow_mut().push("settings");
        }));
        assert_eq!(*db.0.borrow(), ["purge", "settings"]);
    }

    #[test]
    fn a_smoke_fixture_never_writes_and_a_journey_fixture_only_while_billed() {
        assert!(fixture_may_write(Fixture::None, || panic!("not asked")));
        assert!(!fixture_may_write(Fixture::Smoke, || panic!("not asked")));
        assert!(fixture_may_write(Fixture::Journey, || true));
        assert!(!fixture_may_write(Fixture::Journey, || false));
        assert!(is_console_smoke(Some("ws_a"), "ws_a"));
        assert!(!is_console_smoke(Some("ws_a"), "ws_b"));
        assert!(!is_console_smoke(None, "ws_a"));
    }

    #[test]
    fn billing_reads_only_its_own_settings() {
        for name in ["STRIPE_SECRET_KEY", "SELLER_LEGAL_NAME", "SUPPORT_EMAIL"] {
            assert!(billing_secret_name(name), "{name}");
        }
        for name in [
            "ACCOUNT_SECRET_KEY",
            "ASSERTION_KEY",
            "CURSOR_KEY",
            "OPERATOR_TOKEN_SHA256",
            "TURNSTILE_SECRET",
            "STORAGE_MGMT_TOKEN",
            "TOKEN_CANARY_CONFIG",
        ] {
            assert!(!billing_secret_name(name), "{name}");
            assert!(!billing_variable_name(name), "{name}");
        }
        assert!(billing_variable_name("KOFRA_ENV"));
        assert!(billing_variable_name("STRIPE_PRICE_STORAGE"));
        assert!(!billing_variable_name("STRIPE_SECRET_KEY"));
    }

    #[test]
    fn every_answer_the_shell_gives_carries_its_request_id() {
        for code in ["not_found", "internal_error", "service_unavailable"] {
            let r = refusal(&Problem::new(code), "req_abc");
            let header = r.headers.iter().find(|(n, _)| n == "Kofra-Request-Id");
            assert_eq!(header.map(|(_, v)| v.as_str()), Some("req_abc"), "{code}");
            assert_eq!(r.json_body()["request_id"], "req_abc", "{code}");
        }
    }
}
