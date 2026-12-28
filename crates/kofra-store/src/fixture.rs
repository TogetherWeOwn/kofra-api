use kofra_api_core::ports::{Acting, Env, Storage, StorageError};

use crate::{
    Db, DbError, Stmt, Value,
    operator::{AUDIT_CREDENTIAL, AUDIT_WORKSPACE},
    params,
};

pub const MAX_WORKSPACES: usize = 10;

pub const MAX_TOKENS: usize = 200;

pub const OPERATION: &str = "operator.fixtures.erase";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Workspace {
    pub id: String,
    pub tenant_id: Option<String>,
    pub closed: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fixture {
    pub user_id: String,
    pub email: String,
    pub email_key: String,
    pub workspaces: Vec<Workspace>,
    pub tokens: Vec<String>,
    pub billing: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Found {
    NotFixture,
    Missing,
    Shared,
    TooLarge,
    Fixture(Fixture),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuditRow {
    pub id: String,
    pub workspace_id: String,
    pub operation: &'static str,
    pub request_id: String,
    pub at_ms: u64,
    pub target: Option<String>,
    pub outcome: &'static str,
    pub status: Option<u16>,
    pub code: Option<&'static str>,
}

pub const RESERVE: &str = "operator.fixtures.reserve";

pub const REVOKE_KEY: &str = "operator.fixtures.revoke_key";

pub const DRAIN_MS: u64 = 2 * kofra_api_core::idempotency::HANDLER_DEADLINE_MS;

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

fn each(n: usize) -> String {
    format!("(SELECT value FROM json_each(?{n}))")
}

fn json_list(items: impl IntoIterator<Item = String>) -> String {
    serde_json::to_string(&items.into_iter().collect::<Vec<_>>()).unwrap_or_else(|_| "[]".into())
}

impl Fixture {
    pub fn rate_keys(&self) -> Vec<String> {
        let mut keys = Vec::new();
        for w in &self.workspaces {
            keys.push(format!("ws:{}", w.id));
            keys.push(format!("cred:console:{}:{}", w.id, self.user_id));
        }
        keys.extend(self.tokens.iter().map(|t| format!("cred:{t}")));
        keys
    }

    fn params(&self) -> Vec<Value> {
        let tenants: Vec<(&str, Option<&str>)> = self
            .workspaces
            .iter()
            .map(|w| (w.id.as_str(), w.tenant_id.as_deref()))
            .collect();
        params![
            &self.user_id,
            &self.email_key,
            &self.email,
            json_list(self.workspaces.iter().map(|w| w.id.clone())),
            json_list(self.rate_keys()),
            serde_json::to_string(&tenants).unwrap_or_else(|_| "[]".into()),
            json_list(self.tokens.iter().cloned()),
        ]
    }

    fn guard(&self) -> Stmt {
        let ws = each(4);
        let mut changed = vec![
            "NOT EXISTS (SELECT 1 FROM account_users WHERE id = ?1 AND email_key = ?2)".to_owned(),
            format!(
                "EXISTS (SELECT 1 FROM api_members WHERE workspace_id IN {ws} AND user_id <> ?1)"
            ),
            format!(
                "EXISTS (SELECT 1 FROM api_members WHERE user_id = ?1 AND workspace_id NOT IN {ws})"
            ),
            "EXISTS (SELECT 1 FROM json_each(?6) j \
               LEFT JOIN api_workspaces w ON w.id = json_extract(j.value, '$[0]') \
               WHERE w.id IS NULL OR w.tenant_id IS NOT json_extract(j.value, '$[1]'))"
                .to_owned(),
        ];
        if self.billing {
            changed.push(format!(
                "EXISTS (SELECT 1 FROM billing_accounts WHERE workspace_id IN {ws})"
            ));
        }
        Stmt::new(
            format!(
                "INSERT INTO api_audit (id, workspace_id, created_at, actor_type, operation, \
                   dry_run, outcome, request_id) \
                 SELECT '{GUARD_ID}', '', 0, 'token', '', 0, 'refused', '' WHERE {}",
                changed.join(" OR ")
            ),
            self.params(),
        )
    }
}

const GUARD_ID: &str = "fixture_changed";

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
    let stored_key = u.text("email_key")?;
    if !kofra_account::email::is_fixture(&stored_key) {
        return Ok(Found::NotFixture);
    }
    let limit = i64::try_from(MAX_WORKSPACES + 1).unwrap_or(i64::MAX);
    let mut found = db
        .batch(&[
            Stmt::new(
                "SELECT w.id, w.tenant_id, w.state, \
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
            Stmt::new(
                "SELECT EXISTS (SELECT 1 FROM sqlite_master \
                   WHERE type = 'table' AND name = 'billing_accounts') AS billing",
                vec![],
            ),
        ])
        .await?
        .into_iter();
    let (Some(ws), Some(toks), Some(billing)) = (found.next(), found.next(), found.next()) else {
        return Err(DbError::Other);
    };
    let billing = billing
        .rows
        .first()
        .ok_or(DbError::Other)?
        .bool("billing")?;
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
            closed: r.text("state")? == "closed",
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
        billing,
    }))
}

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
        format!(
            "(SELECT COUNT(*) FROM api_tokens WHERE id IN {}) AS api_tokens",
            each(7)
        ),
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

pub async fn finish_audit<D: Db>(
    db: &D,
    id: &str,
    outcome: &str,
    status: u16,
    code: Option<&str>,
) -> Result<(), DbError> {
    db.run(&Stmt::new(
        "UPDATE api_audit SET outcome = ?2, status = ?3, code = ?4 WHERE id = ?1",
        params![id, outcome, status, code],
    ))
    .await
    .map(drop)
}

fn audit_stmt(a: &AuditRow) -> Stmt {
    Stmt::new(
        "INSERT INTO api_audit (id, workspace_id, created_at, actor_type, actor_id, \
           credential_id, operation, target, dry_run, outcome, status, code, request_id, ip, \
           user_agent) \
         VALUES (?1, ?2, ?3, 'token', NULL, ?4, ?5, ?6, 0, ?7, ?8, ?9, ?10, NULL, NULL)",
        params![
            &a.id,
            &a.workspace_id,
            a.at_ms,
            AUDIT_CREDENTIAL,
            a.operation,
            a.target.as_deref(),
            a.outcome,
            a.status,
            a.code,
            &a.request_id,
        ],
    )
}

pub async fn reserved_at<D: Db>(db: &D, f: &Fixture) -> Result<Option<u64>, DbError> {
    let done = db
        .run(&Stmt::new(
            "SELECT MAX(created_at) AS at FROM api_audit \
             WHERE workspace_id = ?1 AND operation = ?2 AND target = ?3",
            params![AUDIT_WORKSPACE, RESERVE, &f.user_id],
        ))
        .await?;
    done.rows.first().ok_or(DbError::Other)?.opt_u64("at")
}

pub async fn reserve<D: Db>(
    db: &D,
    f: &Fixture,
    now_ms: u64,
    mark: Option<&AuditRow>,
) -> Result<(), DbError> {
    if !kofra_account::email::is_fixture(&f.email_key) {
        return Err(DbError::Other);
    }
    let ws = each(1);
    let list = json_list(f.workspaces.iter().map(|w| w.id.clone()));
    let mut stmts = vec![
        f.guard(),
        Stmt::new(
            "DELETE FROM account_sessions WHERE user_id = ?1",
            params![&f.user_id],
        ),
        Stmt::new(
            format!(
                "UPDATE api_tokens SET revoked_at = ?2 \
                 WHERE workspace_id IN {ws} AND revoked_at IS NULL"
            ),
            params![&list, now_ms],
        ),
        Stmt::new(
            format!("UPDATE api_workspaces SET state = 'closed' WHERE id IN {ws}"),
            params![&list],
        ),
    ];
    stmts.extend(mark.map(audit_stmt));
    db.batch(&stmts).await.map(drop)
}

pub async fn pending_keys<D: Db>(
    db: &D,
    f: &Fixture,
    rows: &[AuditRow],
) -> Result<Vec<(String, String)>, DbError> {
    let mut stmts: Vec<Stmt> = vec![f.guard()];
    stmts.extend(rows.iter().map(audit_stmt));
    stmts.push(Stmt::new(
        format!(
            "SELECT DISTINCT workspace_id, target FROM api_audit \
             WHERE workspace_id IN {} AND operation = ?2 AND outcome = 'pending' \
               AND target IS NOT NULL \
             ORDER BY workspace_id, target",
            each(1)
        ),
        params![
            json_list(f.workspaces.iter().map(|w| w.id.clone())),
            REVOKE_KEY
        ],
    ));
    let done = db.batch(&stmts).await?;
    done.last()
        .ok_or(DbError::Other)?
        .rows
        .iter()
        .map(|r| Ok((r.text("workspace_id")?, r.text("target")?)))
        .collect()
}

pub async fn revoked<D: Db>(db: &D, workspace: &str, key: &str) -> Result<(), DbError> {
    db.run(&Stmt::new(
        "UPDATE api_audit SET outcome = 'succeeded', status = 204 \
         WHERE workspace_id = ?1 AND operation = ?2 AND target = ?3 AND outcome = 'pending'",
        params![workspace, REVOKE_KEY, key],
    ))
    .await
    .map(drop)
}

pub const LOGGED_PAGE: usize = 100;

const KEY_OPERATIONS: [&str; 4] = ["keys.create", "keys.update", "keys.rotate", "keys.revoke"];

pub async fn logged_keys<D: Db>(
    db: &D,
    f: &Fixture,
    erased: &std::collections::BTreeSet<&str>,
) -> Result<(Vec<(String, String)>, Vec<(String, String)>), DbError> {
    let list = json_list(
        f.workspaces
            .iter()
            .filter(|w| !erased.contains(w.id.as_str()))
            .map(|w| w.id.clone()),
    );
    let ws = each(1);
    let pairs = |done: &crate::Done| -> Result<Vec<(String, String)>, DbError> {
        done.rows
            .iter()
            .map(|r| Ok((r.text("workspace_id")?, r.text("target")?)))
            .collect()
    };
    let done = db
        .batch(&[
            Stmt::new(
                format!(
                    "SELECT DISTINCT a.workspace_id, a.target FROM api_audit a \
                     WHERE a.workspace_id IN {ws} AND a.operation IN (?2, ?3, ?4, ?5) \
                       AND a.target IS NOT NULL AND a.dry_run = 0 AND a.outcome <> 'refused' \
                       AND NOT EXISTS (SELECT 1 FROM api_audit r \
                         WHERE r.workspace_id = a.workspace_id AND r.operation = ?7 \
                           AND r.target = a.target) \
                     ORDER BY a.workspace_id, a.target LIMIT ?6"
                ),
                params![
                    &list,
                    KEY_OPERATIONS[0],
                    KEY_OPERATIONS[1],
                    KEY_OPERATIONS[2],
                    KEY_OPERATIONS[3],
                    i64::try_from(LOGGED_PAGE).unwrap_or(i64::MAX),
                    REVOKE_KEY
                ],
            ),
            Stmt::new(
                format!(
                    "SELECT DISTINCT workspace_id, target FROM api_audit \
                     WHERE workspace_id IN {ws} AND operation = ?2 AND target IS NOT NULL"
                ),
                params![&list, REVOKE_KEY],
            ),
        ])
        .await?;
    let (Some(logged), Some(recorded)) = (done.first(), done.get(1)) else {
        return Err(DbError::Other);
    };
    Ok((pairs(logged)?, pairs(recorded)?))
}

pub fn statements(f: &Fixture, audit: &AuditRow) -> Vec<Stmt> {
    let p = f.params();
    let ws = each(4);
    let mut out: Vec<Stmt> = vec![f.guard()];
    out.extend(
        [
            format!("DELETE FROM api_rate_limits WHERE key IN {}", each(5)),
            format!("DELETE FROM api_tokens WHERE id IN {}", each(7)),
            format!("DELETE FROM api_idempotency WHERE workspace_id IN {ws}"),
            format!("DELETE FROM api_audit WHERE workspace_id IN {ws}"),
            format!("DELETE FROM api_deletion_requests WHERE workspace_id IN {ws}"),
            format!("DELETE FROM account_provisioning WHERE workspace_id IN {ws}"),
            format!("DELETE FROM api_members WHERE workspace_id IN {ws} AND user_id = ?1"),
            format!("DELETE FROM api_workspaces WHERE id IN {ws}"),
            "DELETE FROM account_invites WHERE email_key = ?2".to_owned(),
            "DELETE FROM account_mail_outbox WHERE to_addr IN (?2, ?3)".to_owned(),
            "DELETE FROM account_users WHERE id = ?1 AND email_key = ?2 \
           AND NOT EXISTS (SELECT 1 FROM api_members WHERE user_id = ?1)"
                .to_owned(),
        ]
        .into_iter()
        .map(|sql| Stmt::new(sql, p.clone())),
    );
    out.push(audit_stmt(audit));
    out
}

pub async fn erase<D: Db>(db: &D, f: &Fixture, audit: &AuditRow) -> Result<(), DbError> {
    if !kofra_account::email::is_fixture(&f.email_key) {
        return Err(DbError::Other);
    }
    db.batch(&statements(f, audit)).await.map(|_| ())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InviteErase {
    None,
    AccountExists { invites: u64 },
    Erased { before: u64, after: u64 },
}

pub async fn erase_invites<D: Db>(
    db: &D,
    email_key: &str,
    audit: &AuditRow,
) -> Result<InviteErase, DbError> {
    if !kofra_account::email::is_fixture(email_key) {
        return Err(DbError::Other);
    }
    let exists_user = "EXISTS (SELECT 1 FROM account_users WHERE email_key = ?1)";
    let count = "SELECT COUNT(*) AS n FROM account_invites WHERE email_key = ?1";
    let any = db
        .run(&Stmt::new(
            "SELECT EXISTS (SELECT 1 FROM account_invites WHERE email_key = ?1) AS any",
            params![email_key],
        ))
        .await?;
    if !any.rows.first().ok_or(DbError::Other)?.bool("any")? {
        return Ok(InviteErase::None);
    }
    let done = db
        .batch(&[
            Stmt::new(
                format!("SELECT ({count}) AS n, {exists_user} AS account"),
                params![email_key],
            ),
            Stmt::new(
                format!(
                    "INSERT INTO api_audit (id, workspace_id, created_at, actor_type, actor_id, \
                       credential_id, operation, target, dry_run, outcome, status, code, \
                       request_id, ip, user_agent) \
                     SELECT ?2, ?3, ?4, 'token', NULL, ?5, ?6, NULL, 0, \
                       CASE WHEN {exists_user} THEN 'refused' ELSE 'succeeded' END, \
                       CASE WHEN {exists_user} THEN 409 ELSE 200 END, \
                       CASE WHEN {exists_user} THEN 'fixture_changed' ELSE NULL END, \
                       ?7, NULL, NULL \
                     WHERE EXISTS (SELECT 1 FROM account_invites WHERE email_key = ?1)"
                ),
                params![
                    email_key,
                    &audit.id,
                    AUDIT_WORKSPACE,
                    audit.at_ms,
                    AUDIT_CREDENTIAL,
                    OPERATION,
                    &audit.request_id
                ],
            ),
            Stmt::new(
                format!("DELETE FROM account_invites WHERE email_key = ?1 AND NOT {exists_user}"),
                params![email_key],
            ),
            Stmt::new(count, params![email_key]),
        ])
        .await?;
    let (Some(first), Some(last)) = (done.first(), done.last()) else {
        return Err(DbError::Other);
    };
    let first = first.rows.first().ok_or(DbError::Other)?;
    let before = first.u64("n")?;
    let after = last.rows.first().ok_or(DbError::Other)?.u64("n")?;
    Ok(if before == 0 {
        InviteErase::None
    } else if first.bool("account")? {
        InviteErase::AccountExists { invites: before }
    } else {
        InviteErase::Erased { before, after }
    })
}

pub async fn record<D: Db>(db: &D, audit: &AuditRow) -> Result<(), DbError> {
    db.run(&audit_stmt(audit)).await.map(|_| ())
}

const KEY_PAGE: usize = 100;
pub const MAX_KEYS: usize = 500;

#[derive(Debug, Clone, PartialEq)]
pub struct Reply {
    pub status: u16,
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

struct Refused(u16, &'static str);

async fn list_keys<S: Storage>(storage: &S, tenant: &str) -> Result<Vec<String>, Option<Refused>> {
    let mut keys = Vec::new();
    let mut after: Option<String> = None;
    for _ in 0..=MAX_KEYS / KEY_PAGE + 1 {
        let page = storage
            .unrevoked_key_ids(tenant, after.as_deref(), KEY_PAGE)
            .await
            .map_err(|_| None)?;
        keys.extend(page.items);
        if keys.len() > MAX_KEYS {
            return Err(Some(Refused(409, "fixture_too_large")));
        }
        match page.next {
            None => return Ok(keys),
            Some(next) if after.as_deref() == Some(next.as_str()) => return Err(None),
            Some(next) => after = Some(next),
        }
    }
    Err(None)
}

fn tenants(f: &Fixture) -> impl Iterator<Item = (&str, &str)> {
    f.workspaces
        .iter()
        .filter_map(|w| Some((w.id.as_str(), w.tenant_id.as_deref()?)))
}

async fn revoke<S: Storage>(storage: Option<&S>, tenant: &str, user: &str, key: &str) -> bool {
    let Some(storage) = storage else {
        return false;
    };
    for _ in 0..2 {
        let acting = Acting {
            tenant,
            principal: user,
            idempotency_key: None,
            confirmation: None,
        };
        match storage.revoke_key(acting, key).await {
            Ok(()) | Err(StorageError::KeyNotFound) => return true,
            Err(_) => {}
        }
    }
    false
}

struct Held {
    buckets: usize,
    keys: Vec<(String, String, String)>,
}

async fn held<S: Storage>(
    storage: Option<&S>,
    f: &Fixture,
    erased: &std::collections::BTreeSet<&str>,
) -> Result<Held, Option<Refused>> {
    let mut out = Held {
        buckets: 0,
        keys: Vec::new(),
    };
    let Some(storage) = storage else {
        return if tenants(f).next().is_none() {
            Ok(out)
        } else {
            Err(None)
        };
    };
    for (ws, tenant) in tenants(f).filter(|(workspace, _)| !erased.contains(workspace)) {
        out.buckets += storage
            .buckets(tenant, None, 1)
            .await
            .map_err(|_| None)?
            .items
            .len();
        for key in list_keys(storage, tenant).await? {
            out.keys.push((ws.to_owned(), tenant.to_owned(), key));
            if out.keys.len() > MAX_KEYS {
                return Err(Some(Refused(409, "fixture_too_large")));
            }
        }
    }
    Ok(out)
}

fn new_id<E: Env>(env: &E, prefix: &str) -> String {
    let mut random = [0_u8; 10];
    env.fill_random(&mut random);
    kofra_api_core::ids::make(prefix, env.now_ms(), random)
}

fn table_counts(
    before: &[(&'static str, u64)],
    after: Option<&[(&'static str, u64)]>,
) -> Vec<serde_json::Value> {
    before
        .iter()
        .enumerate()
        .map(|(i, (table, b))| match after {
            Some(a) => serde_json::json!({ "table": table, "before": b, "after": a[i].1 }),
            None => serde_json::json!({ "table": table, "before": b }),
        })
        .collect()
}

pub const REVOKES_PER_REQUEST: usize = 100;

pub async fn run<D: Db, S: Storage, E: Env>(
    db: &D,
    storage: Option<&S>,
    env: &E,
    request_id: &str,
    body: &[u8],
) -> Reply {
    let row = |workspace: &str,
               operation: &'static str,
               target: Option<&str>,
               outcome: &'static str,
               status: Option<u16>,
               code: Option<&'static str>| AuditRow {
        id: new_id(env, "aud"),
        workspace_id: workspace.to_owned(),
        operation,
        request_id: request_id.to_owned(),
        at_ms: env.now_ms(),
        target: target.map(str::to_owned),
        outcome,
        status,
        code,
    };
    let refuse = async |target: Option<&str>, Refused(status, code): Refused| match record(
        db,
        &row(
            AUDIT_WORKSPACE,
            OPERATION,
            target,
            "refused",
            Some(status),
            Some(code),
        ),
    )
    .await
    {
        Ok(()) => reply(status, code),
        Err(_) => reply(503, "service_unavailable"),
    };
    let unavailable = || reply(503, "service_unavailable");
    let Ok(Body { email }) = serde_json::from_slice::<Body>(body) else {
        return reply(400, "invalid_request");
    };
    let Some(address) = kofra_account::email::parse(&email) else {
        return reply(400, "invalid_request");
    };
    let f = match find(db, &address.key).await {
        Ok(Found::Fixture(f)) => f,
        Ok(Found::NotFixture) => return refuse(None, Refused(403, "fixture_required")).await,
        Ok(Found::Missing) => {
            let audit = row(
                AUDIT_WORKSPACE,
                OPERATION,
                None,
                "succeeded",
                Some(200),
                None,
            );
            return match erase_invites(db, &address.key, &audit).await {
                Ok(InviteErase::Erased { before, after }) => Reply {
                    status: 200,
                    body: serde_json::json!({
                        "user_id": null,
                        "workspaces": [],
                        "storage": {
                            "keys_revoked": 0,
                            "keys_left": 0,
                            "buckets": 0,
                            "tenants_retained": 0,
                        },
                        "tables": [{ "table": "account_invites", "before": before, "after": after }],
                        "complete": after == 0,
                    }),
                },
                Ok(InviteErase::AccountExists { .. }) => reply(409, "fixture_changed"),
                Ok(InviteErase::None) => refuse(None, Refused(404, "fixture_not_found")).await,
                Err(_) => reply(503, "service_unavailable"),
            };
        }
        Ok(Found::Shared) => {
            return refuse(None, Refused(409, "fixture_workspace_shared")).await;
        }
        Ok(Found::TooLarge) => return refuse(None, Refused(409, "fixture_too_large")).await,
        Err(_) => return unavailable(),
    };
    let user = f.user_id.as_str();
    let not_erasable = Refused(409, "fixture_not_erasable");
    let (Ok(before), Ok(reserved)) = (counts(db, &f).await, reserved_at(db, &f).await) else {
        return unavailable();
    };
    let now = env.now_ms();
    let workspaces = f.workspaces.iter().map(|w| &w.id).collect::<Vec<_>>();
    let waiting = |status: &str, retry_after: u64| Reply {
        status: 202,
        body: serde_json::json!({
            "status": status,
            "retry_after": retry_after,
            "user_id": f.user_id,
            "workspaces": workspaces,
            "tables": table_counts(&before, None),
        }),
    };
    let all_closed = f.workspaces.iter().all(|w| w.closed);
    match reserved {
        Some(at) if all_closed && now >= at + DRAIN_MS => {}
        Some(at) if all_closed => {
            return waiting("draining", (at + DRAIN_MS - now).div_ceil(1000));
        }
        _ => {
            let mark = row(
                AUDIT_WORKSPACE,
                RESERVE,
                Some(user),
                "succeeded",
                Some(202),
                None,
            );
            return match reserve(db, &f, now, Some(&mark)).await {
                Ok(()) => waiting("draining", DRAIN_MS.div_ceil(1000)),
                Err(DbError::Constraint(_)) => refuse(Some(user), not_erasable).await,
                Err(_) => unavailable(),
            };
        }
    }
    if storage.is_none() && tenants(&f).next().is_some() {
        return refuse(Some(user), Refused(409, "fixture_storage_unreachable")).await;
    }
    match reserve(db, &f, now, None).await {
        Ok(()) => {}
        Err(DbError::Constraint(_)) => return refuse(Some(user), not_erasable).await,
        Err(_) => return unavailable(),
    }
    let mut tenants_retained = tenants(&f).count();
    let mut tenants_before = None;
    let mut erased = std::collections::BTreeSet::new();
    if let Some(storage) = storage {
        for workspace in &f.workspaces {
            match storage
                .erase_smoke_tenant(&workspace.id, workspace.tenant_id.as_deref())
                .await
            {
                Ok(Some(before @ 0..=1)) => {
                    *tenants_before.get_or_insert(0_u64) += u64::from(before);
                    tenants_retained -= usize::from(workspace.tenant_id.is_some());
                    erased.insert(workspace.id.as_str());
                }
                Ok(None) => {}
                _ => return unavailable(),
            }
        }
    }
    let found = match held(storage, &f, &erased).await {
        Ok(h) if h.buckets > 0 => {
            return refuse(Some(user), Refused(409, "fixture_storage_not_empty")).await;
        }
        Ok(h) => h,
        Err(Some(r)) => return refuse(Some(user), r).await,
        Err(None) => return unavailable(),
    };
    let Ok((logged, recorded)) = logged_keys(db, &f, &erased).await else {
        return unavailable();
    };
    let more_logged = logged.len() >= LOGGED_PAGE;
    let recorded: std::collections::BTreeSet<_> = recorded.into_iter().collect();
    let candidates: std::collections::BTreeSet<(String, String)> = found
        .keys
        .iter()
        .map(|(ws, _, key)| (ws.clone(), key.clone()))
        .chain(logged)
        .filter(|(ws, _)| !erased.contains(ws.as_str()))
        .filter(|pair| !recorded.contains(pair))
        .collect();
    let rows: Vec<AuditRow> = candidates
        .iter()
        .map(|(ws, key)| row(ws, REVOKE_KEY, Some(key), "pending", None, None))
        .collect();
    let Ok(mut pending) = pending_keys(db, &f, &rows).await else {
        return unavailable();
    };
    pending.retain(|(ws, _)| !erased.contains(ws.as_str()));
    let mut keys_revoked = 0;
    for (ws, key) in pending.iter().take(REVOKES_PER_REQUEST) {
        let Some(tenant) = tenants(&f).find(|(w, _)| w == ws).map(|(_, t)| t) else {
            continue;
        };
        if !revoke(storage, tenant, user, key).await || revoked(db, ws, key).await.is_err() {
            return unavailable();
        }
        keys_revoked += 1;
    }
    if pending.len() > REVOKES_PER_REQUEST || more_logged {
        return waiting("revoking", 0);
    }
    let left = match held(storage, &f, &erased).await {
        Ok(h) => h,
        Err(_) => return unavailable(),
    };
    if left.buckets > 0 || !left.keys.is_empty() {
        let incomplete = Refused(409, "fixture_erase_incomplete");
        return refuse(Some(user), incomplete).await;
    }
    match erase(
        db,
        &f,
        &row(
            AUDIT_WORKSPACE,
            OPERATION,
            Some(user),
            "succeeded",
            Some(200),
            None,
        ),
    )
    .await
    {
        Ok(()) => {}
        Err(DbError::Constraint(_)) => return refuse(Some(user), not_erasable).await,
        Err(_) => return unavailable(),
    }
    let Ok(after) = counts(db, &f).await else {
        return reply(503, "fixture_erased_recount_unavailable");
    };
    let complete = after.iter().all(|(_, n)| *n == 0);
    let mut body = serde_json::json!({
        "user_id": f.user_id,
        "workspaces": workspaces,
        "storage": {
            "keys_revoked": keys_revoked,
            "keys_left": 0,
            "buckets": 0,
            "tenants_retained": tenants_retained,
        },
        "tables": table_counts(&before, Some(&after)),
        "complete": complete,
    });
    if let Some(before) = tenants_before {
        body["storage"]["smoke_tenants"] = serde_json::json!({ "before": before, "after": 0 });
    }
    if complete {
        return Reply { status: 200, body };
    }
    let failed = row(
        AUDIT_WORKSPACE,
        OPERATION,
        Some(user),
        "failed",
        Some(409),
        Some("fixture_erase_incomplete"),
    );
    if record(db, &failed).await.is_err() {
        return unavailable();
    }
    body["error"] = serde_json::json!("fixture_erase_incomplete");
    Reply { status: 409, body }
}
