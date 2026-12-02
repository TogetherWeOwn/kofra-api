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
//! The erase runs in two D1 batches, each one transaction, around the
//! storage calls ([`run`]). Each batch starts with a guard that fails the
//! whole batch when the fixture is no longer what the lookup found: its
//! address changed, a workspace gained another member, its workspaces or
//! their tenants changed, or a workspace has billing records.
//!
//! 1. [`reserve`] ends the fixture's sessions, revokes its API tokens and
//!    closes its workspaces, so no new request of the fixture can change
//!    them, and the provisioning retry leaves them alone.
//! 2. Storage: access keys are revoked; a bucket refuses the erase.
//! 3. [`erase`] deletes the rows, with the erase's audit row. Foreign keys
//!    hold too: a workspace with another member or billing records cannot be
//!    deleted. The user is deleted only once no membership names it.

use kofra_api_core::ports::{Acting, Env, Storage, StorageError};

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
    /// Whether it is closed (a stopped fixture's workspaces are).
    pub closed: bool,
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
    /// Whether the database has billing records (`billing_accounts`).
    pub billing: bool,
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

/// One audit row of the erase. No address, client address or user agent:
/// the actor is the operator credential.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuditRow {
    /// `aud_...`
    pub id: String,
    /// [`AUDIT_WORKSPACE`], or the fixture workspace a key revocation is in.
    pub workspace_id: String,
    /// [`OPERATION`], [`RESERVE`] or [`REVOKE_KEY`].
    pub operation: &'static str,
    /// The request's ID.
    pub request_id: String,
    /// When.
    pub at_ms: u64,
    /// The fixture's user ID, or the key ID of a revocation.
    pub target: Option<String>,
    /// `succeeded`, `refused`, `failed` or `pending`.
    pub outcome: &'static str,
    /// The HTTP status answered.
    pub status: Option<u16>,
    /// The refusal's code.
    pub code: Option<&'static str>,
}

/// The audit operation that stops a fixture and starts its drain.
pub const RESERVE: &str = "operator.fixtures.reserve";

/// The audit operation of one access key revocation, written to the
/// fixture workspace's own log before the revocation runs, so a repeat
/// finishes a revocation that a failure left half done.
pub const REVOKE_KEY: &str = "operator.fixtures.revoke_key";

/// How long after the fixture is stopped its erase waits: the handler
/// deadline, which no request already under way outlives, and as long
/// again for a storage write it sent to settle.
pub const DRAIN_MS: u64 = 2 * kofra_api_core::idempotency::HANDLER_DEADLINE_MS;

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
    /// IDs, `?5` rate-limit keys, `?6` `[workspace, tenant or null]` pairs,
    /// `?7` API token IDs.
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

    /// The guard that starts each batch: a statement that fails (a `CHECK`
    /// on `api_audit.id`, which no row here can pass) when the fixture is no
    /// longer what [`find`] found, so the batch rolls back whole.
    fn guard(&self) -> Stmt {
        let ws = each(4);
        let mut changed = vec![
            // Its address left the fixture domain, or the user is gone.
            "NOT EXISTS (SELECT 1 FROM account_users WHERE id = ?1 AND email_key = ?2)".to_owned(),
            // A workspace gained another member.
            format!(
                "EXISTS (SELECT 1 FROM api_members WHERE workspace_id IN {ws} AND user_id <> ?1)"
            ),
            // It joined a workspace the lookup did not see.
            format!(
                "EXISTS (SELECT 1 FROM api_members WHERE user_id = ?1 AND workspace_id NOT IN {ws})"
            ),
            // A workspace went away or its tenant changed.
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

/// The ID the guard writes: it fails `api_audit`'s `CHECK (id GLOB 'aud_?*')`.
const GUARD_ID: &str = "fixture_changed";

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
            // Billing's tables exist only once its migration is applied.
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

/// An audit row's insert.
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

/// When the fixture was stopped ([`reserve`] with a mark), if it was.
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

/// Stops the fixture before its storage is touched, in one transaction
/// behind the guard: ends its sessions, revokes its API tokens at `now_ms`
/// and closes its workspaces (a closed workspace refuses every credential,
/// and provisioning leaves it alone). With `mark`, records when, which
/// starts the drain ([`DRAIN_MS`]). Safe to repeat.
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

/// Records, in each fixture workspace's own log and before any revocation
/// runs, the access keys about to be revoked; answers every key so
/// recorded, including those of an earlier attempt, by workspace.
pub async fn pending_keys<D: Db>(
    db: &D,
    f: &Fixture,
    rows: &[AuditRow],
) -> Result<Vec<(String, String)>, DbError> {
    // Behind the guard: no record is written for a fixture that changed
    // (or was erased by another request) since the lookup.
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

/// Records that the revocation of `key` in `workspace` was acknowledged,
/// so a repeat does not send it again.
pub async fn revoked<D: Db>(db: &D, workspace: &str, key: &str) -> Result<(), DbError> {
    db.run(&Stmt::new(
        "UPDATE api_audit SET outcome = 'succeeded', status = 204 \
         WHERE workspace_id = ?1 AND operation = ?2 AND target = ?3 AND outcome = 'pending'",
        params![workspace, REVOKE_KEY, key],
    ))
    .await
    .map(drop)
}

/// Log-named keys taken per request ([`logged_keys`]).
pub const LOGGED_PAGE: usize = 100;

/// The API operations whose audit rows name an access key (their target):
/// a rotation names its source key, which it leaves disabled.
const KEY_OPERATIONS: [&str; 4] = ["keys.create", "keys.update", "keys.rotate", "keys.revoke"];

/// The access keys the fixture workspaces' own audit logs name, with those
/// already recorded for revocation by an erase. Storage lists only active
/// keys; the log also names a disabled key and one whose revoke stopped
/// half-way, which a repeated revoke finishes.
pub async fn logged_keys<D: Db>(
    db: &D,
    f: &Fixture,
) -> Result<(Vec<(String, String)>, Vec<(String, String)>), DbError> {
    let list = json_list(f.workspaces.iter().map(|w| w.id.clone()));
    let ws = each(1);
    let pairs = |done: &crate::Done| -> Result<Vec<(String, String)>, DbError> {
        done.rows
            .iter()
            .map(|r| Ok((r.text("workspace_id")?, r.text("target")?)))
            .collect()
    };
    let done = db
        .batch(&[
            // Only rows that could have changed storage: not refused, not
            // a dry run. One page of those not yet recorded: a repeat takes
            // the next.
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

/// The erase behind the guard, in foreign-key order, then its audit row;
/// one transaction.
pub fn statements(f: &Fixture, audit: &AuditRow) -> Vec<Stmt> {
    let p = f.params();
    let ws = each(4);
    let mut out: Vec<Stmt> = vec![f.guard()];
    out.extend(
        [
            format!("DELETE FROM api_rate_limits WHERE key IN {}", each(5)),
            // By primary key. A token the lookup did not see still names
            // the fixture's membership, so the membership delete below
            // fails on its foreign key and the whole batch with it.
            format!("DELETE FROM api_tokens WHERE id IN {}", each(7)),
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
        .map(|sql| Stmt::new(sql, p.clone())),
    );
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

/// What [`erase_invites`] found, in one transaction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InviteErase {
    /// No invite for the address.
    None,
    /// An account exists for the address now: nothing was deleted, and the
    /// audit row records the refusal (`409`). A repeat erases the account.
    AccountExists {
        /// Invites for the address.
        invites: u64,
    },
    /// The invites were deleted, and the audit row records it (`200`).
    Erased {
        /// Invites before.
        before: u64,
        /// Invites after.
        after: u64,
    },
}

/// Deletes the invites for a fixture address that has no account. One
/// transaction counts them, writes the audit row (`audit.id` and
/// `audit.request_id`, classified from the same state: `succeeded` 200, or
/// `refused` 409 `fixture_changed` when an account exists), deletes them
/// unless an account exists, and counts again.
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
    // One read first, for the usual answer (no invite): `account_invites`
    // has no index on `email_key` until the next migration release, so the
    // transaction below reads the table four times and runs only when there
    // is something to erase. The transaction still decides on its own state.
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
            // The audit row first, only when there is an invite, classified
            // from the state this transaction sees.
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

/// Records a refusal or a failure.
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

/// Every access key ID of `tenant`. A listing longer than [`MAX_KEYS`] is
/// refused; one whose position does not advance, or that takes more pages
/// than [`MAX_KEYS`] allows, is a storage fault (`Err(None)`).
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

/// The fixture's workspaces that have a tenant.
fn tenants(f: &Fixture) -> impl Iterator<Item = (&str, &str)> {
    f.workspaces
        .iter()
        .filter_map(|w| Some((w.id.as_str(), w.tenant_id.as_deref()?)))
}

/// Revokes `key`, once more on a failure: a revoke is safe to repeat, and
/// a repeat finishes one that stopped half-way. A key the tenant does not
/// have (`KeyNotFound`) needs nothing more.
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

/// What the storage of the fixture's tenants holds: buckets (at most one
/// counted per tenant) and access keys, by workspace and tenant.
struct Held {
    buckets: usize,
    keys: Vec<(String, String, String)>,
}

/// Lists every tenant before anything is changed. Reads only.
/// Without a storage plane (`None`), only a fixture without tenants is
/// listed, as holding nothing.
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

/// The most key revocations one request sends; the rest wait for a repeat.
pub const REVOKES_PER_REQUEST: usize = 100;

/// Answers `POST /operator/v1/fixtures/erase` with body `body`, for a
/// caller already authenticated as the operator. `request_id` is the
/// request's `req_...` ID. The erase takes at least two requests:
///
/// 1. The fixture is found by its address ([`find`]). Any other address is
///    refused (`403 fixture_required`) before anything is read.
/// 2. Until the fixture is stopped with every workspace closed, a request
///    stops it ([`reserve`], with its mark) and answers `202 draining` with
///    `retry_after`, before storage is read. So does a request that finds a
///    workspace made since: the drain starts again.
/// 3. During the drain ([`DRAIN_MS`] from the latest mark), `202 draining`.
/// 4. After it, no request of the fixture can still be under way. A request
///    stops it again, lists its storage (a bucket refuses the erase: this
///    path never deletes stored data), records each key revocation in the
///    workspace's own log and sends at most [`REVOKES_PER_REQUEST`] of
///    them, each acknowledged one recorded (`202 revoking` while some are
///    left). Then it lists storage once more; anything left answers `409
///    fixture_erase_incomplete` and erases nothing. Last, [`erase`] deletes
///    the rows with the audit row in one transaction, and they are counted
///    again.
///
/// `200` with each table's count before and after when every after count is
/// zero. A guard that finds the fixture changed answers `409
/// fixture_not_erasable`; a repeat looks it up again. Every refusal after the
/// body is read is recorded in the audit log too; a refusal that cannot be
/// recorded is answered `503`.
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
        // No account: an invite minted for the address may still be there (a
        // sign-up that never happened). It goes, with the audit row.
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
                // Recorded in the same transaction; a repeat erases the account.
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
        // Stopped with every workspace closed, and drained: go on.
        Some(at) if all_closed && now >= at + DRAIN_MS => {}
        // Stopped; the drain is still running.
        Some(at) if all_closed => {
            return waiting("draining", (at + DRAIN_MS - now).div_ceil(1000));
        }
        // Not stopped yet, or a workspace was made since: stop it now and
        // start the drain from this mark.
        _ => {
            match reserve(db, &f, now, None).await {
                Ok(()) => {}
                Err(DbError::Constraint(_)) => return refuse(Some(user), not_erasable).await,
                Err(_) => return unavailable(),
            }
            // The mark is written after the stop has committed, with the
            // time then, so the drain counts from the stop itself. Without
            // the mark, a repeat stops the fixture again.
            let mark = row(
                AUDIT_WORKSPACE,
                RESERVE,
                Some(user),
                "succeeded",
                Some(202),
                None,
            );
            return match record(db, &mark).await {
                Ok(()) => waiting("draining", DRAIN_MS.div_ceil(1000)),
                Err(_) => unavailable(),
            };
        }
    }
    // A tenant's storage must be the real one: a stand-in would list it
    // empty, and its rows would go while its keys and buckets stayed.
    if storage.is_none() && tenants(&f).next().is_some() {
        return refuse(Some(user), Refused(409, "fixture_storage_unreachable")).await;
    }
    // Once more, without a mark: a session made since is ended too.
    match reserve(db, &f, now, None).await {
        Ok(()) => {}
        Err(DbError::Constraint(_)) => return refuse(Some(user), not_erasable).await,
        Err(_) => return unavailable(),
    }
    // Isolated smoke tenants have no storage credentials. Erase them by
    // workspace reference first, including if provisioning lost its reply.
    // Repeating after an ambiguous error cannot get stuck listing a tenant
    // that the previous erase already removed.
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
    let Ok((logged, recorded)) = logged_keys(db, &f).await else {
        return unavailable();
    };
    // A full page: the log may name more keys, which a repeat takes.
    let more_logged = logged.len() >= LOGGED_PAGE;
    let recorded: std::collections::BTreeSet<_> = recorded.into_iter().collect();
    let candidates: std::collections::BTreeSet<(String, String)> = found
        .keys
        .iter()
        .map(|(ws, _, key)| (ws.clone(), key.clone()))
        .chain(logged)
        .filter(|pair| !recorded.contains(pair))
        .collect();
    let rows: Vec<AuditRow> = candidates
        .iter()
        .map(|(ws, key)| row(ws, REVOKE_KEY, Some(key), "pending", None, None))
        .collect();
    let Ok(pending) = pending_keys(db, &f, &rows).await else {
        return unavailable();
    };
    let mut keys_revoked = 0;
    for (ws, key) in pending.iter().take(REVOKES_PER_REQUEST) {
        if erased.contains(ws.as_str()) {
            return unavailable();
        }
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
    // Nothing may be left before the rows go: after the drain, with every
    // workspace closed, storage can no longer change.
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
    // The rows went in one transaction; a recount that cannot run is
    // answered as such, and a repeat answers `404 fixture_not_found`.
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
