//! Erasing one release smoke fixture: a test account whose address is in
//! [`kofra_account::email::FIXTURE_DOMAIN`], its own workspaces and every
//! row that names them. This is not customer deletion. A customer's request
//! stays a request (`account.delete`). Every function here refuses any other
//! address before it reads anything.
//!
//! What is erased, and how its rows are found:
//!
//! - the user (`account_users`) and, by `ON DELETE CASCADE`, its sessions,
//!   e-mail links, authenticator, recovery codes, security events, passkeys
//!   and challenges;
//! - invites and captured mail for its address;
//! - each workspace it belongs to, which must have no other member, with its
//!   membership, API tokens, audit rows, idempotency records, deletion
//!   request, provisioning clock and rate-limit rows (and, where present, the
//!   cost samples that cascade from the workspace).
//!
//! Throttle rows (`account_throttle`) are not erased. They are keyed by an
//! HMAC that names no one and expire within a day.
//!
//! The erase is one D1 batch, so one transaction. Foreign keys keep it
//! whole: a workspace that gained another member, or that has billing
//! records, cannot be deleted, and the whole batch rolls back. The user is
//! deleted only once no membership names it.

use kofra_api_core::ports::{Acting, Env, Storage};

use crate::{
    Db, DbError, Stmt, Value,
    operator::{AUDIT_CREDENTIAL, AUDIT_WORKSPACE},
    params,
};

/// The most workspaces one fixture may have. Workspace creation is limited
/// per user per day; a fixture with more is not one this tool erases.
pub const MAX_WORKSPACES: usize = 10;

/// The most API tokens one fixture's workspaces may hold.
pub const MAX_TOKENS: usize = 200;

/// The audit operation of an erase.
pub const OPERATION: &str = "operator.fixtures.erase";

/// One fixture workspace.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Workspace {
    /// `ws_...`
    pub id: String,
    /// Its storage tenant, once provisioned.
    pub tenant_id: Option<String>,
}

/// A fixture found by its address, with the rows it owns.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fixture {
    /// `usr_...`
    pub user_id: String,
    /// The address as stored.
    pub email: String,
    /// The address's lookup key.
    pub email_key: String,
    /// Its workspaces, by ID.
    pub workspaces: Vec<Workspace>,
    /// The IDs of every API token of those workspaces.
    pub tokens: Vec<String>,
}

/// What a lookup found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Found {
    /// The address is not in the fixture domain. Nothing was read.
    NotFixture,
    /// No account has the address.
    Missing,
    /// A workspace of the fixture has another member.
    Shared,
    /// More than [`MAX_WORKSPACES`] workspaces or [`MAX_TOKENS`] tokens.
    TooLarge,
    /// The fixture.
    Fixture(Fixture),
}

/// The audit row of one erase attempt. No address, client address or user
/// agent: the actor is the operator credential.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuditRow {
    /// `aud_...`
    pub id: String,
    /// The request's ID.
    pub request_id: String,
    /// When.
    pub at_ms: u64,
    /// The fixture's user ID, when one was found.
    pub target: Option<String>,
    /// `succeeded` or `refused`.
    pub outcome: &'static str,
    /// The HTTP status answered.
    pub status: u16,
    /// The refusal's code.
    pub code: Option<&'static str>,
}

/// The tables counted, in the order of [`counts`]'s answer.
pub const TABLES: [&str; 18] = [
    "account_users",
    "account_sessions",
    "account_email_tokens",
    "account_totp_credentials",
    "account_recovery_codes",
    "account_security_events",
    "account_passkeys",
    "account_challenges",
    "account_invites",
    "account_mail_outbox",
    "account_provisioning",
    "api_workspaces",
    "api_members",
    "api_tokens",
    "api_audit",
    "api_idempotency",
    "api_deletion_requests",
    "api_rate_limits",
];

/// `IN` over a JSON array parameter.
fn each(n: usize) -> String {
    format!("(SELECT value FROM json_each(?{n}))")
}

fn json_list(items: impl IntoIterator<Item = String>) -> String {
    serde_json::to_string(&items.into_iter().collect::<Vec<_>>()).unwrap_or_else(|_| "[]".into())
}

impl Fixture {
    /// The API's rate-limit keys that name the fixture
    /// (`kofra_api_core::pipeline`): its workspaces, its console credential
    /// in each, and its tokens.
    pub fn rate_keys(&self) -> Vec<String> {
        let mut keys = Vec::new();
        for w in &self.workspaces {
            keys.push(format!("ws:{}", w.id));
            keys.push(format!("cred:console:{}:{}", w.id, self.user_id));
        }
        keys.extend(self.tokens.iter().map(|t| format!("cred:{t}")));
        keys
    }

    /// `?1` user, `?2` address key, `?3` address as stored, `?4` workspace
    /// IDs, `?5` rate-limit keys.
    fn params(&self) -> Vec<Value> {
        params![
            &self.user_id,
            &self.email_key,
            &self.email,
            json_list(self.workspaces.iter().map(|w| w.id.clone())),
            json_list(self.rate_keys()),
        ]
    }
}

/// Finds the fixture with the address key `email_key`.
pub async fn find<D: Db>(db: &D, email_key: &str) -> Result<Found, DbError> {
    if !kofra_account::email::is_fixture(email_key) {
        return Ok(Found::NotFixture);
    }
    let user = db
        .run(&Stmt::new(
            "SELECT id, email, email_key FROM account_users WHERE email_key = ?1",
            params![email_key],
        ))
        .await?;
    let Some(u) = user.rows.first() else {
        return Ok(Found::Missing);
    };
    let user_id = u.text("id")?;
    let email = u.text("email")?;
    // Checked again on the stored row: the erase acts on what is stored.
    let stored_key = u.text("email_key")?;
    if !kofra_account::email::is_fixture(&stored_key) {
        return Ok(Found::NotFixture);
    }
    let limit = i64::try_from(MAX_WORKSPACES + 1).unwrap_or(i64::MAX);
    let mut found = db
        .batch(&[
            Stmt::new(
                "SELECT w.id, w.tenant_id, \
                   (SELECT COUNT(*) FROM api_members o \
                     WHERE o.workspace_id = w.id AND o.user_id <> ?1) AS others \
                 FROM api_members m JOIN api_workspaces w ON w.id = m.workspace_id \
                 WHERE m.user_id = ?1 ORDER BY w.id LIMIT ?2",
                params![&user_id, limit],
            ),
            Stmt::new(
                "SELECT t.id FROM api_tokens t \
                 WHERE t.workspace_id IN (SELECT workspace_id FROM api_members WHERE user_id = ?1) \
                 ORDER BY t.id LIMIT ?2",
                params![&user_id, i64::try_from(MAX_TOKENS + 1).unwrap_or(i64::MAX)],
            ),
        ])
        .await?
        .into_iter();
    let (Some(ws), Some(toks)) = (found.next(), found.next()) else {
        return Err(DbError::Other);
    };
    if ws.rows.len() > MAX_WORKSPACES || toks.rows.len() > MAX_TOKENS {
        return Ok(Found::TooLarge);
    }
    let mut workspaces = Vec::with_capacity(ws.rows.len());
    for r in &ws.rows {
        if r.u64("others")? > 0 {
            return Ok(Found::Shared);
        }
        workspaces.push(Workspace {
            id: r.text("id")?,
            tenant_id: r.opt_text("tenant_id")?,
        });
    }
    let tokens = toks
        .rows
        .iter()
        .map(|r| r.text("id"))
        .collect::<Result<_, _>>()?;
    Ok(Found::Fixture(Fixture {
        user_id,
        email,
        email_key: stored_key,
        workspaces,
        tokens,
    }))
}

/// The rows of each table in [`TABLES`] that name the fixture.
pub async fn counts<D: Db>(db: &D, f: &Fixture) -> Result<Vec<(&'static str, u64)>, DbError> {
    let ws = each(4);
    let by_user = |t: &str| format!("(SELECT COUNT(*) FROM {t} WHERE user_id = ?1) AS {t}");
    let by_ws = |t: &str| format!("(SELECT COUNT(*) FROM {t} WHERE workspace_id IN {ws}) AS {t}");
    let cols = [
        "(SELECT COUNT(*) FROM account_users WHERE id = ?1) AS account_users".to_owned(),
        by_user("account_sessions"),
        by_user("account_email_tokens"),
        by_user("account_totp_credentials"),
        by_user("account_recovery_codes"),
        by_user("account_security_events"),
        by_user("account_passkeys"),
        by_user("account_challenges"),
        "(SELECT COUNT(*) FROM account_invites WHERE email_key = ?2) AS account_invites".to_owned(),
        "(SELECT COUNT(*) FROM account_mail_outbox WHERE to_addr IN (?2, ?3)) \
         AS account_mail_outbox"
            .to_owned(),
        by_ws("account_provisioning"),
        format!("(SELECT COUNT(*) FROM api_workspaces WHERE id IN {ws}) AS api_workspaces"),
        format!(
            "(SELECT COUNT(*) FROM api_members WHERE workspace_id IN {ws} OR user_id = ?1) \
             AS api_members"
        ),
        by_ws("api_tokens"),
        by_ws("api_audit"),
        by_ws("api_idempotency"),
        by_ws("api_deletion_requests"),
        format!(
            "(SELECT COUNT(*) FROM api_rate_limits WHERE key IN {}) AS api_rate_limits",
            each(5)
        ),
    ];
    let done = db
        .run(&Stmt::new(
            format!("SELECT {}", cols.join(", ")),
            f.params(),
        ))
        .await?;
    let row = done.rows.first().ok_or(DbError::Other)?;
    TABLES.iter().map(|t| Ok((*t, row.u64(t)?))).collect()
}

/// The audit row's insert.
fn audit_stmt(a: &AuditRow) -> Stmt {
    Stmt::new(
        "INSERT INTO api_audit (id, workspace_id, created_at, actor_type, actor_id, \
           credential_id, operation, target, dry_run, outcome, status, code, request_id, ip, \
           user_agent) \
         VALUES (?1, ?2, ?3, 'token', NULL, ?4, ?5, ?6, 0, ?7, ?8, ?9, ?10, NULL, NULL)",
        params![
            &a.id,
            AUDIT_WORKSPACE,
            a.at_ms,
            AUDIT_CREDENTIAL,
            OPERATION,
            a.target.as_deref(),
            a.outcome,
            a.status,
            a.code,
            &a.request_id,
        ],
    )
}

/// The erase, in foreign-key order, then its audit row; one transaction.
pub fn statements(f: &Fixture, audit: &AuditRow) -> Vec<Stmt> {
    let p = f.params();
    let ws = each(4);
    let mut out: Vec<Stmt> = [
        format!("DELETE FROM api_rate_limits WHERE key IN {}", each(5)),
        format!("DELETE FROM api_tokens WHERE workspace_id IN {ws}"),
        format!("DELETE FROM api_idempotency WHERE workspace_id IN {ws}"),
        format!("DELETE FROM api_audit WHERE workspace_id IN {ws}"),
        format!("DELETE FROM api_deletion_requests WHERE workspace_id IN {ws}"),
        format!("DELETE FROM account_provisioning WHERE workspace_id IN {ws}"),
        // Only the fixture's own membership: another member left behind
        // makes the next delete fail, and the whole batch with it.
        format!("DELETE FROM api_members WHERE workspace_id IN {ws} AND user_id = ?1"),
        format!("DELETE FROM api_workspaces WHERE id IN {ws}"),
        "DELETE FROM account_invites WHERE email_key = ?2".to_owned(),
        "DELETE FROM account_mail_outbox WHERE to_addr IN (?2, ?3)".to_owned(),
        // A membership made after the lookup keeps the user, so a repeat
        // finds it and its new workspace.
        "DELETE FROM account_users WHERE id = ?1 AND email_key = ?2 \
           AND NOT EXISTS (SELECT 1 FROM api_members WHERE user_id = ?1)"
            .to_owned(),
    ]
    .into_iter()
    .map(|sql| Stmt::new(sql, p.clone()))
    .collect();
    out.push(audit_stmt(audit));
    out
}

/// Erases the fixture and records it.
pub async fn erase<D: Db>(db: &D, f: &Fixture, audit: &AuditRow) -> Result<(), DbError> {
    if !kofra_account::email::is_fixture(&f.email_key) {
        return Err(DbError::Other);
    }
    db.batch(&statements(f, audit)).await.map(|_| ())
}

/// Records a refused erase.
pub async fn record<D: Db>(db: &D, audit: &AuditRow) -> Result<(), DbError> {
    db.run(&audit_stmt(audit)).await.map(|_| ())
}

/// Keys listed per storage call.
const KEY_PAGE: usize = 100;
/// The most access keys revoked per tenant: a fixture has a handful.
pub const MAX_KEYS: usize = 500;

/// An operator request's answer: a status and a JSON body.
#[derive(Debug, Clone, PartialEq)]
pub struct Reply {
    /// HTTP status.
    pub status: u16,
    /// The body.
    pub body: serde_json::Value,
}

fn reply(status: u16, code: &str) -> Reply {
    Reply {
        status,
        body: serde_json::json!({ "error": code }),
    }
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Body {
    email: String,
}

/// A refusal: its status and code.
struct Refused(u16, &'static str);

/// Clears the storage of each workspace with a tenant: refuses a tenant
/// with a bucket (this path never deletes stored data), then revokes every
/// access key. `Ok` with the keys revoked and the tenants left in place
/// (the storage plane does not serve tenant deletion yet). `Err(None)`:
/// storage unavailable.
async fn clear_storage<S: Storage>(
    storage: &S,
    f: &Fixture,
) -> Result<(usize, usize), Option<Refused>> {
    let mut revoked = 0;
    let mut tenants = 0;
    for tenant in f.workspaces.iter().filter_map(|w| w.tenant_id.as_deref()) {
        let buckets = storage.buckets(tenant, None, 1).await.map_err(|_| None)?;
        if !buckets.items.is_empty() {
            return Err(Some(Refused(409, "fixture_storage_not_empty")));
        }
        // Every page first, then the revokes: revoking while paging could
        // move the listing's position.
        let mut keys = Vec::new();
        let mut after: Option<String> = None;
        loop {
            let page = storage
                .keys(tenant, after.as_deref(), KEY_PAGE)
                .await
                .map_err(|_| None)?;
            keys.extend(page.items.into_iter().map(|k| k.id.to_string()));
            if keys.len() > MAX_KEYS {
                return Err(Some(Refused(409, "fixture_too_large")));
            }
            match page.next {
                Some(next) => after = Some(next),
                None => break,
            }
        }
        for key in &keys {
            let acting = Acting {
                tenant,
                principal: &f.user_id,
                idempotency_key: None,
                confirmation: None,
            };
            storage.revoke_key(acting, key).await.map_err(|_| None)?;
            revoked += 1;
        }
        tenants += 1;
    }
    Ok((revoked, tenants))
}

fn new_id<E: Env>(env: &E, prefix: &str) -> String {
    let mut random = [0_u8; 10];
    env.fill_random(&mut random);
    kofra_api_core::ids::make(prefix, env.now_ms(), random)
}

/// Answers `POST /operator/v1/fixtures/erase` with body `body`, for a
/// caller already authenticated as the operator. `request_id` is the
/// request's `req_...` ID.
///
/// 1. The fixture is found by its address ([`find`]). Any other address is
///    refused (`403 fixture_required`) before anything is read.
/// 2. Its storage is cleared ([`clear_storage`]).
/// 3. Its rows are counted, erased in one transaction with the audit row,
///    and counted again.
///
/// `200` with each table's before and after count when every after count is
/// zero; `409 fixture_erase_incomplete` with the counts when a row was added
/// while the erase ran (a repeat finishes it). Every refusal after the body
/// is read is recorded in the audit log too; a refusal that cannot be
/// recorded is answered `503`.
pub async fn run<D: Db, S: Storage, E: Env>(
    db: &D,
    storage: &S,
    env: &E,
    request_id: &str,
    body: &[u8],
) -> Reply {
    let audit = |target: Option<&str>, status: u16, code: Option<&'static str>| AuditRow {
        id: new_id(env, "aud"),
        request_id: request_id.to_owned(),
        at_ms: env.now_ms(),
        target: target.map(str::to_owned),
        outcome: if code.is_some() {
            "refused"
        } else {
            "succeeded"
        },
        status,
        code,
    };
    let refuse = async |target: Option<&str>, Refused(status, code): Refused| match record(
        db,
        &audit(target, status, Some(code)),
    )
    .await
    {
        Ok(()) => reply(status, code),
        Err(_) => reply(503, "service_unavailable"),
    };
    let Ok(Body { email }) = serde_json::from_slice::<Body>(body) else {
        return reply(400, "invalid_request");
    };
    let Some(address) = kofra_account::email::parse(&email) else {
        return reply(400, "invalid_request");
    };
    let f = match find(db, &address.key).await {
        Ok(Found::Fixture(f)) => f,
        Ok(Found::NotFixture) => return refuse(None, Refused(403, "fixture_required")).await,
        Ok(Found::Missing) => return refuse(None, Refused(404, "fixture_not_found")).await,
        Ok(Found::Shared) => {
            return refuse(None, Refused(409, "fixture_workspace_shared")).await;
        }
        Ok(Found::TooLarge) => return refuse(None, Refused(409, "fixture_too_large")).await,
        Err(_) => return reply(503, "service_unavailable"),
    };
    let (keys_revoked, tenants_retained) = match clear_storage(storage, &f).await {
        Ok(done) => done,
        Err(Some(r)) => return refuse(Some(&f.user_id), r).await,
        Err(None) => return reply(503, "service_unavailable"),
    };
    let Ok(before) = counts(db, &f).await else {
        return reply(503, "service_unavailable");
    };
    match erase(db, &f, &audit(Some(&f.user_id), 200, None)).await {
        Ok(()) => {}
        // A foreign key held: a workspace gained a member, or has billing
        // records. Nothing was erased.
        Err(DbError::Constraint(_)) => {
            return refuse(Some(&f.user_id), Refused(409, "fixture_not_erasable")).await;
        }
        Err(_) => return reply(503, "service_unavailable"),
    }
    let Ok(after) = counts(db, &f).await else {
        return reply(503, "service_unavailable");
    };
    let complete = after.iter().all(|(_, n)| *n == 0);
    let tables: Vec<_> = before
        .iter()
        .zip(&after)
        .map(|((table, b), (_, a))| serde_json::json!({ "table": table, "before": b, "after": a }))
        .collect();
    let mut body = serde_json::json!({
        "user_id": f.user_id,
        "workspaces": f.workspaces.iter().map(|w| &w.id).collect::<Vec<_>>(),
        "storage": {
            "keys_revoked": keys_revoked,
            "buckets": 0,
            "tenants_retained": tenants_retained,
        },
        "tables": tables,
        "complete": complete,
    });
    if complete {
        Reply { status: 200, body }
    } else {
        body["error"] = serde_json::json!("fixture_erase_incomplete");
        Reply { status: 409, body }
    }
}
