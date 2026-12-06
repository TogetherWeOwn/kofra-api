//! The Kofra API on Cloudflare Workers: the shell around `kofra-api-core`
//! (the management API, `/v1/*`) and `kofra-account` (the account
//! interface, `/account/v1/*`).
//!
//! Entry points (`entry.mjs`):
//! - the default one, for the public hostname: the API with API tokens;
//! - `Console`, a named entry point with no route, for the console's
//!   service binding: the API with console session assertions, and the
//!   account interface. `entry.mjs` marks its requests by giving the Rust
//!   handler an environment with a function under [`CONSOLE_MARK`]. No
//!   variable, secret or binding can hold a function, so configuration can
//!   never make a public request look like a console one.
//!
//! Bindings: `DB` (D1, the console's database, `migrations/`), `EMAIL`
//! (Email Service, when mail is sent). Settings: [`config`]. The storage
//! plane is a stub until its management entry point ships ([`storage`]).
//!
//! Logs carry the request ID, the status and error classes only: never a
//! token, a body, an address or a secret.

// The test-only confirmations must never reach a deployed Worker: they
// would let code confirm a request no person confirmed.
#[cfg(target_arch = "wasm32")]
const _: () = assert!(
    !kofra_api_core::confirm::TEST_SUPPORT,
    "the test-support feature of kofra-api-core is on in a Worker build"
);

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
    mail::WorkerMailer,
    route::Target,
    storage::{StoragePlane, TenancyPlane},
};

/// The environment key under which `entry.mjs` marks console requests.
pub const CONSOLE_MARK: &str = "KOFRA_CONSOLE_INGRESS";

/// Purpose of the subkey that hashes throttle keys (`Settings::subkey`).
/// Every copy of the Worker on one database derives the same key.
pub const THROTTLE_KEY: &[u8] = b"throttle keys";
/// Purpose of the subkey that tags addresses in mail logs.
pub const MAIL_TAG_KEY: &[u8] = b"mail log tags";

/// The API's ports on the Worker.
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
        if self.smoke_workspace.as_deref() == Some(workspace) {
            return Err(Problem::new("account_read_only")
                .detail("The release smoke workspace cannot issue upload keys."));
        }
        // Release smoke fixtures stay at zero bytes, configured or not. A
        // journey fixture writes only after a verified (test-mode) payment,
        // so never while billing is off.
        use kofra_store::operator::Fixture;
        match kofra_store::operator::fixture_kind(&*self.db, workspace).await {
            Ok(Fixture::None) => {}
            Ok(Fixture::Journey)
                if self
                    .billing
                    .as_ref()
                    .is_some_and(|(_, env)| billing::self_serve(env)) => {}
            Ok(Fixture::Smoke | Fixture::Journey) => {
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

/// The account service's ports on the Worker.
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

/// The settings, read and checked on the isolate's first request. A refused
/// setting is not kept: every request reads it again and is refused, with
/// the setting at fault in its log line.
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

/// The outbound function supplied by the JS entry point.
fn private_fetch_binding(env: &Env) -> Result<Function> {
    Ok(Reflect::get(env, &JsValue::from_str("KOFRA_PRIVATE_FETCH"))?.dyn_into()?)
}

/// The operator interface's token hash: read here, with the other settings,
/// and before them, so a request without the token is refused before the
/// settings, the body or the database are read.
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

/// The billing module can ask only for bindings in its own configuration.
fn billing_variable(env: &Env, name: &str) -> Option<String> {
    if matches!(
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
    {
        env.var(name).ok().map(|value| value.to_string())
    } else {
        None
    }
}

fn billing_secret(env: &Env, name: &str) -> Option<String> {
    if matches!(
        name,
        "STRIPE_SECRET_KEY"
            | "STRIPE_WEBHOOK_SECRET"
            | "BILLING_ALLOWED_ACCOUNTS"
            | "SELLER_LEGAL_NAME"
            | "SELLER_ADDRESS"
            | "SELLER_JURISDICTION"
            | "SUPPORT_EMAIL"
            | "BACKUP_PURGE_DAYS"
    ) {
        env.secret(name).ok().map(|value| value.to_string())
    } else {
        None
    }
}

fn database(env: &Env) -> Option<Rc<D1Db>> {
    env.d1("DB").ok().map(|db| Rc::new(D1Db::new(db)))
}

/// The storage plane the settings pick. `None` when the management plane
/// is picked but its binding is missing (the request is refused).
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

/// The tenancy plane the settings pick. With the management plane picked
/// but its binding missing, provisioning answers `Retry` (workspaces stay
/// setting up) and pages.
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

fn accounts(
    db: &Rc<D1Db>,
    s: &Settings,
    env: &Env,
    ctx: Option<Rc<Context>>,
) -> Accounts<AccountPorts> {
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

/// Reads at most [`route::MAX_BODY`] bytes of the body; `None` if larger.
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
        body.extend_from_slice(&chunk?);
        if body.len() as u64 > route::MAX_BODY {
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

/// An answer the shell gives itself, with a request ID of its own, as the
/// API gives every answer.
fn problem(code: &'static str, retry_after: Option<u32>) -> Result<Response> {
    let mut p = Problem::new(code);
    if let Some(s) = retry_after {
        p = p.retry_after(s);
    }
    refuse(p)
}

/// [`problem`] for a refusal built by the caller.
fn refuse(p: Problem) -> Result<Response> {
    use kofra_api_core::ports::Env as _;
    let mut random = [0_u8; 10];
    WorkerEnv.fill_random(&mut random);
    let id = kofra_api_core::ids::make("req", WorkerEnv.now_ms(), random);
    let mut r = p.render(&id);
    r.set_header("Kofra-Request-Id", id);
    r.set_header("Cache-Control", "no-store");
    respond(r.status, &r.headers, r.body)
}

/// Runs `work`, or answers `503` once the handler deadline passes (the
/// idempotency lease relies on no handler outliving it).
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

/// Every answer names its operation for the log line `entry.mjs` writes
/// ([`route::OPERATION_HEADER`]). An error is answered here as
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
    // Both self-serve routes are dark while the flag is off, before any
    // configuration or body read.
    let plans_closed = ((target == Target::Plans
        || (target == Target::Billing && path == billing::FIRST_PUT))
        && !self_serve)
        // The teardown only needs billing: journey fixtures left from a run
        // stay erasable after self-serve is switched off.
        || (target == Target::Operator
            && path == journey_teardown::PATH
            && !billing::enabled(&env));
    if target == Target::NotFound {
        // A path outside `/v1` that would reach an API operation with `/v1`
        // in front says so. The Worker's other routes, closed or not, are not
        // mentioned: they answer like any unknown path.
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
    // The client address: the edge's, on the public hostname only. Console
    // requests carry the browser's address in `Kofra-Client-IP`, which only
    // the account interface reads, and only for throttles and its log.
    let client_ip = match ingress {
        Ingress::Public => req
            .headers()
            .get("CF-Connecting-IP")?
            .and_then(|v| v.trim().parse().ok()),
        Ingress::Console => None,
    };
    // The API reads four request headers; the other services read their own.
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
            // Mail that would be dropped is refused here, not lost later.
            if s.mail.sends() && !has_email_binding(&env) {
                worker::console_error!("config: MAIL_MODE sends but there is no EMAIL binding");
                return problem("internal_error", None);
            }
            let acc = accounts(&db, &s, &env, Some(Rc::new(ctx)));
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
            // The real storage plane only: the stub would list a fixture's
            // tenant as empty.
            let storage = match &s.storage {
                StorageSetting::Stub => None,
                StorageSetting::Mgmt { .. } => {
                    let Some(storage) = storage_plane(&s, &env) else {
                        worker::console_error!("config: no STORAGE_MGMT binding");
                        return problem("internal_error", None);
                    };
                    Some(storage)
                }
            };
            match with_deadline(fixture_erase::handle(
                &db,
                storage.as_ref(),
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
            // One answer per colo for its `max-age`: the public list costs no
            // database read per request. Cache errors only skip the cache.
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

/// Every minute: delete expired outbox mail (it holds working links) and
/// retry workspaces still setting up. In the run scheduled for the first
/// minute of each hour (the event's own scheduled time, so a late start
/// still counts): delete expired rows and clear old client data
/// ([`kofra_store::purge`]).
/// Retention cutoffs use the clock.
#[event(scheduled)]
async fn scheduled(event: ScheduledEvent, env: Env, _ctx: ScheduleContext) {
    let Some(db) = database(&env) else {
        worker::console_error!("cron: no DB binding");
        return;
    };
    let now = {
        use kofra_api_core::ports::Env as _;
        WorkerEnv.now_ms()
    };
    // Before the settings are read: a refused setting must not keep links.
    if kofra_store::purge::outbox(&*db, now).await.is_err() {
        worker::console_error!("cron: outbox purge failed");
    }
    let s = match settings(&env) {
        Ok(s) => s,
        Err(BadSetting(name)) => {
            worker::console_error!("cron: refused setting {name}");
            return;
        }
    };
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let scheduled_at = event.schedule().max(0.0) as u64;
    let hourly = scheduled_at % 3_600_000 < 60_000;
    let acc = accounts(&db, &s, &env, None);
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
