use std::net::IpAddr;

use crate::{
    audit::{AuditRecord, Outcome, clean_user_agent},
    auth::{self, Principal},
    handlers::{self, Input},
    http::{Request, Response},
    idempotency::{self, Begin, Stored},
    ids,
    ports::{
        AuditStore, Directory, Env, IdempotencyStore, Ports, RateLimiter, Storage, Tenant,
        WorkspaceState,
    },
    problem::Problem,
    ratelimit::{self, Decision, Policy},
    router::{self, Matched},
    validate::Query,
};

/// Settings of one deployment. Keys come from Worker secrets.
#[derive(Clone)]
pub struct Config {
    pub s3_endpoint: String,
    pub console_url: String,
    pub cursor_key: [u8; 32],
    /// Key of console session assertions; `None` refuses every assertion.
    pub console_key: Option<[u8; 32]>,
}

impl std::fmt::Debug for Config {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Config")
            .field("s3_endpoint", &self.s3_endpoint)
            .field("console_url", &self.console_url)
            .field("cursor_key", &"<secret>")
            .field("console_key", &self.console_key.map(|_| "<secret>"))
            .finish()
    }
}

pub struct Api<P: Ports> {
    pub ports: P,
    pub config: Config,
}

pub struct Ctx<'a, P: Ports> {
    pub api: &'a Api<P>,
    pub req: &'a Request,
    pub matched: Matched,
    pub principal: Principal,
    pub query: Query,
    pub input: Input,
    pub dry_run: bool,
    pub idempotency_key: Option<String>,
    pub idempotency_fingerprint: Option<[u8; 32]>,
    pub tenant: Option<(String, Tenant)>,
    pub now_ms: u64,
    pub request_id: String,
    pub(crate) limits: &'a mut Limits,
    pending_audit: Option<AuditRecord>,
    started_audit: Option<AuditRecord>,
}

impl<P: Ports> Ctx<'_, P> {
    pub(crate) async fn begin_creation(&mut self) -> Result<(), Problem> {
        self.api
            .take_creation(&self.principal, self.now_ms, self.limits)
            .await?;
        if let Some(row) = self.pending_audit.take() {
            self.api.ports.audit().begin(&row).await?;
            self.started_audit = Some(row);
        }
        Ok(())
    }
    pub fn tenant_id(&self) -> Result<&str, Problem> {
        self.tenant
            .as_ref()
            .map(|(id, _)| id.as_str())
            .ok_or_else(|| Problem::new("internal_error"))
    }

    pub fn acting(&self) -> Result<crate::ports::Acting<'_>, Problem> {
        Ok(crate::ports::Acting {
            tenant: self.tenant_id()?,
            principal: &self.principal.user_id,
            idempotency_key: self.idempotency_key.as_deref(),
            confirmation: crate::confirm::of(&self.principal),
        })
    }

    pub fn require(&self, need: crate::confirm::Need) -> Result<(), Problem> {
        crate::confirm::check(crate::confirm::of(&self.principal), need).map_err(Problem::from)
    }

    pub fn new_id(&self, prefix: &str) -> String {
        let mut r = [0u8; 10];
        self.api.ports.env().fill_random(&mut r);
        ids::make(prefix, self.now_ms, r)
    }
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct BucketUsageListBody {
    pub(crate) data: Vec<kofra_api_types::BucketUsage>,
    pub(crate) next_cursor: Option<String>,
}

#[derive(Debug, Clone)]
pub enum ReplyBody {
    AuditList(crate::audit::AuditListBody),
    Json(serde_json::Value),
    BucketList(BucketListBody),
    TokenList(handlers::TokenListBody),
    ObjectList(ObjectListBody),
    BucketUsageList(BucketUsageListBody),
    AccessKeyList(AccessKeyListBody),
    UsageDayList(UsageDayListBody),
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct BucketListBody {
    pub(crate) data: Vec<kofra_api_types::Bucket>,
    pub(crate) next_cursor: Option<String>,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct ObjectListBody {
    pub(crate) data: Vec<kofra_api_types::ObjectSummary>,
    pub(crate) next_cursor: Option<String>,
    pub(crate) prefixes: Vec<String>,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct AccessKeyListBody {
    pub(crate) data: Vec<kofra_api_types::AccessKey>,
    pub(crate) next_cursor: Option<String>,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct UsageDayListBody {
    pub(crate) data: Vec<kofra_api_types::UsageDay>,
    pub(crate) next_cursor: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct Reply {
    pub status: u16,
    pub body: Option<ReplyBody>,
    pub replay_body: Option<serde_json::Value>,
    pub headers: Vec<(String, String)>,
    pub created: Option<String>,
    pub no_store: bool,
}

impl Reply {
    pub fn json(status: u16, body: serde_json::Value) -> Self {
        Self {
            status,
            body: Some(ReplyBody::Json(body)),
            ..Self::default()
        }
    }

    pub fn empty(status: u16) -> Self {
        Self {
            status,
            ..Self::default()
        }
    }

    fn response(&self) -> Response {
        let mut r = match &self.body {
            Some(ReplyBody::AuditList(body)) => Response::json(self.status, body),
            Some(ReplyBody::Json(body)) => Response::json(self.status, body),
            Some(ReplyBody::BucketList(body)) => Response::json(self.status, body),
            Some(ReplyBody::TokenList(body)) => Response::json(self.status, body),
            Some(ReplyBody::ObjectList(body)) => Response::json(self.status, body),
            Some(ReplyBody::BucketUsageList(body)) => Response::json(self.status, body),
            Some(ReplyBody::AccessKeyList(body)) => Response::json(self.status, body),
            Some(ReplyBody::UsageDayList(body)) => Response::json(self.status, body),
            None => Response::empty(self.status),
        };
        for (n, v) in &self.headers {
            r.set_header(n, v.clone());
        }
        r
    }
}

fn creates_credential(op_id: &str) -> bool {
    matches!(
        op_id,
        "keys.create" | "keys.rotate" | "tokens.create" | "tokens.roll"
    )
}

fn is_write(method: &str) -> bool {
    matches!(method, "POST" | "PATCH" | "DELETE")
}

#[derive(Default)]
pub(crate) struct Limits {
    policies: Vec<Policy>,
    taken: Vec<(Policy, Decision)>,
}

impl<P: Ports> Api<P> {
    pub fn new(ports: P, config: Config) -> Self {
        Self { ports, config }
    }

    pub async fn handle(&self, req: Request) -> Response {
        let now_ms = self.ports.env().now_ms();
        let mut r = [0u8; 10];
        self.ports.env().fill_random(&mut r);
        let request_id = ids::make("req", now_ms, r);
        let mut limits = Limits::default();
        let mut resp = match self.run(&req, now_ms, &request_id, &mut limits).await {
            Ok(r) => r,
            Err(p) => p.render(&request_id),
        };
        resp.set_header("Kofra-Request-Id", request_id.clone());
        if !limits.policies.is_empty() {
            resp.set_header(
                "RateLimit-Policy",
                ratelimit::policy_header(&limits.policies),
            );
        }
        if let Some(h) = ratelimit::limit_header(&limits.taken) {
            resp.set_header("RateLimit", h);
        }
        resp.set_header("Cache-Control", "no-store");
        resp.set_header("X-Content-Type-Options", "nosniff");
        resp
    }

    async fn audit_refusal(&self, principal: &Principal, ctx: AuditCtx<'_>, problem: &Problem) {
        let mut row = ctx.row(principal);
        row.outcome = Outcome::Refused;
        row.status = Some(problem.status());
        row.code = Some(problem.code.to_owned());
        let rate = self.ports.rate();
        let cred = format!("cred:{}", principal.credential_key());
        let ws = format!("ws:{}", principal.workspace.id);
        let own = rate
            .take(&cred, &ratelimit::CREDENTIAL_REFUSAL_ROWS, ctx.now_ms)
            .await;
        let room = match own {
            Ok(d) if d.allowed => {
                rate.take(&ws, &ratelimit::WORKSPACE_REFUSAL_ROWS, ctx.now_ms)
                    .await
            }
            other => other,
        };
        if matches!(room, Ok(d) if d.allowed) {
            let _ = self.ports.audit().begin(&row).await;
        }
    }

    async fn take(
        &self,
        plan: &[(String, Policy)],
        now_ms: u64,
        limits: &mut Limits,
    ) -> Result<(), Problem> {
        for (key, policy) in plan {
            let d = self.ports.rate().take(key, policy, now_ms).await?;
            limits.taken.push((*policy, d));
            if !d.allowed {
                return Err(Problem::new("rate_limited").retry_after(d.retry_after_secs));
            }
        }
        Ok(())
    }

    async fn admit(
        &self,
        principal: &Principal,
        op: &kofra_api_types::routes::Operation,
        req: &Request,
        audit_ctx: AuditCtx<'_>,
        now_ms: u64,
        limits: &mut Limits,
    ) -> Result<(), Problem> {
        let write = is_write(&req.method);
        let cred = format!("cred:{}", principal.credential_key());
        let ws = format!("ws:{}", principal.workspace.id);
        let mut own = vec![(cred.clone(), ratelimit::CREDENTIAL_DEFAULT)];
        let mut shared = vec![(ws.clone(), ratelimit::WORKSPACE_DEFAULT)];
        if write {
            own.push((cred.clone(), ratelimit::CREDENTIAL_WRITES));
            shared.push((ws, ratelimit::WORKSPACE_WRITES));
        }
        limits.policies = own.iter().chain(&shared).map(|(_, p)| *p).collect();
        if creates_credential(op.id) {
            limits.policies.push(ratelimit::WORKSPACE_CREDENTIALS);
        }

        if let Err(p) = principal.check_ip(req.client_ip) {
            limits.policies.push(ratelimit::CREDENTIAL_REFUSALS);
            self.take(&[(cred, ratelimit::CREDENTIAL_REFUSALS)], now_ms, limits)
                .await?;
            if write {
                self.audit_refusal(principal, audit_ctx, &p).await;
            }
            return Err(p);
        }
        self.take(&own, now_ms, limits).await?;
        if let Err(p) = principal.authorize(op.scopes) {
            if write {
                self.audit_refusal(principal, audit_ctx, &p).await;
            }
            return Err(p);
        }
        self.take(&shared, now_ms, limits).await
    }

    async fn take_creation(
        &self,
        principal: &Principal,
        now_ms: u64,
        limits: &mut Limits,
    ) -> Result<(), Problem> {
        let policy = ratelimit::WORKSPACE_CREDENTIALS;
        let key = format!("ws:{}", principal.workspace.id);
        let d = self.ports.rate().take(&key, &policy, now_ms).await?;
        limits.taken.push((policy, d));
        if d.allowed {
            Ok(())
        } else {
            Err(Problem::new("rate_limited").retry_after(d.retry_after_secs))
        }
    }

    async fn load_tenant(
        &self,
        principal: &Principal,
        op_id: &str,
    ) -> Result<Option<(String, Tenant)>, Problem> {
        if matches!(op_id, "tokens.create" | "tokens.roll") {
            if let (WorkspaceState::Active, Some(tenant_id)) = (
                principal.workspace.state,
                principal.workspace.tenant_id.as_deref(),
            ) && self.ports.storage().tenant(tenant_id).await?.access
                == kofra_api_types::AccountAccess::None
            {
                return Err(Problem::new("account_unavailable"));
            }
            return Ok(None);
        }
        if !handlers::needs_tenant(op_id) {
            return Ok(None);
        }
        let ws = &principal.workspace;
        let (WorkspaceState::Active, Some(tenant_id)) = (ws.state, ws.tenant_id.as_deref()) else {
            return Err(Problem::new("service_unavailable")
                .detail("The workspace is still being set up.")
                .retry_after(5));
        };
        let tenant = self.ports.storage().tenant(tenant_id).await?;
        if !handlers::works_when_unavailable(op_id)
            && tenant.access == kofra_api_types::AccountAccess::None
        {
            return Err(
                Problem::new("account_unavailable").detail(match tenant.state {
                    kofra_api_types::AccountState::Deleting => "The account is being deleted.",
                    _ => "The account is blocked.",
                }),
            );
        }
        if handlers::refused_when_read_only(op_id)
            && tenant.access == kofra_api_types::AccountAccess::ReadOnly
        {
            return Err(Problem::new("account_read_only").detail(
                "The account is suspended in read-only mode, so this request cannot add data or credentials.",
            ));
        }
        Ok(Some((tenant_id.to_owned(), tenant)))
    }

    async fn run(
        &self,
        req: &Request,
        now_ms: u64,
        request_id: &str,
        limits: &mut Limits,
    ) -> Result<Response, Problem> {
        let matched = router::route(&req.method, &req.path)?;
        let op = matched.op;
        let principal =
            auth::authenticate(&self.ports, self.config.console_key.as_ref(), req, now_ms).await?;
        let write = is_write(&req.method);
        let audit_ctx = AuditCtx {
            api: self,
            op_id: op.id,
            target: handlers::path_target(&matched),
            req,
            request_id,
            now_ms,
            dry_run: op.dry_run
                && Query::parse(&req.query, handlers::declared_query(op.id))
                    .ok()
                    .and_then(|q| q.dry_run().ok())
                    .unwrap_or(false),
        };
        self.admit(&principal, op, req, audit_ctx.clone(), now_ms, limits)
            .await?;
        self.touch(&principal, now_ms).await;
        handlers::check_path(&matched)?;

        let query = Query::parse(&req.query, handlers::declared_query(op.id))?;
        handlers::check_query(op.id, &query)?;
        let dry_run = op.dry_run && query.dry_run()?;
        let idempotency_key = match req.header(idempotency::HEADER) {
            _ if !write => None,
            Err(_) => {
                return Err(Problem::new("validation_failed")
                    .detail("The Idempotency-Key header is repeated.")
                    .errors(vec![crate::problem::FieldError::new(
                        "#header/Idempotency-Key",
                        "repeated",
                        "Give this header once.",
                    )]));
            }
            Ok(Some(v)) => Some(idempotency::parse_key(v)?.to_owned()),
            Ok(None) => None,
        };
        let input = handlers::decode_input(op.id, req)?;

        let ws_id = principal.workspace.id.clone();
        let claim = match &idempotency_key {
            Some(key) => {
                let fp = idempotency::fingerprint(
                    &principal.credential_key(),
                    &req.method,
                    &req.path,
                    &query.fingerprint_form(),
                    &req.body,
                );
                let begin = self
                    .ports
                    .idempotency()
                    .begin(
                        &ws_id,
                        key,
                        &fp,
                        now_ms,
                        idempotency::LEASE_MS,
                        idempotency::TTL_MS,
                    )
                    .await?;
                if let Some(p) = idempotency::refusal(&begin) {
                    return Err(p);
                }
                if let Begin::Done(stored) = &begin
                    && stored
                        .headers
                        .iter()
                        .any(|(n, _)| n == idempotency::RERUN_MARK)
                {
                    None
                } else if let Begin::Done(stored) = begin {
                    let mut r = Response {
                        status: stored.status,
                        headers: stored.headers,
                        body: stored.body,
                    };
                    r.set_header("Idempotent-Replayed", "true");
                    if let Some(code) = crate::problem::stored_code(r.status, &r.body) {
                        r.set_header(crate::problem::PROBLEM_HEADER, code);
                    }
                    return Ok(r);
                } else {
                    let Begin::Started { claimed_at_ms } = begin else {
                        return Err(Problem::new("internal_error"));
                    };
                    Some((key.clone(), fp, claimed_at_ms))
                }
            }
            None => None,
        };

        let tenant = match self.load_tenant(&principal, op.id).await {
            Ok(t) => t,
            Err(p) => {
                if let Some((key, fp, at)) = &claim {
                    let _ = self.ports.idempotency().release(&ws_id, key, fp, *at).await;
                }
                return Err(p);
            }
        };

        if let Err(p) = handlers::precheck(op.id, &principal) {
            if let Some((key, fp, at)) = &claim {
                let _ = self.ports.idempotency().release(&ws_id, key, fp, *at).await;
            }
            self.audit_refusal(&principal, audit_ctx.clone(), &p).await;
            return Err(p);
        }

        let target = handlers::input_target(&input).or_else(|| audit_ctx.target.clone());
        let defer_audit = write && creates_credential(op.id);
        let (started_audit, pending_audit) = if write {
            let mut row = AuditCtx {
                target,
                dry_run,
                ..audit_ctx.clone()
            }
            .row(&principal);
            row.outcome = Outcome::Pending;
            if defer_audit {
                (None, Some(row))
            } else {
                if let Err(e) = self.ports.audit().begin(&row).await {
                    if let Some((key, fp, at)) = &claim {
                        let _ = self.ports.idempotency().release(&ws_id, key, fp, *at).await;
                    }
                    return Err(e.into());
                }
                (Some(row), None)
            }
        } else {
            (None, None)
        };

        let mut ctx = Ctx {
            api: self,
            req,
            matched,
            principal,
            query,
            input,
            dry_run,
            idempotency_key: idempotency_key.clone(),
            idempotency_fingerprint: claim.as_ref().map(|(_, fp, _)| *fp),
            tenant,
            now_ms,
            request_id: request_id.to_owned(),
            limits,
            pending_audit,
            started_audit,
        };
        let result = handlers::dispatch(&mut ctx).await;
        let started_audit = ctx.started_audit.take();
        let principal = ctx.principal;
        let (resp, replay_body, created, code, no_store) = match &result {
            Ok(reply) => (
                reply.response(),
                reply.replay_body.clone(),
                reply.created.clone(),
                None,
                reply.no_store,
            ),
            Err(p) => (p.render(request_id), None, None, Some(p.code), false),
        };

        if let Some(row) = started_audit {
            let code = code.map(|c| {
                if crate::problem::catalogue().contains_key(c) {
                    c
                } else {
                    "internal_error"
                }
            });
            let outcome = Outcome::of_status(resp.status);
            if let Some(new_id) = created
                .as_deref()
                .filter(|_| matches!(op.id, "keys.rotate" | "tokens.roll"))
            {
                let _ = self
                    .ports
                    .audit()
                    .finish_replacing_target(&ws_id, &row.id, outcome, resp.status, code, new_id)
                    .await;
            } else {
                let _ = self
                    .ports
                    .audit()
                    .finish(
                        &ws_id,
                        &row.id,
                        outcome,
                        resp.status,
                        code,
                        created.as_deref(),
                    )
                    .await;
            }
        } else if defer_audit
            && let Err(p) = &result
            && resp.status < 500
            && resp.status != 429
        {
            self.audit_refusal(&principal, audit_ctx, p).await;
        }
        if let Some((key, fp, at)) = claim {
            let store = self.ports.idempotency();
            if no_store && resp.status < 300 {
                let stored = Stored {
                    status: resp.status,
                    headers: vec![(idempotency::RERUN_MARK.to_owned(), "1".to_owned())],
                    body: Vec::new(),
                };
                let _ = store.finish(&ws_id, &key, &fp, at, &stored).await;
            } else if resp.status < 500
                && resp.status != 429
                && code != Some("idempotency_key_reused")
                && code != Some("idempotency_key_in_use")
                && code != Some("confirmation_required")
                && code != Some("account_read_only")
                && code != Some("account_unavailable")
            {
                let stored = Stored {
                    status: resp.status,
                    headers: resp
                        .headers
                        .iter()
                        .filter(|(n, _)| {
                            !n.eq_ignore_ascii_case("Retry-After")
                                && !n.eq_ignore_ascii_case("Kofra-Request-Id")
                                && !n.eq_ignore_ascii_case(crate::problem::PROBLEM_HEADER)
                        })
                        .cloned()
                        .collect(),
                    body: match replay_body {
                        Some(body) => serde_json::to_vec(&body).unwrap_or_default(),
                        None => resp.body.clone(),
                    },
                };
                let _ = store.finish(&ws_id, &key, &fp, at, &stored).await;
            } else {
                let _ = store.release(&ws_id, &key, &fp, at).await;
            }
        }
        Ok(resp)
    }

    async fn touch(&self, principal: &Principal, now_ms: u64) {
        if let crate::auth::Credential::Token {
            id,
            last_used_at_ms,
            ..
        } = &principal.credential
        {
            let hour = now_ms - now_ms % 3_600_000;
            if last_used_at_ms.is_none_or(|t| t < hour) {
                let _ = self.ports.directory().touch_token(id, hour).await;
            }
        }
    }
}

#[derive(Clone)]
struct AuditCtx<'a> {
    api: &'a dyn RowIds,
    op_id: &'static str,
    target: Option<String>,
    req: &'a Request,
    request_id: &'a str,
    now_ms: u64,
    dry_run: bool,
}

trait RowIds {
    fn row_id(&self, now_ms: u64) -> String;
}

impl<P: Ports> RowIds for Api<P> {
    fn row_id(&self, now_ms: u64) -> String {
        let mut r = [0u8; 10];
        self.ports.env().fill_random(&mut r);
        ids::make("aud", now_ms, r)
    }
}

impl AuditCtx<'_> {
    fn row(&self, principal: &Principal) -> AuditRecord {
        AuditRecord {
            id: self.api.row_id(self.now_ms),
            workspace_id: principal.workspace.id.clone(),
            created_at_ms: self.now_ms,
            actor_type: principal.actor_type(),
            actor_id: Some(principal.user_id.clone()),
            credential_id: principal.token_id().map(str::to_owned),
            operation: self.op_id.to_owned(),
            target: crate::audit::clean_target(self.target.as_deref()),
            dry_run: self.dry_run,
            outcome: Outcome::Pending,
            status: None,
            code: None,
            request_id: self.request_id.to_owned(),
            ip: self.req.client_ip.map(|ip: IpAddr| ip.to_string()),
            user_agent: clean_user_agent(self.req.header("User-Agent").ok().flatten()),
        }
    }
}
