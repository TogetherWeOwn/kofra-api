//! The periodic clean-up of expired rows and client data. The Workers shell
//! runs it from its hourly cron; every statement is safe to repeat.

use crate::{Db, DbError, Stmt, params};

const HOUR: u64 = 3_600_000;
const DAY: u64 = 24 * HOUR;

/// Security events are kept this long (accounts design §7: 400 days).
pub const EVENT_RETENTION_MS: u64 = 400 * DAY;

const CLIENT_DATA_RETENTION_MS: u64 = 365 * DAY;
const CLIENT_DATA_BATCH_SIZE: u64 = 1_000;

/// Captured staging mail is kept this long: it holds working links.
pub const OUTBOX_RETENTION_MS: u64 = HOUR;

/// The clean-up statements for `now_ms`.
pub fn statements(now_ms: u64) -> Vec<Stmt> {
    let before = |ms: u64| now_ms.saturating_sub(ms);
    vec![
        // A rate-limit time in the past is a full allowance.
        Stmt::new(
            "DELETE FROM api_rate_limits WHERE tat < ?1",
            params![now_ms],
        ),
        // The longest throttle window is a day (workspace creation).
        Stmt::new(
            "DELETE FROM account_throttle WHERE window_start < ?1",
            params![before(DAY)],
        ),
        Stmt::new(
            "DELETE FROM api_idempotency WHERE claimed_at < ?1",
            params![before(kofra_api_core::idempotency::TTL_MS)],
        ),
        Stmt::new(
            "DELETE FROM account_challenges WHERE expires_at <= ?1",
            params![now_ms],
        ),
        Stmt::new(
            "DELETE FROM account_sessions WHERE expires_at <= ?1",
            params![now_ms],
        ),
        Stmt::new(
            "DELETE FROM account_email_tokens WHERE expires_at <= ?1",
            params![before(DAY)],
        ),
        Stmt::new(
            "DELETE FROM account_mail_outbox WHERE created_at < ?1",
            params![before(OUTBOX_RETENTION_MS)],
        ),
        Stmt::new(
            "DELETE FROM account_security_events WHERE at < ?1",
            params![before(EVENT_RETENTION_MS)],
        ),
        // Clear only the oldest eligible batch. The partial indexes exclude
        // previously cleared rows, including when there is no work left.
        Stmt::new(
            "UPDATE api_audit SET ip = NULL, user_agent = NULL WHERE rowid IN (\
                SELECT rowid FROM api_audit INDEXED BY api_audit_client_data_by_time \
                WHERE created_at < ?1 AND (ip IS NOT NULL OR user_agent IS NOT NULL) \
                ORDER BY created_at LIMIT ?2\
            )",
            params![before(CLIENT_DATA_RETENTION_MS), CLIENT_DATA_BATCH_SIZE],
        ),
        Stmt::new(
            "UPDATE account_security_events SET ip = NULL, user_agent = '' WHERE rowid IN (\
                SELECT rowid FROM account_security_events \
                    INDEXED BY account_security_events_client_data_by_time \
                WHERE at < ?1 AND (ip IS NOT NULL OR user_agent <> '') \
                ORDER BY at LIMIT ?2\
            )",
            params![before(CLIENT_DATA_RETENTION_MS), CLIENT_DATA_BATCH_SIZE],
        ),
    ]
}

/// Rows affected by one hourly purge.
pub struct PurgeCounts {
    /// Rows deleted by each expiry statement, in statement order.
    pub deleted: Vec<u64>,
    /// Audit rows whose IP address or user agent was cleared.
    pub api_audit_redacted: u64,
    /// Security event rows whose IP address or user agent was cleared.
    pub account_security_events_redacted: u64,
}

/// Runs the clean-up and returns the affected row counts.
pub async fn run<D: Db>(db: &D, now_ms: u64) -> Result<PurgeCounts, DbError> {
    let statements = statements(now_ms);
    let results = db.batch(&statements).await?;
    let (deleted, [audit, security_events]) = results.split_last_chunk().ok_or(DbError::Other)?;
    let mut counts = PurgeCounts {
        deleted: deleted.iter().map(|d| d.changes).collect(),
        api_audit_redacted: audit.changes,
        account_security_events_redacted: security_events.changes,
    };

    // A full batch can have more eligible rows behind it. Finish the backlog
    // in separate transactions so each write holds the lock for one batch.
    let updates = statements.last_chunk::<2>().ok_or(DbError::Other)?;
    let mut last_batch = [audit.changes, security_events.changes];
    while last_batch.contains(&CLIENT_DATA_BATCH_SIZE) {
        let results = db.batch(updates).await?;
        let [audit, security_events] = results.as_slice() else {
            return Err(DbError::Other);
        };
        last_batch = [audit.changes, security_events.changes];
        counts.api_audit_redacted += audit.changes;
        counts.account_security_events_redacted += security_events.changes;
    }
    Ok(counts)
}

/// Deletes captured staging mail older than [`OUTBOX_RETENTION_MS`] only:
/// the shell runs it every minute, since the rows hold working links.
pub async fn outbox<D: Db>(db: &D, now_ms: u64) -> Result<u64, DbError> {
    Ok(db
        .run(&Stmt::new(
            "DELETE FROM account_mail_outbox WHERE created_at < ?1",
            params![now_ms.saturating_sub(OUTBOX_RETENTION_MS)],
        ))
        .await?
        .changes)
}
