//! The operator's actions on the console's database, outside any customer
//! workspace: invites minted through the Worker's operator interface, and
//! the test mark of release smoke fixtures
//! ([`kofra_account::email::FIXTURE_DOMAIN`]).
//!
//! An operator action's audit row uses the workspace ID [`AUDIT_WORKSPACE`],
//! which is never a workspace's (`ws_...`), so a customer's audit log never
//! lists it. The row names no address: its target is the record's ID.

use kofra_account::model::InviteRecord;

use crate::{Db, DbError, Stmt, params};

/// The `api_audit.workspace_id` of operator actions.
pub const AUDIT_WORKSPACE: &str = "_operator";
/// The `api_audit.credential_id` of operator actions.
pub const AUDIT_CREDENTIAL: &str = "operator";
/// The operation an invite mint records.
pub const MINT_INVITE: &str = "operator.invites.create";

/// Stores `invite` and its audit row as one transaction: an invite without
/// its audit row never exists. `audit_id` is an `aud_...` ID, and
/// `request_id` the operator request's `req_...` ID.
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

/// Whether any member of `workspace` is a release smoke fixture (its
/// address is in the fixture domain). Such a workspace stays at zero bytes
/// and is never billed. One indexed lookup per member.
pub async fn has_fixture_member<D: Db>(db: &D, workspace: &str) -> Result<bool, DbError> {
    let pattern = format!("%@{}", kofra_account::email::FIXTURE_DOMAIN);
    let done = db
        .run(&Stmt::new(
            "SELECT EXISTS (SELECT 1 FROM api_members AS m \
             JOIN account_users AS u ON u.id = m.user_id \
             WHERE m.workspace_id = ?1 AND u.email_key LIKE ?2) AS fixture",
            params![workspace, pattern],
        ))
        .await?;
    match done.rows.first() {
        Some(row) => row.bool("fixture"),
        None => Err(DbError::Other),
    }
}

/// The test mark of a workspace's members.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fixture {
    /// No member is a fixture: a customer workspace.
    None,
    /// A release smoke fixture: zero bytes, never billed.
    Smoke,
    /// Every member is a journey fixture
    /// ([`kofra_account::email::is_journey`]): it may pay in Stripe test
    /// mode and store the journey's test object.
    Journey,
}

/// The test mark of `workspace` ([`Fixture`]). The workspace is a journey
/// fixture only when every member is one; one member that is a plain smoke
/// fixture, or one that is not a fixture at all next to a fixture, makes it
/// [`Fixture::Smoke`], the stricter mark.
pub async fn fixture_kind<D: Db>(db: &D, workspace: &str) -> Result<Fixture, DbError> {
    let domain = kofra_account::email::FIXTURE_DOMAIN;
    let any = format!("%@{domain}");
    // `_%`: at least one character after the prefix, as
    // [`kofra_account::email::is_journey`] requires.
    let journey = format!("{}_%@{domain}", kofra_account::email::JOURNEY_PREFIX);
    let done = db
        .run(&Stmt::new(
            "SELECT count(*) AS members, \
             count(CASE WHEN u.email_key LIKE ?2 THEN 1 END) AS fixtures, \
             count(CASE WHEN u.email_key LIKE ?3 THEN 1 END) AS journeys \
             FROM api_members AS m JOIN account_users AS u ON u.id = m.user_id \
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
