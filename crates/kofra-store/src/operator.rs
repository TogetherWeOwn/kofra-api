use kofra_account::model::InviteRecord;

use crate::{Db, DbError, Stmt, params};

pub const AUDIT_WORKSPACE: &str = "_operator";
pub const AUDIT_CREDENTIAL: &str = "operator";
pub const MINT_INVITE: &str = "operator.invites.create";

pub async fn mint_invite<D: Db>(
    db: &D,
    invite: &InviteRecord,
    audit_id: &str,
    request_id: &str,
) -> Result<(), DbError> {
    let audit = Stmt::new(
        "INSERT INTO api_audit (id, workspace_id, created_at, actor_type, actor_id, \
         credential_id, operation, target, dry_run, outcome, status, code, request_id, ip, \
         user_agent) \
         VALUES (?1, ?2, ?3, 'token', NULL, ?4, ?5, ?6, 0, 'succeeded', 201, NULL, ?7, NULL, NULL)",
        params![
            audit_id,
            AUDIT_WORKSPACE,
            invite.created_at,
            AUDIT_CREDENTIAL,
            MINT_INVITE,
            &invite.id,
            request_id
        ],
    );
    let insert = Stmt::new(
        "INSERT INTO account_invites (id, token_hash, email_key, created_at, expires_at, used_at) \
         VALUES (?1, ?2, ?3, ?4, ?5, NULL)",
        params![
            &invite.id,
            &invite.token_hash,
            &invite.email_key,
            invite.created_at,
            invite.expires_at
        ],
    );
    db.batch(&[audit, insert]).await.map(drop)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fixture {
    None,
    Smoke,
    Journey,
}

pub async fn fixture_kind<D: Db>(db: &D, workspace: &str) -> Result<Fixture, DbError> {
    let domain = kofra_account::email::FIXTURE_DOMAIN;
    let any = format!("%@{domain}");
    let journey = format!("{}_%@{domain}", kofra_account::email::JOURNEY_PREFIX);
    let done = db
        .run(&Stmt::new(
            "SELECT count(*) AS members, \
             count(CASE WHEN u.email_key LIKE ?2 THEN 1 END) AS fixtures, \
             count(CASE WHEN u.email_key LIKE ?3 THEN 1 END) AS journeys \
             FROM api_members AS m LEFT JOIN account_users AS u ON u.id = m.user_id \
             WHERE m.workspace_id = ?1",
            params![workspace, any, journey],
        ))
        .await?;
    let Some(row) = done.rows.first() else {
        return Err(DbError::Other);
    };
    let (members, fixtures, journeys) = (
        row.i64("members")?,
        row.i64("fixtures")?,
        row.i64("journeys")?,
    );
    Ok(if fixtures == 0 {
        Fixture::None
    } else if journeys == members {
        Fixture::Journey
    } else {
        Fixture::Smoke
    })
}
