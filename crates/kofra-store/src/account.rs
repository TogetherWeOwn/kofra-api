use std::cell::Cell;

use hmac::{Hmac, Mac};
use kofra_account::{
    model::{
        ChallengePurpose, ChallengeRecord, EmailToken, EventKind, EventNotice, FactorAdded,
        FactorCode, InviteRecord, MemberRecord, PasskeyRecord, PasskeyUse, Purpose, Role,
        SecurityEvent, SessionRecord, Stage, TotpRecord, UserRecord, WorkspaceRecord,
        WorkspaceState,
    },
    ports::{
        DeletePasskey, DeleteSession, EVENT_RETENTION_MS, InsertPasskey, InsertUser,
        InsertWorkspace, NOTICE_RETRY_MS, PortError, PortResult, RemovalNotice, RenamePasskey,
        ResetPassword, StepUp, Store, Throttle, UserSecuritySummary,
    },
    service::{PROVISION_RETRY_MAX_MS, PROVISION_RETRY_MS, retry_batch},
};
use sha2::Sha256;

use crate::{Db, DbError, Done, Row, Stmt, Value, params};

pub fn port_error(e: DbError) -> PortError {
    match e {
        DbError::Unavailable => PortError::Unavailable {
            retry_after: crate::RETRY_AFTER_SECS,
        },
        DbError::Constraint(_) | DbError::Other => PortError::Internal,
    }
}

fn decode(e: DbError) -> PortError {
    port_error(e)
}

const USER_COLS: &str =
    "id, email, email_key, name, password_hash, email_verified_at, epoch, created_at, updated_at";

const SESSION_COLS: &str = "id, user_id, epoch, token_hash, stage, level, step_at, created_at, \
     last_seen_at, expires_at, ip, country, user_agent";

const TOKEN_COLS: &str =
    "token_hash, purpose, user_id, email, epoch, created_at, expires_at, used_at";

const PASSKEY_COLS: &str = "id, user_id, credential_id, public_key, alg, sign_count, \
     backup_eligible, backed_up, name, created_at, last_used_at";

const WORKSPACE_COLS: &str = "w.id AS id, w.name AS name, w.tenant_id AS tenant_id, \
     w.state AS state, p.tried_at AS tried_at, w.created_at AS created_at";

const PROVISION_DUE: &str = "CASE WHEN p.tried_at IS NULL THEN w.created_at \
     ELSE p.tried_at + max(?3, min(max(p.tried_at - w.created_at, 0) / 2, ?4)) END";

const USER_AT_E: &str = "EXISTS (SELECT 1 FROM account_users WHERE id = ?1 AND epoch = ?2)";
const KEEP_AT_E: &str =
    "EXISTS (SELECT 1 FROM account_sessions WHERE id = ?3 AND user_id = ?1 AND epoch = ?2)";
const KEEP_MOVED: &str =
    "EXISTS (SELECT 1 FROM account_sessions WHERE id = ?3 AND user_id = ?1 AND epoch = -(?2 + 1))";
const KEEP_STAMP: &str = "UPDATE account_sessions SET epoch = ?2 + 1 WHERE id = ?3 AND user_id = ?1 AND epoch = -(?2 + 1)";
/// This batch set the password: the salt makes its hash ?6 unique.
const PASSWORD_SET: &str =
    "EXISTS (SELECT 1 FROM account_users WHERE id = ?1 AND epoch = ?2 + 1 AND password_hash = ?6)";
const HAS_PASSKEY: &str = "EXISTS (SELECT 1 FROM account_passkeys WHERE user_id = ?1)";
const HAS_TOTP: &str =
    "EXISTS (SELECT 1 FROM account_totp_credentials WHERE user_id = ?1 AND enabled = 1)";

fn user(r: &Row) -> Result<UserRecord, DbError> {
    Ok(UserRecord {
        id: r.text("id")?,
        email: r.text("email")?,
        email_key: r.text("email_key")?,
        name: r.text("name")?,
        password_hash: r.text("password_hash")?,
        email_verified_at: r.opt_u64("email_verified_at")?,
        epoch: r.u64("epoch")?,
        created_at: r.u64("created_at")?,
        updated_at: r.u64("updated_at")?,
    })
}

fn stage(s: &str) -> Result<Stage, DbError> {
    match s {
        "full" => Ok(Stage::Full),
        "second_step" => Ok(Stage::SecondStep),
        _ => Err(DbError::Other),
    }
}

fn session(r: &Row) -> Result<SessionRecord, DbError> {
    Ok(SessionRecord {
        id: r.text("id")?,
        user_id: r.text("user_id")?,
        epoch: r.u64("epoch")?,
        token_hash: r.hash("token_hash")?,
        stage: stage(&r.text("stage")?)?,
        level: u8::try_from(r.u64("level")?).map_err(|_| DbError::Other)?,
        step_at: r.u64("step_at")?,
        created_at: r.u64("created_at")?,
        last_seen_at: r.u64("last_seen_at")?,
        expires_at: r.u64("expires_at")?,
        ip: r.opt_text("ip")?,
        country: r.opt_text("country")?,
        user_agent: r.text("user_agent")?,
    })
}

fn purpose(s: &str) -> Result<Purpose, DbError> {
    Purpose::ALL
        .into_iter()
        .find(|p| p.as_str() == s)
        .ok_or(DbError::Other)
}

fn email_token(r: &Row) -> Result<EmailToken, DbError> {
    Ok(EmailToken {
        token_hash: r.hash("token_hash")?,
        purpose: purpose(&r.text("purpose")?)?,
        user_id: r.text("user_id")?,
        email: r.text("email")?,
        epoch: r.u64("epoch")?,
        created_at: r.u64("created_at")?,
        expires_at: r.u64("expires_at")?,
        used_at: r.opt_u64("used_at")?,
    })
}

fn totp(r: &Row) -> Result<TotpRecord, DbError> {
    Ok(TotpRecord {
        user_id: r.text("user_id")?,
        sealed: r.blob("sealed")?,
        enabled: r.bool("enabled")?,
        last_step: r.u64("last_step")?,
        created_at: r.u64("created_at")?,
    })
}

fn workspace_state(s: &str) -> Result<WorkspaceState, DbError> {
    match s {
        "setting_up" => Ok(WorkspaceState::SettingUp),
        "active" => Ok(WorkspaceState::Active),
        "closed" => Ok(WorkspaceState::Closed),
        _ => Err(DbError::Other),
    }
}

fn workspace(r: &Row) -> Result<WorkspaceRecord, DbError> {
    Ok(WorkspaceRecord {
        id: r.text("id")?,
        name: r.text("name")?,
        tenant_id: r.opt_text("tenant_id")?,
        state: workspace_state(&r.text("state")?)?,
        provision_tried_at: r.opt_u64("tried_at")?,
        created_at: r.u64("created_at")?,
    })
}

fn role(s: &str) -> Result<Role, DbError> {
    [
        Role::Owner,
        Role::Admin,
        Role::Billing,
        Role::Member,
        Role::Viewer,
    ]
    .into_iter()
    .find(|r| r.as_str() == s)
    .ok_or(DbError::Other)
}

fn member(r: &Row) -> Result<MemberRecord, DbError> {
    Ok(MemberRecord {
        workspace_id: r.text("m_workspace_id")?,
        user_id: r.text("m_user_id")?,
        role: role(&r.text("m_role")?)?,
        active: r.text("m_status")? == "active",
        created_at: r.u64("m_created_at")?,
    })
}

const EVENT_KINDS: [EventKind; 18] = [
    EventKind::SignIn,
    EventKind::SignInFailed,
    EventKind::SecondStepFailed,
    EventKind::Throttled,
    EventKind::PasswordChanged,
    EventKind::PasswordReset,
    EventKind::EmailChangeRequested,
    EventKind::EmailChanged,
    EventKind::EmailVerified,
    EventKind::TotpEnabled,
    EventKind::TotpDisabled,
    EventKind::RecoveryCodesCreated,
    EventKind::RecoveryCodeUsed,
    EventKind::SessionsRevoked,
    EventKind::SignedOut,
    EventKind::PasskeyAdded,
    EventKind::PasskeyRemoved,
    EventKind::PasskeyCounterRefused,
];

fn event_kind(r: &Row) -> Result<EventKind, DbError> {
    let kind = r.text("kind")?;
    EVENT_KINDS
        .into_iter()
        .find(|k| k.as_str() == kind)
        .ok_or(DbError::Other)
}

fn removal_notice(r: &Row) -> Result<RemovalNotice, DbError> {
    Ok(RemovalNotice {
        event_id: r.text("event_id")?,
        kind: event_kind(r)?,
        at: r.u64("at")?,
        last_factor: r.bool("last_factor")?,
        email: r.text("email")?,
        name: r.text("name")?,
    })
}

fn event_notice(r: &Row) -> Result<EventNotice, DbError> {
    Ok(EventNotice {
        event_id: r.text("event_id")?,
        kind: event_kind(r)?,
        at: r.u64("at")?,
        to: match r.opt_text("to_addr")? {
            Some(to) => to,
            None => r.text("email")?,
        },
        name: r.text("name")?,
        detail: r.opt_text("detail")?,
    })
}

fn event(r: &Row) -> Result<SecurityEvent, DbError> {
    Ok(SecurityEvent {
        id: r.text("id")?,
        user_id: r.text("user_id")?,
        kind: event_kind(r)?,
        at: r.u64("at")?,
        ip: r.opt_text("ip")?,
        country: r.opt_text("country")?,
        user_agent: r.text("user_agent")?,
    })
}

fn passkey(r: &Row) -> Result<PasskeyRecord, DbError> {
    Ok(PasskeyRecord {
        id: r.text("id")?,
        user_id: r.text("user_id")?,
        credential_id: r.blob("credential_id")?,
        public_key: r.blob("public_key")?,
        alg: r.i64("alg")?,
        sign_count: r.u32("sign_count")?,
        backup_eligible: r.bool("backup_eligible")?,
        backed_up: r.bool("backed_up")?,
        name: r.text("name")?,
        created_at: r.u64("created_at")?,
        last_used_at: r.opt_u64("last_used_at")?,
    })
}

fn challenge_purpose(s: &str) -> Result<ChallengePurpose, DbError> {
    [
        ChallengePurpose::Register,
        ChallengePurpose::Login,
        ChallengePurpose::Reauth,
    ]
    .into_iter()
    .find(|p| p.as_str() == s)
    .ok_or(DbError::Other)
}

fn challenge(r: &Row) -> Result<ChallengeRecord, DbError> {
    Ok(ChallengeRecord {
        id: r.text("id")?,
        purpose: challenge_purpose(&r.text("purpose")?)?,
        user_id: r.opt_text("user_id")?,
        challenge: r.hash("challenge")?,
        created_at: r.u64("created_at")?,
        expires_at: r.u64("expires_at")?,
    })
}

fn one<T>(done: &Done, f: impl Fn(&Row) -> Result<T, DbError>) -> PortResult<Option<T>> {
    done.rows.first().map(f).transpose().map_err(decode)
}

fn all<T>(done: &Done, f: impl Fn(&Row) -> Result<T, DbError>) -> PortResult<Vec<T>> {
    done.rows
        .iter()
        .map(f)
        .collect::<Result<_, _>>()
        .map_err(decode)
}

fn last(done: &[Done]) -> PortResult<&Done> {
    done.last().ok_or(PortError::Internal)
}

fn raised(done: &[Done]) -> PortResult<&Done> {
    done.len()
        .checked_sub(2)
        .and_then(|i| done.get(i))
        .ok_or(PortError::Internal)
}

/// The link ?3 of user ?1 at epoch ?2 can still be used at ?4.
fn live_link(purpose: Purpose) -> String {
    format!(
        "EXISTS (SELECT 1 FROM account_email_tokens WHERE token_hash = ?3 AND user_id = ?1 \
         AND epoch = ?2 AND purpose = '{}' AND used_at IS NULL AND expires_at > ?4)",
        purpose.as_str()
    )
}

/// Whether code ?5 of user ?1 is unspent, and the write that spends it at ?4.
fn code_sql(code: &FactorCode) -> (&'static str, &'static str) {
    match code {
        FactorCode::Totp { .. } => (
            "EXISTS (SELECT 1 FROM account_totp_credentials WHERE user_id = ?1 AND enabled = 1 AND last_step < ?5)",
            "UPDATE account_totp_credentials SET last_step = ?5 WHERE user_id = ?1 AND enabled = 1 AND last_step < ?5",
        ),
        FactorCode::Recovery { .. } => (
            "EXISTS (SELECT 1 FROM account_recovery_codes \
             WHERE user_id = ?1 AND code_hash = ?5 AND used_at IS NULL)",
            "UPDATE account_recovery_codes SET used_at = ?4 \
             WHERE user_id = ?1 AND code_hash = ?5 AND used_at IS NULL",
        ),
    }
}

fn code_value(code: &FactorCode) -> Value {
    match code {
        FactorCode::Totp { step } => (*step).into(),
        FactorCode::Recovery { hash } => hash.into(),
    }
}

/// The values of `TOKEN_COLS`.
fn token_values(t: &EmailToken) -> Vec<Value> {
    params![
        &t.token_hash,
        t.purpose.as_str(),
        &t.user_id,
        &t.email,
        t.epoch,
        t.created_at,
        t.expires_at,
        t.used_at
    ]
}

/// What a step spends: the parameters ?5 and ?10 on, whether they are unspent,
/// and the write that spends them at ?4.
struct Spend<'a> {
    what: Value,
    more: Vec<Value>,
    unspent: &'a str,
    write: &'a str,
}

/// The values of session `to` after the batch's own six parameters.
fn with_session(mut params: Vec<Value>, to: &SessionRecord) -> Vec<Value> {
    params.extend(params![
        &to.id,
        to.epoch,
        &to.token_hash,
        to.stage.as_str(),
        to.level,
        to.step_at,
        to.created_at,
        to.last_seen_at,
        to.expires_at,
        to.ip.as_deref(),
        to.country.as_deref(),
        &to.user_agent
    ]);
    params
}

/// Saves `to` as a new session of user ?1 at epoch ?2.
fn add_session(params: Vec<Value>, to: &SessionRecord, guard: &str) -> Stmt {
    Stmt::new(
        format!(
            "INSERT INTO account_sessions ({SESSION_COLS}) \
             SELECT ?7, ?1, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18 \
             WHERE {USER_AT_E} AND {guard}"
        ),
        with_session(params, to),
    )
}

/// Turns session ?3 of user ?1 at epoch ?2 into `to`.
fn replace_session(params: Vec<Value>, to: &SessionRecord, guard: &str) -> Stmt {
    Stmt::new(
        format!(
            "UPDATE account_sessions SET id = ?7, epoch = ?8, token_hash = ?9, stage = ?10, \
             level = ?11, step_at = ?12, created_at = ?13, \
             last_seen_at = max(last_seen_at, ?14), expires_at = ?15, ip = ?16, country = ?17, \
             user_agent = ?18 WHERE id = ?3 AND user_id = ?1 AND epoch = ?2 AND {guard}"
        ),
        with_session(params, to),
    )
}

fn value_rows(first: usize, n: usize) -> String {
    (first..first + n)
        .map(|i| format!("(?{i})"))
        .collect::<Vec<_>>()
        .join(", ")
}

/// Whether the insert of `save_first_codes`, which runs right before the epoch
/// raise and the stamp, wrote every one of `codes`.
fn saved_first_codes(done: &[Done], codes: &[[u8; 32]]) -> bool {
    let insert = done.iter().rev().nth(2);
    !codes.is_empty() && insert.is_some_and(|d| d.changes == codes.len() as u64)
}

/// Stores `event` in the batch of its change, if `saved` holds there. `own` are
/// the batch's own parameters, of which ?1 is the user.
fn log_change(mut own: Vec<Value>, saved: &str, event: &SecurityEvent) -> Stmt {
    let [id, kind, at, ip, country, agent] = std::array::from_fn(|i| own.len() + 1 + i);
    own.extend(params![
        &event.id,
        event.kind.as_str(),
        event.at,
        event.ip.as_deref(),
        event.country.as_deref(),
        &event.user_agent
    ]);
    Stmt::new(
        format!(
            "INSERT INTO account_security_events (id, user_id, kind, at, ip, country, user_agent) \
             SELECT ?{id}, ?1, ?{kind}, ?{at}, ?{ip}, ?{country}, ?{agent} WHERE {saved}"
        ),
        own,
    )
}

/// Stores `event` as `log_change` does, and its pending notice to `to` or else
/// to the user's address. The notice of a used recovery code tells how many are
/// left after this batch spent it, any other tells `detail`.
fn record(
    own: Vec<Value>,
    saved: &str,
    event: &SecurityEvent,
    to: Option<&str>,
    detail: Option<&str>,
) -> [Stmt; 2] {
    let first = own.len() + 1;
    let told = if event.kind == EventKind::RecoveryCodeUsed {
        "(SELECT CAST(count(*) AS TEXT) FROM account_recovery_codes \
         WHERE user_id = ?1 AND used_at IS NULL)"
            .to_owned()
    } else {
        format!("?{}", first + 2)
    };
    let mut notice = own.clone();
    notice.extend(params![&event.id, to, detail]);
    [
        log_change(own, saved, event),
        Stmt::new(
            format!(
                "INSERT INTO account_event_notices (event_id, to_addr, detail) \
                 SELECT ?{first}, ?{}, {told} WHERE {saved}",
                first + 1
            ),
            notice,
        ),
    ]
}

/// Saves a user's first recovery codes, and `created` with them, in the batch
/// that adds a second factor, after the batch marked the keep session. An unused
/// code keeps the old set.
fn save_first_codes(
    expected_epoch: u64,
    keep: &str,
    hashes: &[[u8; 32]],
    created: &SecurityEvent,
) -> Vec<Stmt> {
    if hashes.is_empty() {
        return Vec::new();
    }
    let allowed = format!(
        "{KEEP_MOVED} AND {USER_AT_E} AND NOT EXISTS (SELECT 1 FROM account_recovery_codes \
         WHERE user_id = ?1 AND used_at IS NULL)"
    );
    let own = params![&created.user_id, expected_epoch, keep, created.at];
    let mut p = own.clone();
    p.extend(hashes.iter().map(Value::from));
    vec![
        log_change(own, &allowed, created),
        Stmt::new(
            format!("DELETE FROM account_recovery_codes WHERE user_id = ?1 AND {allowed}"),
            p.clone(),
        ),
        // SQLite runs an INSERT whose SELECT reads the target table through
        // a temporary copy, so the "no unused code" guard is evaluated once,
        // before any row is inserted (the test checks all rows land).
        Stmt::new(
            format!(
                "INSERT INTO account_recovery_codes (user_id, code_hash, created_at) \
                 SELECT ?1, v.column1, ?4 FROM (VALUES {}) AS v WHERE {allowed}",
                value_rows(5, hashes.len())
            ),
            p,
        ),
    ]
}

/// Ends the user's other sessions, voids their links and stores `removed` and
/// its pending notice in the batch that removes a second factor, after it
/// marked the keep session and deleted the factor.
fn finish_removal(expected_epoch: u64, keep: &str, removed: &SecurityEvent) -> [Stmt; 4] {
    let allowed = format!("{KEEP_MOVED} AND {USER_AT_E}");
    [
        format!("DELETE FROM account_sessions WHERE id <> ?3 AND user_id = ?1 AND {allowed}"),
        format!(
            "UPDATE account_email_tokens SET used_at = ?4 \
             WHERE user_id = ?1 AND used_at IS NULL AND {allowed}"
        ),
        format!(
            "INSERT INTO account_security_events \
             (id, user_id, kind, at, ip, country, user_agent) \
             SELECT ?5, ?1, ?6, ?4, ?7, ?8, ?9 WHERE {allowed}"
        ),
        format!(
            "INSERT INTO account_notices (event_id, last_factor) \
             SELECT ?5, NOT {HAS_PASSKEY} AND NOT {HAS_TOTP} WHERE {allowed}"
        ),
    ]
    .map(|sql| {
        Stmt::new(
            sql,
            params![
                &removed.user_id,
                expected_epoch,
                keep,
                removed.at,
                &removed.id,
                removed.kind.as_str(),
                removed.ip.as_deref(),
                removed.country.as_deref(),
                &removed.user_agent
            ],
        )
    })
}

pub struct SqlStore<D> {
    db: D,
}

impl<D: Db> SqlStore<D> {
    pub fn new(db: D) -> Self {
        Self { db }
    }

    pub fn db(&self) -> &D {
        &self.db
    }

    async fn run(&self, sql: &str, params: Vec<Value>) -> PortResult<Done> {
        self.db
            .run(&Stmt::new(sql, params))
            .await
            .map_err(port_error)
    }

    async fn batch(&self, stmts: &[Stmt]) -> PortResult<Vec<Done>> {
        self.db.batch(stmts).await.map_err(port_error)
    }

    /// Saves `to`, in place of session `from` or as a new one, stores `receipt`
    /// and spends `spend`, which `used` records, in one transaction.
    async fn save_step(
        &self,
        from: Option<&SessionRecord>,
        to: &SessionRecord,
        spend: Spend<'_>,
        used: Option<&SecurityEvent>,
        receipt: &ChallengeRecord,
    ) -> PortResult<StepUp> {
        let Spend {
            what,
            more,
            unspent,
            write,
        } = spend;
        let before = from.unwrap_or(to);
        let own = params![
            &before.user_id,
            before.epoch,
            &before.id,
            receipt.created_at,
            what,
            &receipt.id
        ];
        let mut all = own.clone();
        all.extend(params![
            receipt.purpose.as_str(),
            &receipt.challenge,
            receipt.expires_at
        ]);
        all.extend(more);
        let allowed = "EXISTS (SELECT 1 FROM account_challenges WHERE id = ?6)";
        let (still_there, session) = match from {
            Some(_) => (KEEP_AT_E, replace_session(own.clone(), to, allowed)),
            None => (USER_AT_E, add_session(own.clone(), to, allowed)),
        };
        let saved = format!("{USER_AT_E} AND {allowed}");
        let mut stmts = vec![
            Stmt::new(
                format!(
                    "INSERT INTO account_challenges \
                     (id, purpose, user_id, challenge, created_at, expires_at) \
                     SELECT ?6, ?7, ?1, ?8, ?4, ?9 \
                     WHERE {USER_AT_E} AND {still_there} AND {unspent}"
                ),
                all.clone(),
            ),
            session,
            Stmt::new(format!("{write} AND {saved}"), all.clone()),
        ];
        stmts.extend(
            used.into_iter()
                .flat_map(|used| record(own.clone(), &saved, used, None, None)),
        );
        stmts.push(Stmt::new(format!("SELECT {unspent} AS unspent"), all));
        let done = self.batch(&stmts).await?;
        if done.first().is_some_and(|d| d.changes == 1) {
            return Ok(StepUp::Done);
        }
        let unspent = one(last(&done)?, |r| r.bool("unspent"))?.unwrap_or(false);
        Ok(if unspent {
            StepUp::SessionEnded
        } else {
            StepUp::CodeRefused
        })
    }

    /// Claims the due notices of `table` and reads their `columns`, event and
    /// user.
    async fn claim(
        &self,
        table: &str,
        columns: &str,
        only: Option<&str>,
        now_ms: u64,
        limit: usize,
    ) -> PortResult<Done> {
        let of_event = "FROM account_security_events e JOIN account_users u ON u.id = e.user_id \
             WHERE e.id = event_id";
        self.run(
            &format!(
                "UPDATE {table} SET last_try_at = ?1 WHERE event_id IN (\
                         SELECT n.event_id FROM {table} n \
                         JOIN account_security_events e ON e.id = n.event_id \
                         WHERE n.last_try_at + max(?2, n.last_try_at - e.at) <= ?1 \
                         AND e.at >= ?5 AND (?4 IS NULL OR n.event_id = ?4) \
                         ORDER BY n.last_try_at LIMIT ?3) \
                     RETURNING event_id, {columns}, (SELECT e.kind {of_event}) AS kind, \
                         (SELECT e.at {of_event}) AS at, \
                         (SELECT u.email {of_event}) AS email, (SELECT u.name {of_event}) AS name"
            ),
            params![
                now_ms,
                NOTICE_RETRY_MS,
                u64::try_from(limit).unwrap_or(u64::MAX),
                only,
                now_ms.saturating_sub(EVENT_RETENTION_MS)
            ],
        )
        .await
    }

    pub async fn insert_invite(&self, invite: &InviteRecord) -> PortResult<()> {
        self.run(
            "INSERT INTO account_invites (id, token_hash, email_key, created_at, expires_at, used_at) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                &invite.id,
                &invite.token_hash,
                &invite.email_key,
                invite.created_at,
                invite.expires_at,
                invite.used_at
            ],
        )
        .await
        .map(drop)
    }
}

impl<D: Db> Store for SqlStore<D> {
    async fn user(&self, id: &str) -> PortResult<Option<UserRecord>> {
        let d = self
            .run(
                &format!("SELECT {USER_COLS} FROM account_users WHERE id = ?1"),
                params![id],
            )
            .await?;
        one(&d, user)
    }

    async fn user_by_email(&self, email_key: &str) -> PortResult<Option<UserRecord>> {
        let d = self
            .run(
                &format!("SELECT {USER_COLS} FROM account_users WHERE email_key = ?1"),
                params![email_key],
            )
            .await?;
        one(&d, user)
    }

    async fn insert_user(
        &self,
        u: &UserRecord,
        invite: Option<&[u8; 32]>,
        link: Option<&EmailToken>,
        now_ms: u64,
        legal_version: Option<&str>,
    ) -> PortResult<InsertUser> {
        let mut p: Vec<Value> = params![
            &u.id,
            &u.email,
            &u.email_key,
            &u.name,
            &u.password_hash,
            u.email_verified_at,
            u.epoch,
            u.created_at,
            u.updated_at
        ];
        let (extra_column, extra_value) = if let Some(version) = legal_version {
            p.push(version.into());
            (", legal_version", ", ?10")
        } else {
            ("", "")
        };
        let mut insert = format!(
            "INSERT INTO account_users ({USER_COLS}{extra_column}) \
             SELECT ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9{extra_value} \
             WHERE NOT EXISTS (SELECT 1 FROM account_users WHERE email_key = ?3)"
        );
        let mut stmts = Vec::with_capacity(4);
        if let Some(hash) = invite {
            let token_param = p.len() + 1;
            let expiry_param = token_param + 1;
            p.push(hash.into());
            p.push(now_ms.into());
            insert.push_str(&format!(
                " AND EXISTS (SELECT 1 FROM account_invites WHERE token_hash = ?{token_param} \
                 AND used_at IS NULL AND expires_at > ?{expiry_param})"
            ));
            stmts.push(Stmt::new(
                "UPDATE account_invites SET used_at = ?2 \
                 WHERE token_hash = ?1 AND used_at IS NULL \
                 AND EXISTS (SELECT 1 FROM account_users WHERE id = ?3 AND password_hash = ?4)",
                params![hash, now_ms, &u.id, &u.password_hash],
            ));
        }
        stmts.push(Stmt::new(
            "UPDATE account_invites SET used_at = ?2 \
             WHERE email_key = ?1 AND used_at IS NULL \
             AND EXISTS (SELECT 1 FROM account_users WHERE id = ?3 AND password_hash = ?4)",
            params![&u.email_key, now_ms, &u.id, &u.password_hash],
        ));
        if let Some(link) = link {
            let mut p = token_values(link);
            p.push((&u.password_hash).into());
            stmts.push(Stmt::new(
                format!(
                    "INSERT INTO account_email_tokens ({TOKEN_COLS}) \
                     SELECT ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8 WHERE EXISTS \
                     (SELECT 1 FROM account_users WHERE id = ?3 AND password_hash = ?9)"
                ),
                p,
            ));
        }
        stmts.push(Stmt::new(
            "SELECT EXISTS (SELECT 1 FROM account_users WHERE email_key = ?1) AS taken",
            params![&u.email_key],
        ));
        stmts.insert(0, Stmt::new(insert, p));
        let done = self.batch(&stmts).await?;
        if done.first().is_some_and(|d| d.changes == 1) {
            return Ok(InsertUser::Created);
        }
        let taken = one(last(&done)?, |r| r.bool("taken"))?.unwrap_or(false);
        Ok(if taken {
            InsertUser::AddressTaken
        } else {
            InsertUser::InviteUnusable
        })
    }

    async fn set_name(
        &self,
        user_id: &str,
        name: &str,
        expected_epoch: u64,
        keep: &str,
        now_ms: u64,
    ) -> PortResult<bool> {
        let d = self
            .run(
                &format!(
                    "UPDATE account_users SET name = ?4, updated_at = ?5 \
                     WHERE id = ?1 AND epoch = ?2 AND {KEEP_AT_E}"
                ),
                params![user_id, expected_epoch, keep, name, now_ms],
            )
            .await?;
        Ok(d.changes == 1)
    }

    async fn change_password(
        &self,
        from: &SessionRecord,
        to: &SessionRecord,
        hash: &str,
        changed: &SecurityEvent,
    ) -> PortResult<bool> {
        let p = || {
            params![
                &from.user_id,
                from.epoch,
                &from.id,
                changed.at,
                None::<u64>,
                hash
            ]
        };
        let [log, notice] = record(p(), PASSWORD_SET, changed, None, None);
        let done = self
            .batch(&[
                Stmt::new(
                    format!(
                        "UPDATE account_users SET password_hash = ?6, epoch = epoch + 1, \
                         updated_at = ?4 WHERE id = ?1 AND epoch = ?2 AND {KEEP_AT_E}"
                    ),
                    p(),
                ),
                Stmt::new(
                    format!(
                        "DELETE FROM account_sessions WHERE user_id = ?1 AND id <> ?3 \
                         AND {PASSWORD_SET}"
                    ),
                    p(),
                ),
                replace_session(p(), to, PASSWORD_SET),
                Stmt::new(
                    format!(
                        "UPDATE account_email_tokens SET used_at = ?4 \
                         WHERE user_id = ?1 AND used_at IS NULL AND {PASSWORD_SET}"
                    ),
                    p(),
                ),
                log,
                notice,
            ])
            .await?;
        Ok(done.first().is_some_and(|d| d.changes == 1))
    }

    async fn reset_password(
        &self,
        link: &EmailToken,
        code: Option<&FactorCode>,
        used: Option<&SecurityEvent>,
        hash: &str,
        reset: &SecurityEvent,
    ) -> PortResult<ResetPassword> {
        let p = || {
            params![
                &link.user_id,
                link.epoch,
                &link.token_hash,
                reset.at,
                code.map(code_value),
                hash
            ]
        };
        let live = live_link(Purpose::Reset);
        let (unspent, spend) = code.map_or(("1", None), |c| {
            let (unspent, spend) = code_sql(c);
            (unspent, Some(spend))
        });
        let mut stmts = vec![
            Stmt::new(
                format!(
                    "UPDATE account_users SET password_hash = ?6, \
                     email_verified_at = coalesce(email_verified_at, ?4), epoch = epoch + 1, \
                     updated_at = ?4 WHERE id = ?1 AND epoch = ?2 AND {live} AND {unspent}"
                ),
                p(),
            ),
            Stmt::new(
                format!("DELETE FROM account_sessions WHERE user_id = ?1 AND {PASSWORD_SET}"),
                p(),
            ),
        ];
        stmts.extend(spend.map(|s| Stmt::new(format!("{s} AND {PASSWORD_SET}"), p())));
        stmts.extend(
            used.into_iter()
                .chain([reset])
                .flat_map(|event| record(p(), PASSWORD_SET, event, None, None)),
        );
        stmts.push(Stmt::new(
            format!(
                "UPDATE account_email_tokens SET used_at = ?4 \
                 WHERE user_id = ?1 AND used_at IS NULL \
                 AND ({PASSWORD_SET} OR (token_hash = ?3 AND {USER_AT_E} AND {live}))"
            ),
            p(),
        ));
        let done = self.batch(&stmts).await?;
        Ok(if done.first().is_some_and(|d| d.changes == 1) {
            ResetPassword::Saved
        } else if last(&done)?.changes == 1 {
            ResetPassword::CodeRefused
        } else {
            ResetPassword::LinkUnusable
        })
    }

    async fn bump_epoch(
        &self,
        user_id: &str,
        expected_epoch: u64,
        keep: Option<&str>,
        now_ms: u64,
    ) -> PortResult<Option<u64>> {
        let Some(keep) = keep else {
            let d = self
                .run(
                    "UPDATE account_users SET epoch = epoch + 1, updated_at = ?3 \
                     WHERE id = ?1 AND epoch = ?2 RETURNING epoch",
                    params![user_id, expected_epoch, now_ms],
                )
                .await?;
            return one(&d, |r| r.u64("epoch"));
        };
        let p = || params![user_id, expected_epoch, keep, now_ms];
        let done = self
            .batch(&[
                Stmt::new(
                    format!(
                        "UPDATE account_sessions SET epoch = -(?2 + 1) \
                         WHERE id = ?3 AND user_id = ?1 AND epoch = ?2 AND {USER_AT_E}"
                    ),
                    p(),
                ),
                Stmt::new(
                    format!(
                        "UPDATE account_users SET epoch = epoch + 1, updated_at = ?4 \
                         WHERE id = ?1 AND epoch = ?2 AND {KEEP_MOVED} RETURNING epoch"
                    ),
                    p(),
                ),
                Stmt::new(KEEP_STAMP, p()),
            ])
            .await?;
        one(raised(&done)?, |r| r.u64("epoch"))
    }

    async fn confirm_email(&self, link: &EmailToken, now_ms: u64) -> PortResult<bool> {
        let p = || params![&link.user_id, link.epoch, &link.token_hash, now_ms];
        let unconfirmed = format!(
            "EXISTS (SELECT 1 FROM account_users WHERE id = ?1 AND epoch = ?2 \
             AND email_verified_at IS NULL) AND {}",
            live_link(Purpose::Verify)
        );
        let done = self
            .batch(&[
                Stmt::new(
                    format!("DELETE FROM account_sessions WHERE user_id = ?1 AND {unconfirmed}"),
                    p(),
                ),
                Stmt::new(
                    format!(
                        "UPDATE account_users SET email_verified_at = ?4, epoch = epoch + 1, \
                         updated_at = ?4 WHERE id = ?1 AND {unconfirmed} RETURNING epoch"
                    ),
                    p(),
                ),
                Stmt::new(
                    format!(
                        "UPDATE account_email_tokens SET used_at = ?4 \
                         WHERE user_id = ?1 AND purpose = '{}' AND used_at IS NULL \
                         AND EXISTS (SELECT 1 FROM account_users WHERE id = ?1 \
                                     AND epoch = ?2 + 1 AND email_verified_at = ?4)",
                        Purpose::Verify.as_str()
                    ),
                    p(),
                ),
            ])
            .await?;
        Ok(raised(&done)?.rows.len() == 1)
    }

    async fn change_email(
        &self,
        link: &EmailToken,
        old: &str,
        display: &str,
        key: &str,
        changed: &SecurityEvent,
    ) -> PortResult<bool> {
        let p = || {
            params![
                &link.user_id,
                link.epoch,
                &link.token_hash,
                changed.at,
                key,
                display
            ]
        };
        let live = live_link(Purpose::EmailChange);
        let saved = format!(
            "{live} AND EXISTS (SELECT 1 FROM account_users \
                                WHERE id = ?1 AND epoch = ?2 AND email_key = ?5)"
        );
        let [log, notice] = record(p(), &saved, changed, Some(old), Some(display));
        let done = self
            .batch(&[
                Stmt::new(
                    format!(
                        "UPDATE account_users SET email = ?6, email_key = ?5, \
                         email_verified_at = ?4, updated_at = ?4 \
                         WHERE id = ?1 AND epoch = ?2 AND {live} \
                         AND NOT EXISTS (SELECT 1 FROM account_users \
                                         WHERE email_key = ?5 AND id <> ?1)"
                    ),
                    p(),
                ),
                log,
                notice,
                Stmt::new(
                    format!(
                        "UPDATE account_email_tokens SET used_at = ?4 \
                         WHERE user_id = ?1 AND used_at IS NULL AND {saved}"
                    ),
                    p(),
                ),
            ])
            .await?;
        Ok(done.first().is_some_and(|d| d.changes == 1))
    }

    async fn insert_session(&self, s: &SessionRecord) -> PortResult<bool> {
        let d = self
            .run(
                &format!(
                    "INSERT INTO account_sessions ({SESSION_COLS}) \
                     SELECT ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13 \
                     WHERE EXISTS (SELECT 1 FROM account_users WHERE id = ?2 AND epoch = ?3)"
                ),
                params![
                    &s.id,
                    &s.user_id,
                    s.epoch,
                    &s.token_hash,
                    s.stage.as_str(),
                    s.level,
                    s.step_at,
                    s.created_at,
                    s.last_seen_at,
                    s.expires_at,
                    s.ip.as_deref(),
                    s.country.as_deref(),
                    &s.user_agent
                ],
            )
            .await?;
        Ok(d.changes == 1)
    }

    async fn session_by_hash(&self, hash: &[u8; 32]) -> PortResult<Option<SessionRecord>> {
        let d = self
            .run(
                &format!("SELECT {SESSION_COLS} FROM account_sessions WHERE token_hash = ?1"),
                params![hash],
            )
            .await?;
        one(&d, session)
    }

    async fn update_session(&self, s: &SessionRecord) -> PortResult<bool> {
        let d = self
            .run(
                "UPDATE account_sessions SET last_seen_at = max(last_seen_at, ?3), step_at = ?4, \
                 level = ?5 WHERE id = ?1 AND epoch = ?2 \
                 AND EXISTS (SELECT 1 FROM account_users \
                             WHERE id = account_sessions.user_id AND epoch = ?2)",
                params![&s.id, s.epoch, s.last_seen_at, s.step_at, s.level],
            )
            .await?;
        Ok(d.changes == 1)
    }

    async fn step_up(
        &self,
        from: &SessionRecord,
        to: &SessionRecord,
        code: &FactorCode,
        used: Option<&SecurityEvent>,
        receipt: &ChallengeRecord,
    ) -> PortResult<StepUp> {
        let (unspent, write) = code_sql(code);
        let spend = Spend {
            what: code_value(code),
            more: Vec::new(),
            unspent,
            write,
        };
        self.save_step(Some(from), to, spend, used, receipt).await
    }

    async fn step_up_with_passkey(
        &self,
        from: Option<&SessionRecord>,
        to: &SessionRecord,
        used: &PasskeyUse,
        receipt: &ChallengeRecord,
    ) -> PortResult<StepUp> {
        let spend = Spend {
            what: (&used.id).into(),
            more: params![used.expected_count, used.sign_count, used.backed_up],
            unspent: "EXISTS (SELECT 1 FROM account_passkeys \
                      WHERE user_id = ?1 AND id = ?5 AND sign_count = ?10)",
            write: "UPDATE account_passkeys SET sign_count = ?11, backed_up = ?12, \
                    last_used_at = ?4 WHERE user_id = ?1 AND id = ?5 AND sign_count = ?10",
        };
        self.save_step(from, to, spend, None, receipt).await
    }

    async fn touch_session(&self, id: &str, epoch: u64, last_seen_at: u64) -> PortResult<bool> {
        let d = self
            .run(
                "UPDATE account_sessions SET last_seen_at = max(last_seen_at, ?3) \
                 WHERE id = ?1 AND epoch = ?2 \
                 AND EXISTS (SELECT 1 FROM account_users \
                             WHERE id = account_sessions.user_id AND epoch = ?2)",
                params![id, epoch, last_seen_at],
            )
            .await?;
        Ok(d.changes == 1)
    }

    async fn check_session(
        &self,
        user_id: &str,
        keep: &str,
        expected_epoch: u64,
    ) -> PortResult<bool> {
        let d = self
            .run(
                &format!(
                    "SELECT 1 AS ok FROM account_users WHERE id = ?1 AND epoch = ?2 AND {KEEP_AT_E}"
                ),
                params![user_id, expected_epoch, keep],
            )
            .await?;
        Ok(!d.rows.is_empty())
    }

    async fn delete_session(
        &self,
        user_id: &str,
        id: &str,
        caller: Option<(&str, u64)>,
    ) -> PortResult<DeleteSession> {
        let Some((keep, expected_epoch)) = caller else {
            let d = self
                .run(
                    "DELETE FROM account_sessions WHERE user_id = ?1 AND id = ?2",
                    params![user_id, id],
                )
                .await?;
            return Ok(if d.changes == 1 {
                DeleteSession::Deleted
            } else {
                DeleteSession::NotFound
            });
        };
        let done = self
            .batch(&[
                Stmt::new(
                    format!(
                        "DELETE FROM account_sessions WHERE user_id = ?1 AND id = ?4 \
                         AND {USER_AT_E} AND {KEEP_AT_E}"
                    ),
                    params![user_id, expected_epoch, keep, id],
                ),
                Stmt::new(
                    format!(
                        "SELECT 1 AS ok FROM account_users WHERE id = ?1 AND epoch = ?2 AND {KEEP_AT_E}"
                    ),
                    params![user_id, expected_epoch, keep],
                ),
            ])
            .await?;
        if done.first().is_some_and(|d| d.changes == 1) {
            return Ok(DeleteSession::Deleted);
        }
        Ok(if last(&done)?.rows.is_empty() {
            DeleteSession::Stale
        } else {
            DeleteSession::NotFound
        })
    }

    async fn delete_sessions(
        &self,
        user_id: &str,
        keep: Option<&str>,
        expected_epoch: Option<u64>,
    ) -> PortResult<Option<u32>> {
        let (Some(keep_id), Some(epoch)) = (keep, expected_epoch) else {
            let d = self
                .run(
                    "DELETE FROM account_sessions WHERE user_id = ?1 AND (?2 IS NULL OR id <> ?2)",
                    params![user_id, keep],
                )
                .await?;
            return Ok(Some(u32::try_from(d.changes).unwrap_or(u32::MAX)));
        };
        let done = self
            .batch(&[
                Stmt::new(
                    format!(
                        "DELETE FROM account_sessions WHERE user_id = ?1 AND id <> ?3 \
                         AND {USER_AT_E} AND {KEEP_AT_E}"
                    ),
                    params![user_id, epoch, keep_id],
                ),
                Stmt::new(
                    format!(
                        "SELECT 1 AS ok FROM account_users WHERE id = ?1 AND epoch = ?2 AND {KEEP_AT_E}"
                    ),
                    params![user_id, epoch, keep_id],
                ),
            ])
            .await?;
        if last(&done)?.rows.is_empty() {
            return Ok(None);
        }
        let changes = done.first().map_or(0, |d| d.changes);
        Ok(Some(u32::try_from(changes).unwrap_or(u32::MAX)))
    }

    async fn sessions(&self, user_id: &str, now_ms: u64) -> PortResult<Vec<SessionRecord>> {
        let d = self
            .run(
                &format!(
                    "SELECT {SESSION_COLS} FROM account_sessions \
                     WHERE user_id = ?1 AND expires_at > ?2 ORDER BY created_at DESC, id DESC"
                ),
                params![user_id, now_ms],
            )
            .await?;
        all(&d, session)
    }

    async fn insert_email_token(
        &self,
        t: &EmailToken,
        session: Option<(&str, u64)>,
    ) -> PortResult<bool> {
        let mut p = token_values(t);
        let d = if let Some((keep, expected_epoch)) = session {
            p.push(keep.into());
            p.push(expected_epoch.into());
            self.run(
                &format!(
                    "INSERT INTO account_email_tokens ({TOKEN_COLS}) \
                     SELECT ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8 \
                     WHERE EXISTS (SELECT 1 FROM account_users WHERE id = ?3 AND epoch = ?10) \
                       AND EXISTS (SELECT 1 FROM account_sessions \
                                   WHERE id = ?9 AND user_id = ?3 AND epoch = ?10)"
                ),
                p,
            )
            .await?
        } else {
            self.run(
                &format!(
                    "INSERT INTO account_email_tokens ({TOKEN_COLS}) \
                     SELECT ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8 \
                     WHERE EXISTS (SELECT 1 FROM account_users WHERE id = ?3 AND epoch = ?5)"
                ),
                p,
            )
            .await?
        };
        Ok(d.changes == 1)
    }

    async fn email_token(
        &self,
        hash: &[u8; 32],
        purpose: Purpose,
        now_ms: u64,
    ) -> PortResult<Option<EmailToken>> {
        let d = self
            .run(
                &format!(
                    "SELECT {TOKEN_COLS} FROM account_email_tokens WHERE token_hash = ?1 \
                     AND purpose = ?2 AND used_at IS NULL AND expires_at > ?3"
                ),
                params![hash, purpose.as_str(), now_ms],
            )
            .await?;
        one(&d, email_token)
    }

    async fn take_email_token(
        &self,
        hash: &[u8; 32],
        purpose: Purpose,
        now_ms: u64,
    ) -> PortResult<Option<EmailToken>> {
        let d = self
            .run(
                &format!(
                    "UPDATE account_email_tokens SET used_at = ?3 WHERE token_hash = ?1 \
                     AND purpose = ?2 AND used_at IS NULL AND expires_at > ?3 \
                     AND epoch = (SELECT u.epoch FROM account_users u \
                                  WHERE u.id = account_email_tokens.user_id) \
                     RETURNING {TOKEN_COLS}"
                ),
                params![hash, purpose.as_str(), now_ms],
            )
            .await?;
        one(&d, email_token)
    }

    async fn invite(&self, hash: &[u8; 32]) -> PortResult<Option<InviteRecord>> {
        let d = self
            .run(
                "SELECT id, token_hash, email_key, created_at, expires_at, used_at \
                 FROM account_invites WHERE token_hash = ?1",
                params![hash],
            )
            .await?;
        one(&d, |r| {
            Ok(InviteRecord {
                id: r.text("id")?,
                token_hash: r.hash("token_hash")?,
                email_key: r.text("email_key")?,
                created_at: r.u64("created_at")?,
                expires_at: r.u64("expires_at")?,
                used_at: r.opt_u64("used_at")?,
            })
        })
    }

    async fn totp(&self, user_id: &str) -> PortResult<Option<TotpRecord>> {
        let d = self
            .run(
                "SELECT user_id, sealed, enabled, last_step, created_at \
                 FROM account_totp_credentials WHERE user_id = ?1",
                params![user_id],
            )
            .await?;
        one(&d, totp)
    }

    async fn begin_totp(
        &self,
        record: &TotpRecord,
        expected_epoch: u64,
        keep: &str,
    ) -> PortResult<bool> {
        let d = self
            .run(
                &format!(
                    "INSERT INTO account_totp_credentials (user_id, sealed, enabled, last_step, created_at) \
                     SELECT ?1, ?4, 0, 0, ?5 FROM account_users \
                     WHERE account_users.id = ?1 AND account_users.epoch = ?2 AND {KEEP_AT_E} \
                     ON CONFLICT (user_id) DO UPDATE SET sealed = excluded.sealed, enabled = 0, \
                     last_step = 0, created_at = excluded.created_at \
                     WHERE account_totp_credentials.enabled = 0"
                ),
                params![
                    &record.user_id,
                    expected_epoch,
                    keep,
                    record.sealed.as_slice(),
                    record.created_at
                ],
            )
            .await?;
        Ok(d.changes == 1)
    }

    async fn enable_totp(
        &self,
        pending: &TotpRecord,
        step: u64,
        first_codes: &[[u8; 32]],
        expected_epoch: u64,
        keep: &str,
        added: &FactorAdded,
    ) -> PortResult<Option<(u64, bool)>> {
        let p = || {
            params![
                &pending.user_id,
                expected_epoch,
                keep,
                added.factor.at,
                pending.sealed.as_slice(),
                step
            ]
        };
        let marked = format!("{KEEP_MOVED} AND {USER_AT_E}");
        let is_pending = "EXISTS (SELECT 1 FROM account_totp_credentials \
                          WHERE user_id = ?1 AND enabled = 0 AND sealed = ?5)";
        let mut stmts = vec![
            Stmt::new(
                format!(
                    "UPDATE account_sessions SET epoch = -(?2 + 1), level = 2 \
                     WHERE id = ?3 AND user_id = ?1 AND epoch = ?2 AND {USER_AT_E} \
                     AND {is_pending}"
                ),
                p(),
            ),
            Stmt::new(
                format!(
                    "UPDATE account_totp_credentials SET enabled = 1, last_step = ?6 \
                     WHERE user_id = ?1 AND enabled = 0 AND sealed = ?5 AND {marked}"
                ),
                p(),
            ),
        ];
        stmts.extend(record(p(), &marked, &added.factor, None, None));
        stmts.extend(save_first_codes(
            expected_epoch,
            keep,
            first_codes,
            &added.codes,
        ));
        stmts.extend([
            Stmt::new(
                format!(
                    "UPDATE account_users SET epoch = epoch + 1, updated_at = ?4 \
                     WHERE id = ?1 AND epoch = ?2 AND {KEEP_MOVED} \
                     AND EXISTS (SELECT 1 FROM account_totp_credentials \
                                 WHERE user_id = ?1 AND enabled = 1 AND sealed = ?5) \
                     RETURNING epoch"
                ),
                p(),
            ),
            Stmt::new(KEEP_STAMP, p()),
        ]);
        let done = self.batch(&stmts).await?;
        let epoch = one(raised(&done)?, |r| r.u64("epoch"))?;
        Ok(epoch.map(|epoch| (epoch, saved_first_codes(&done, first_codes))))
    }

    async fn disable_totp(
        &self,
        expected_epoch: u64,
        keep: &str,
        removed: &SecurityEvent,
    ) -> PortResult<Option<(u64, bool)>> {
        let p = || params![&removed.user_id, expected_epoch, keep, removed.at];
        let [sessions, links, record, notice] = finish_removal(expected_epoch, keep, removed);
        let done = self
            .batch(&[
                Stmt::new(
                    format!(
                        "UPDATE account_sessions SET epoch = -(?2 + 1) \
                         WHERE id = ?3 AND user_id = ?1 AND epoch = ?2 AND {USER_AT_E} \
                         AND EXISTS (SELECT 1 FROM account_totp_credentials \
                                     WHERE user_id = ?1 AND enabled = 1)"
                    ),
                    p(),
                ),
                Stmt::new(
                    format!(
                        "DELETE FROM account_totp_credentials \
                         WHERE user_id = ?1 AND enabled = 1 AND {KEEP_MOVED} AND {USER_AT_E}"
                    ),
                    p(),
                ),
                Stmt::new(
                    format!(
                        "DELETE FROM account_recovery_codes WHERE user_id = ?1 \
                         AND NOT {HAS_PASSKEY} AND {KEEP_MOVED} AND {USER_AT_E}"
                    ),
                    p(),
                ),
                Stmt::new(
                    format!(
                        "UPDATE account_sessions SET level = 1 \
                         WHERE id = ?3 AND user_id = ?1 AND epoch = -(?2 + 1) \
                         AND NOT {HAS_PASSKEY} AND {USER_AT_E}"
                    ),
                    p(),
                ),
                sessions,
                links,
                record,
                notice,
                Stmt::new(
                    format!(
                        "UPDATE account_users SET epoch = epoch + 1, updated_at = ?4 \
                         WHERE id = ?1 AND epoch = ?2 AND {KEEP_MOVED} \
                         RETURNING epoch, NOT {HAS_PASSKEY} AS last_factor"
                    ),
                    p(),
                ),
                Stmt::new(KEEP_STAMP, p()),
            ])
            .await?;
        one(raised(&done)?, |r| {
            Ok((r.u64("epoch")?, r.bool("last_factor")?))
        })
    }

    async fn replace_recovery_codes(
        &self,
        user_id: &str,
        hashes: &[[u8; 32]],
        expected_epoch: u64,
        keep: &str,
        now_ms: u64,
    ) -> PortResult<bool> {
        let mut stmts = vec![Stmt::new(
            format!(
                "DELETE FROM account_recovery_codes WHERE user_id = ?1 AND {USER_AT_E} AND {KEEP_AT_E}"
            ),
            params![user_id, expected_epoch, keep],
        )];
        if !hashes.is_empty() {
            let mut p = params![user_id, expected_epoch, keep, now_ms];
            p.extend(hashes.iter().map(Value::from));
            stmts.push(Stmt::new(
                format!(
                    "INSERT INTO account_recovery_codes (user_id, code_hash, created_at) \
                     SELECT ?1, v.column1, ?4 FROM (VALUES {}) AS v \
                     WHERE {USER_AT_E} AND {KEEP_AT_E}",
                    value_rows(5, hashes.len())
                ),
                p,
            ));
        }
        stmts.push(Stmt::new(
            format!(
                "SELECT 1 AS ok FROM account_users WHERE id = ?1 AND epoch = ?2 AND {KEEP_AT_E}"
            ),
            params![user_id, expected_epoch, keep],
        ));
        let done = self.batch(&stmts).await?;
        Ok(!last(&done)?.rows.is_empty())
    }

    async fn recovery_codes_left(&self, user_id: &str) -> PortResult<u32> {
        let d = self
            .run(
                "SELECT count(*) AS n FROM account_recovery_codes \
                 WHERE user_id = ?1 AND used_at IS NULL",
                params![user_id],
            )
            .await?;
        Ok(one(&d, |r| r.u32("n"))?.unwrap_or(0))
    }

    async fn user_security_summary(&self, user_id: &str) -> PortResult<UserSecuritySummary> {
        let d = self
            .run(
                &format!(
                    "SELECT {HAS_TOTP} AS totp, \
                     (SELECT count(*) FROM account_recovery_codes \
                      WHERE user_id = ?1 AND used_at IS NULL) AS recovery_codes_left, \
                     (SELECT count(*) FROM account_passkeys WHERE user_id = ?1) AS passkeys"
                ),
                params![user_id],
            )
            .await?;
        one(&d, |r| {
            Ok(UserSecuritySummary {
                totp: r.bool("totp")?,
                recovery_codes_left: r.u32("recovery_codes_left")?,
                passkeys: u32::try_from(r.u64("passkeys")?).unwrap_or(u32::MAX),
            })
        })?
        .ok_or(PortError::Internal)
    }

    async fn memberships(&self, user_id: &str) -> PortResult<Vec<(WorkspaceRecord, MemberRecord)>> {
        let d = self
            .run(
                &format!(
                    "SELECT {WORKSPACE_COLS}, m.workspace_id AS m_workspace_id, \
                     m.user_id AS m_user_id, m.role AS m_role, m.status AS m_status, \
                     m.created_at AS m_created_at \
                     FROM api_members m JOIN api_workspaces w ON w.id = m.workspace_id \
                     LEFT JOIN account_provisioning p ON p.workspace_id = w.id \
                     WHERE m.user_id = ?1 AND m.status = 'active' AND w.state <> 'closed' \
                     ORDER BY m.created_at, w.id"
                ),
                params![user_id],
            )
            .await?;
        all(&d, |r| Ok((workspace(r)?, member(r)?)))
    }

    async fn owned_workspaces(&self, user_id: &str) -> PortResult<u32> {
        let d = self
            .run(
                "SELECT count(*) AS n FROM api_members m JOIN api_workspaces w \
                 ON w.id = m.workspace_id WHERE m.user_id = ?1 AND m.role = 'owner' \
                 AND m.status = 'active' AND w.state <> 'closed'",
                params![user_id],
            )
            .await?;
        Ok(one(&d, |r| r.u32("n"))?.unwrap_or(0))
    }

    async fn insert_workspace(
        &self,
        w: &WorkspaceRecord,
        owner: &MemberRecord,
        max_owned: u32,
        session: Option<(&str, u64)>,
    ) -> PortResult<InsertWorkspace> {
        if owner.workspace_id != w.id {
            return Err(PortError::Internal);
        }
        let fresh = "EXISTS (SELECT 1 FROM api_workspaces WHERE id = ?1) \
                     AND NOT EXISTS (SELECT 1 FROM api_members WHERE workspace_id = ?1)";
        let mut insert_params = params![
            &w.id,
            &w.name,
            w.tenant_id.as_deref(),
            w.state.as_str(),
            w.created_at,
            &owner.user_id,
            max_owned
        ];
        let mut insert_sql = String::from(
            "INSERT INTO api_workspaces (id, name, tenant_id, state, created_at) \
             SELECT ?1, ?2, ?3, ?4, ?5 WHERE (SELECT count(*) FROM api_members m \
             JOIN api_workspaces x ON x.id = m.workspace_id WHERE m.user_id = ?6 \
             AND m.role = 'owner' AND m.status = 'active' AND x.state <> 'closed') < ?7 \
             AND EXISTS (SELECT 1 FROM account_users WHERE id = ?6",
        );
        if let Some((keep, expected_epoch)) = session {
            insert_params.push(keep.into());
            insert_params.push(expected_epoch.into());
            insert_sql.push_str(
                " AND epoch = ?9) AND EXISTS (SELECT 1 FROM account_sessions \
                  WHERE id = ?8 AND user_id = ?6 AND epoch = ?9)",
            );
        } else {
            insert_sql.push(')');
        }
        let mut stmts = vec![Stmt::new(insert_sql, insert_params)];
        if let Some(at) = w.provision_tried_at {
            stmts.push(Stmt::new(
                format!(
                    "INSERT INTO account_provisioning (workspace_id, tried_at) \
                     SELECT ?1, ?2 WHERE {fresh}"
                ),
                params![&w.id, at],
            ));
        }
        stmts.push(Stmt::new(
            format!(
                "INSERT INTO api_members (workspace_id, user_id, role, status, created_at) \
                 SELECT ?1, ?2, ?3, ?4, ?5 WHERE {fresh}"
            ),
            params![
                &owner.workspace_id,
                &owner.user_id,
                owner.role.as_str(),
                if owner.active { "active" } else { "disabled" },
                owner.created_at
            ],
        ));
        if let Some((keep, expected_epoch)) = session {
            stmts.push(Stmt::new(
                format!(
                    "SELECT 1 AS ok FROM account_users WHERE id = ?1 AND epoch = ?2 AND {KEEP_AT_E}"
                ),
                params![&owner.user_id, expected_epoch, keep],
            ));
        }
        let done = self.batch(&stmts).await?;
        if done.first().is_some_and(|d| d.changes == 1) {
            return Ok(InsertWorkspace::Created);
        }
        if session.is_some() && last(&done)?.rows.is_empty() {
            return Ok(InsertWorkspace::Stale);
        }
        Ok(InsertWorkspace::LimitReached)
    }

    async fn claim_provisioning(&self, workspace_id: &str, now_ms: u64) -> PortResult<bool> {
        let d = self
            .run(
                &format!(
                    "INSERT INTO account_provisioning (workspace_id, tried_at) \
                     SELECT w.id, ?2 FROM api_workspaces w \
                     LEFT JOIN account_provisioning p ON p.workspace_id = w.id \
                     WHERE w.id = ?1 AND w.state = 'setting_up' AND {PROVISION_DUE} <= ?2 \
                     ON CONFLICT (workspace_id) DO UPDATE SET tried_at = excluded.tried_at \
                     RETURNING workspace_id"
                ),
                params![
                    workspace_id,
                    now_ms,
                    PROVISION_RETRY_MS,
                    PROVISION_RETRY_MAX_MS
                ],
            )
            .await?;
        Ok(!d.rows.is_empty())
    }

    async fn set_tenant(&self, workspace_id: &str, tenant_id: &str) -> PortResult<()> {
        self.run(
            "UPDATE api_workspaces SET tenant_id = ?2, state = 'active' \
             WHERE id = ?1 AND state = 'setting_up'",
            params![workspace_id, tenant_id],
        )
        .await
        .map(drop)
    }

    async fn close_workspace(&self, workspace_id: &str) -> PortResult<()> {
        self.run(
            "UPDATE api_workspaces SET state = 'closed' WHERE id = ?1 AND state = 'setting_up'",
            params![workspace_id],
        )
        .await
        .map(drop)
    }

    async fn workspaces_setting_up(
        &self,
        now_ms: u64,
        limit: usize,
    ) -> PortResult<Vec<WorkspaceRecord>> {
        let mut picks = Vec::with_capacity(2);
        for order in ["w.created_at DESC, w.id", &format!("{PROVISION_DUE}, w.id")] {
            let d = self
                .run(
                    &format!(
                        "SELECT {WORKSPACE_COLS} FROM api_workspaces w \
                         LEFT JOIN account_provisioning p ON p.workspace_id = w.id \
                         WHERE w.state = 'setting_up' AND {PROVISION_DUE} <= ?2 \
                         ORDER BY {order} LIMIT ?1"
                    ),
                    params![
                        u64::try_from(limit).unwrap_or(u64::MAX),
                        now_ms,
                        PROVISION_RETRY_MS,
                        PROVISION_RETRY_MAX_MS
                    ],
                )
                .await?;
            picks.push(all(&d, workspace)?);
        }
        let overdue = picks.pop().unwrap_or_default();
        let newest = picks.pop().unwrap_or_default();
        Ok(retry_batch(newest, overdue, limit))
    }

    async fn owners(&self, workspace_id: &str) -> PortResult<Vec<String>> {
        let d = self
            .run(
                "SELECT user_id FROM api_members WHERE workspace_id = ?1 AND status = 'active' \
                 AND role = 'owner' ORDER BY created_at, user_id",
                params![workspace_id],
            )
            .await?;
        all(&d, |r| r.text("user_id"))
    }

    async fn equalise(&self) -> PortResult<()> {
        self.run(
            "UPDATE account_equalise SET n = n + 1 WHERE id = 1",
            Vec::new(),
        )
        .await
        .map(drop)
    }

    async fn insert_event(&self, e: &SecurityEvent) -> PortResult<()> {
        self.run(
            "INSERT INTO account_security_events (id, user_id, kind, at, ip, country, user_agent) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                &e.id,
                &e.user_id,
                e.kind.as_str(),
                e.at,
                e.ip.as_deref(),
                e.country.as_deref(),
                &e.user_agent
            ],
        )
        .await
        .map(drop)
    }

    async fn has_event(&self, id: &str) -> PortResult<bool> {
        let d = self
            .run(
                "SELECT 1 AS found FROM account_security_events WHERE id = ?1",
                params![id],
            )
            .await?;
        Ok(!d.rows.is_empty())
    }

    async fn events(&self, user_id: &str, limit: usize) -> PortResult<Vec<SecurityEvent>> {
        let d = self
            .run(
                "SELECT id, user_id, kind, at, ip, country, user_agent FROM account_security_events \
                 WHERE user_id = ?1 ORDER BY at DESC, id DESC LIMIT ?2",
                params![user_id, u64::try_from(limit).unwrap_or(u64::MAX)],
            )
            .await?;
        all(&d, event)
    }

    async fn claim_notices(
        &self,
        only: Option<&str>,
        now_ms: u64,
        limit: usize,
    ) -> PortResult<Vec<RemovalNotice>> {
        let d = self
            .claim("account_notices", "last_factor", only, now_ms, limit)
            .await?;
        all(&d, removal_notice)
    }

    async fn claim_event_notices(
        &self,
        only: Option<&str>,
        now_ms: u64,
        limit: usize,
    ) -> PortResult<Vec<EventNotice>> {
        let d = self
            .claim(
                "account_event_notices",
                "to_addr, detail",
                only,
                now_ms,
                limit,
            )
            .await?;
        all(&d, event_notice)
    }

    async fn finish_notice(&self, event_id: &str) -> PortResult<()> {
        self.batch(&[
            Stmt::new(
                "DELETE FROM account_notices WHERE event_id = ?1",
                params![event_id],
            ),
            Stmt::new(
                "DELETE FROM account_event_notices WHERE event_id = ?1",
                params![event_id],
            ),
        ])
        .await
        .map(drop)
    }

    async fn insert_passkey(
        &self,
        pk: &PasskeyRecord,
        first_codes: &[[u8; 32]],
        expected_epoch: u64,
        keep: &str,
        added: &FactorAdded,
    ) -> PortResult<InsertPasskey> {
        let p = || params![&pk.user_id, expected_epoch, keep, added.factor.at, &pk.id];
        let inserted = "EXISTS (SELECT 1 FROM account_passkeys WHERE id = ?5)";
        let mut stmts = vec![
            Stmt::new(
                format!(
                    "INSERT INTO account_passkeys ({PASSKEY_COLS}) \
                     SELECT ?5, ?1, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14 \
                     FROM account_users WHERE account_users.id = ?1 \
                     AND account_users.epoch = ?2 AND {KEEP_AT_E}"
                ),
                {
                    let mut v = p();
                    v.extend(params![
                        pk.credential_id.as_slice(),
                        pk.public_key.as_slice(),
                        pk.alg,
                        pk.sign_count,
                        pk.backup_eligible,
                        pk.backed_up,
                        &pk.name,
                        pk.created_at,
                        pk.last_used_at
                    ]);
                    v
                },
            ),
            Stmt::new(
                format!(
                    "UPDATE account_sessions SET epoch = -(?2 + 1), level = 2 \
                     WHERE id = ?3 AND user_id = ?1 AND epoch = ?2 AND {USER_AT_E} \
                     AND {inserted}"
                ),
                p(),
            ),
        ];
        stmts.extend(record(
            p(),
            &format!("{KEEP_MOVED} AND {USER_AT_E}"),
            &added.factor,
            None,
            Some(&pk.name),
        ));
        stmts.extend(save_first_codes(
            expected_epoch,
            keep,
            first_codes,
            &added.codes,
        ));
        stmts.extend([
            Stmt::new(
                format!(
                    "UPDATE account_users SET epoch = epoch + 1, updated_at = ?4 \
                     WHERE id = ?1 AND epoch = ?2 AND {KEEP_MOVED} AND {inserted} \
                     RETURNING epoch"
                ),
                p(),
            ),
            Stmt::new(KEEP_STAMP, p()),
        ]);
        let done = match self.db.batch(&stmts).await {
            Ok(done) => done,
            Err(DbError::Constraint(c)) if c.contains("account_passkeys.credential_id") => {
                return Ok(InsertPasskey::Duplicate);
            }
            Err(e) => return Err(port_error(e)),
        };
        Ok(match one(raised(&done)?, |r| r.u64("epoch"))? {
            Some(epoch) => InsertPasskey::Created {
                epoch,
                codes_saved: saved_first_codes(&done, first_codes),
            },
            None => InsertPasskey::Stale,
        })
    }

    async fn passkey_by_credential(
        &self,
        credential_id: &[u8],
    ) -> PortResult<Option<PasskeyRecord>> {
        let d = self
            .run(
                &format!("SELECT {PASSKEY_COLS} FROM account_passkeys WHERE credential_id = ?1"),
                params![credential_id],
            )
            .await?;
        one(&d, passkey)
    }

    async fn passkeys(&self, user_id: &str) -> PortResult<Vec<PasskeyRecord>> {
        let d = self
            .run(
                &format!(
                    "SELECT {PASSKEY_COLS} FROM account_passkeys WHERE user_id = ?1 \
                     ORDER BY created_at, rowid"
                ),
                params![user_id],
            )
            .await?;
        all(&d, passkey)
    }

    async fn rename_passkey(
        &self,
        user_id: &str,
        id: &str,
        name: &str,
        expected_epoch: u64,
        keep: &str,
    ) -> PortResult<RenamePasskey> {
        let done = self
            .batch(&[
                Stmt::new(
                    format!(
                        "UPDATE account_passkeys SET name = ?5 \
                         WHERE user_id = ?1 AND id = ?4 AND {USER_AT_E} AND {KEEP_AT_E}"
                    ),
                    params![user_id, expected_epoch, keep, id, name],
                ),
                Stmt::new(
                    format!(
                        "SELECT 1 AS ok FROM account_users WHERE id = ?1 AND epoch = ?2 AND {KEEP_AT_E}"
                    ),
                    params![user_id, expected_epoch, keep],
                ),
            ])
            .await?;
        if done.first().is_some_and(|d| d.changes == 1) {
            return Ok(RenamePasskey::Renamed);
        }
        Ok(if last(&done)?.rows.is_empty() {
            RenamePasskey::Stale
        } else {
            RenamePasskey::NotFound
        })
    }

    async fn delete_passkey(
        &self,
        id: &str,
        expected_epoch: u64,
        keep: &str,
        removed: &SecurityEvent,
    ) -> PortResult<DeletePasskey> {
        let p = || params![&removed.user_id, expected_epoch, keep, removed.at, id];
        let no_factor = format!("NOT {HAS_PASSKEY} AND NOT {HAS_TOTP}");
        let [sessions, links, record, notice] = finish_removal(expected_epoch, keep, removed);
        let done = self
            .batch(&[
                Stmt::new(
                    format!(
                        "UPDATE account_sessions SET epoch = -(?2 + 1) \
                         WHERE id = ?3 AND user_id = ?1 AND epoch = ?2 AND {USER_AT_E} \
                         AND EXISTS (SELECT 1 FROM account_passkeys WHERE id = ?5 AND user_id = ?1)"
                    ),
                    p(),
                ),
                Stmt::new(
                    format!(
                        "DELETE FROM account_passkeys WHERE id = ?5 AND user_id = ?1 \
                         AND {KEEP_MOVED} AND {USER_AT_E}"
                    ),
                    p(),
                ),
                Stmt::new(
                    format!(
                        "DELETE FROM account_recovery_codes WHERE user_id = ?1 \
                         AND {no_factor} AND {KEEP_MOVED} AND {USER_AT_E}"
                    ),
                    p(),
                ),
                Stmt::new(
                    format!(
                        "UPDATE account_sessions SET level = 1 \
                         WHERE id = ?3 AND user_id = ?1 AND epoch = -(?2 + 1) \
                         AND {no_factor} AND {USER_AT_E}"
                    ),
                    p(),
                ),
                sessions,
                links,
                record,
                notice,
                Stmt::new(
                    format!(
                        "UPDATE account_users SET epoch = epoch + 1, updated_at = ?4 \
                         WHERE id = ?1 AND epoch = ?2 AND {KEEP_MOVED} \
                         RETURNING epoch, ({no_factor}) AS last_factor"
                    ),
                    p(),
                ),
                Stmt::new(KEEP_STAMP, p()),
            ])
            .await?;
        if let Some((epoch, last_factor)) = one(raised(&done)?, |r| {
            Ok((r.u64("epoch")?, r.bool("last_factor")?))
        })? {
            return Ok(DeletePasskey::Deleted { epoch, last_factor });
        }
        let d = self
            .run(
                &format!(
                    "SELECT 1 AS ok FROM account_users WHERE id = ?1 AND epoch = ?2 AND {KEEP_AT_E}"
                ),
                params![&removed.user_id, expected_epoch, keep],
            )
            .await?;
        Ok(if d.rows.is_empty() {
            DeletePasskey::Stale
        } else {
            DeletePasskey::NotFound
        })
    }

    async fn insert_challenge(
        &self,
        c: &ChallengeRecord,
        session: Option<(&str, u64)>,
    ) -> PortResult<bool> {
        let Some((keep, expected_epoch)) = session else {
            self.run(
                "INSERT INTO account_challenges (id, purpose, user_id, challenge, created_at, expires_at) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![
                    &c.id,
                    c.purpose.as_str(),
                    c.user_id.as_deref(),
                    &c.challenge,
                    c.created_at,
                    c.expires_at
                ],
            )
            .await?;
            return Ok(true);
        };
        let Some(user_id) = c.user_id.as_deref() else {
            return Ok(false);
        };
        let d = self
            .run(
                "INSERT INTO account_challenges (id, purpose, user_id, challenge, created_at, expires_at) \
                 SELECT ?1, ?2, ?3, ?4, ?5, ?6 \
                 WHERE EXISTS (SELECT 1 FROM account_users WHERE id = ?3 AND epoch = ?8) \
                   AND EXISTS (SELECT 1 FROM account_sessions \
                               WHERE id = ?7 AND user_id = ?3 AND epoch = ?8)",
                params![
                    &c.id,
                    c.purpose.as_str(),
                    user_id,
                    &c.challenge,
                    c.created_at,
                    c.expires_at,
                    keep,
                    expected_epoch
                ],
            )
            .await?;
        Ok(d.changes == 1)
    }

    async fn delete_expired_challenges(&self, now_ms: u64) -> PortResult<()> {
        self.run(
            "DELETE FROM account_challenges WHERE expires_at <= ?1",
            params![now_ms],
        )
        .await
        .map(drop)
    }

    async fn take_challenge(
        &self,
        id: &str,
        purpose: ChallengePurpose,
        now_ms: u64,
    ) -> PortResult<Option<ChallengeRecord>> {
        let d = self
            .run(
                "DELETE FROM account_challenges WHERE id = ?1 \
                 RETURNING id, purpose, user_id, challenge, created_at, expires_at",
                params![id],
            )
            .await?;
        Ok(one(&d, challenge)?.filter(|c| c.purpose == purpose && c.expires_at > now_ms))
    }
}

pub struct SqlThrottle<D> {
    db: D,
    key: [u8; 32],
    pub hits: Cell<u64>,
}

impl<D: Db> SqlThrottle<D> {
    pub fn new(db: D, key: [u8; 32]) -> Self {
        Self {
            db,
            key,
            hits: Cell::new(0),
        }
    }

    pub fn key_hash(&self, key: &str) -> [u8; 32] {
        let mut mac =
            <Hmac<Sha256> as Mac>::new_from_slice(&self.key).expect("HMAC takes any key length");
        mac.update(key.as_bytes());
        mac.finalize().into_bytes().into()
    }
}

impl<D: Db> Throttle for SqlThrottle<D> {
    async fn check(
        &self,
        key: &str,
        limit: u32,
        window_ms: u64,
        now_ms: u64,
    ) -> PortResult<Option<u32>> {
        let window = window_ms.max(1);
        let start = now_ms - now_ms % window;
        let hashed = self.key_hash(key);
        let d = self
            .db
            .run(&Stmt::new(
                "SELECT window_start FROM account_throttle \
                 WHERE key_hash = ?1 AND window_start >= ?2 AND hits >= ?3",
                params![&hashed, start, limit],
            ))
            .await
            .map_err(port_error)?;
        let full_since = one(&d, |r| r.u64("window_start"))?.or((limit == 0).then_some(start));
        Ok(full_since.map(|stored_start| {
            let left_ms = (stored_start + window).saturating_sub(now_ms).max(1);
            u32::try_from(left_ms.div_ceil(1000)).unwrap_or(u32::MAX)
        }))
    }

    async fn hit(
        &self,
        key: &str,
        limit: u32,
        window_ms: u64,
        now_ms: u64,
    ) -> PortResult<Option<u32>> {
        let window = window_ms.max(1);
        let start = now_ms - now_ms % window;
        let hashed = self.key_hash(key);
        let d = self
            .db
            .run(&Stmt::new(
                "INSERT INTO account_throttle (key_hash, window_start, hits) VALUES (?1, ?2, 1) \
                 ON CONFLICT (key_hash) DO UPDATE SET \
                 hits = CASE WHEN excluded.window_start > account_throttle.window_start \
                        THEN 1 ELSE account_throttle.hits + 1 END, \
                 window_start = max(account_throttle.window_start, excluded.window_start) \
                 RETURNING hits, window_start",
                params![&hashed, start],
            ))
            .await
            .map_err(port_error)?;
        self.hits.set(self.hits.get() + 1);
        let (hits, stored_start) = one(&d, |r| Ok((r.u64("hits")?, r.u64("window_start")?)))?
            .ok_or(PortError::Internal)?;
        if hits > u64::from(limit) {
            let left_ms = (stored_start + window).saturating_sub(now_ms).max(1);
            return Ok(Some(
                u32::try_from(left_ms.div_ceil(1000)).unwrap_or(u32::MAX),
            ));
        }
        Ok(None)
    }
}
