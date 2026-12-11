use crate::{Db, DbError, Stmt, params};

const HOUR: u64 = 3_600_000;
const DAY: u64 = 24 * HOUR;

pub const EVENT_RETENTION_MS: u64 = 400 * DAY;

const CLIENT_DATA_RETENTION_MS: u64 = 365 * DAY;
const CLIENT_DATA_BATCH_SIZE: u64 = 1_000;

pub const OUTBOX_RETENTION_MS: u64 = HOUR;

pub fn statements(now_ms: u64) -> Vec<Stmt> {
    let before = |ms: u64| now_ms.saturating_sub(ms);
    vec![
        Stmt::new(
            "DELETE FROM api_rate_limits WHERE tat < ?1",
            params![now_ms],
        ),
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

pub struct PurgeCounts {
    pub deleted: Vec<u64>,
    pub api_audit_redacted: u64,
    pub account_security_events_redacted: u64,
}

pub async fn run<D: Db>(
    db: &D,
    now_ms: u64,
    clear_client_data: bool,
) -> Result<PurgeCounts, DbError> {
    let statements = statements(now_ms);
    let (expiry, updates) = statements.split_last_chunk::<2>().ok_or(DbError::Other)?;
    let deleted = db.batch(expiry).await?;
    let mut counts = PurgeCounts {
        deleted: deleted.iter().map(|d| d.changes).collect(),
        api_audit_redacted: 0,
        account_security_events_redacted: 0,
    };
    if !clear_client_data {
        return Ok(counts);
    }

    loop {
        let results = db.batch(updates).await?;
        let [audit, security_events] = results.as_slice() else {
            return Err(DbError::Other);
        };
        counts.api_audit_redacted += audit.changes;
        counts.account_security_events_redacted += security_events.changes;
        if ![audit.changes, security_events.changes].contains(&CLIENT_DATA_BATCH_SIZE) {
            return Ok(counts);
        }
    }
}

pub async fn outbox<D: Db>(db: &D, now_ms: u64) -> Result<u64, DbError> {
    Ok(db
        .run(&Stmt::new(
            "DELETE FROM account_mail_outbox WHERE created_at < ?1",
            params![now_ms.saturating_sub(OUTBOX_RETENTION_MS)],
        ))
        .await?
        .changes)
}
