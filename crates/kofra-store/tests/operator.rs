#![allow(clippy::unwrap_used)]

#[path = "common/sqlite.rs"]
mod sqlite;

use kofra_account::{email::FIXTURE_DOMAIN, model::InviteRecord};
use kofra_store::{
    Value,
    operator::{self, AUDIT_WORKSPACE, MINT_INVITE},
};
use pollster::block_on;
use sqlite::SqliteDb;

const T0: u64 = 1_763_546_400_000;

fn invite(id: &str, email_key: &str) -> InviteRecord {
    InviteRecord {
        id: id.to_owned(),
        token_hash: [7; 32],
        email_key: email_key.to_owned(),
        created_at: T0,
        expires_at: T0 + 3_600_000,
        used_at: None,
    }
}

fn count(db: &SqliteDb, table: &str) -> i64 {
    db.rows(&format!("SELECT count(*) AS n FROM {table}"), &[])[0]
        .i64("n")
        .unwrap()
}

fn at(local: &str, domain: &str) -> String {
    format!("{local}{}{domain}", '@')
}

#[test]
fn a_minted_invite_and_its_audit_row_are_one_write() {
    let db = SqliteDb::new();
    let key = at("smoke-1", FIXTURE_DOMAIN);
    block_on(operator::mint_invite(
        &db,
        &invite("inv_one", &key),
        "aud_one",
        "req_one",
    ))
    .unwrap();
    let rows = db.rows(
        "SELECT workspace_id, actor_type, actor_id, credential_id, operation, target, outcome, \
         status, request_id, ip, user_agent FROM api_audit WHERE id = 'aud_one'",
        &[],
    );
    let r = &rows[0];
    assert_eq!(r.text("workspace_id").unwrap(), AUDIT_WORKSPACE);
    assert!(
        !kofra_account::codec::is_id(AUDIT_WORKSPACE, "ws"),
        "the operator's audit scope is never a workspace's ID"
    );
    assert_eq!(r.text("actor_type").unwrap(), "token");
    assert_eq!(r.opt_text("actor_id").unwrap(), None);
    assert_eq!(r.text("credential_id").unwrap(), "operator");
    assert_eq!(r.text("operation").unwrap(), MINT_INVITE);
    assert_eq!(r.text("target").unwrap(), "inv_one");
    assert_eq!(r.text("outcome").unwrap(), "succeeded");
    assert_eq!(r.i64("status").unwrap(), 201);
    assert_eq!(r.text("request_id").unwrap(), "req_one");
    assert_eq!(r.opt_text("ip").unwrap(), None);
    assert_eq!(r.opt_text("user_agent").unwrap(), None);
    let inv = db.rows(
        "SELECT email_key, expires_at, used_at FROM account_invites WHERE id = 'inv_one'",
        &[],
    );
    assert_eq!(inv[0].text("email_key").unwrap(), key);
    assert_eq!(inv[0].u64("expires_at").unwrap(), T0 + 3_600_000);
    assert_eq!(inv[0].opt_u64("used_at").unwrap(), None);

    let again = block_on(operator::mint_invite(
        &db,
        &invite("inv_two", &key),
        "aud_two",
        "req_two",
    ));
    assert!(again.is_err());
    assert_eq!(count(&db, "api_audit"), 1);
    assert_eq!(count(&db, "account_invites"), 1);
}

#[test]
fn a_workspace_is_marked_by_any_fixture_member() {
    let db = SqliteDb::new();
    let user = |id: &str, key: &str| {
        db.exec(
            "INSERT INTO account_users (id, email, email_key, name, password_hash, \
             email_verified_at, epoch, created_at, updated_at) \
             VALUES (?1, ?2, ?2, 'N', 'x', ?3, 0, ?3, ?3)",
            &[Value::from(id), Value::from(key), Value::from(T0)],
        );
    };
    let workspace = |id: &str, owner: &str| {
        db.exec(
            "INSERT INTO api_workspaces (id, name, tenant_id, state, created_at) \
             VALUES (?1, '', NULL, 'setting_up', ?2)",
            &[Value::from(id), Value::from(T0)],
        );
        db.exec(
            "INSERT INTO api_members (workspace_id, user_id, role, status, created_at) \
             VALUES (?1, ?2, 'owner', 'active', ?3)",
            &[Value::from(id), Value::from(owner), Value::from(T0)],
        );
    };
    user("usr_fixture", &at("smoke-1", FIXTURE_DOMAIN));
    user("usr_real", &at("ada", "example.com"));
    user(
        "usr_lookalike",
        &at("ada", &format!("{FIXTURE_DOMAIN}.example.com")),
    );
    workspace("ws_fixture", "usr_fixture");
    workspace("ws_real", "usr_real");
    workspace("ws_lookalike", "usr_lookalike");
    let marked =
        |ws: &str| block_on(operator::fixture_kind(&db, ws)).unwrap() != operator::Fixture::None;
    assert!(marked("ws_fixture"));
    assert!(!marked("ws_real"));
    assert!(!marked("ws_lookalike"));
    assert!(!marked("ws_unknown"));
    db.exec(
        "INSERT INTO api_members (workspace_id, user_id, role, status, created_at) \
         VALUES ('ws_real', 'usr_fixture', 'viewer', 'active', ?1)",
        &[Value::from(T0)],
    );
    assert!(marked("ws_real"));
    let kind = |ws: &str| block_on(operator::fixture_kind(&db, ws)).unwrap();
    assert_eq!(kind("ws_fixture"), operator::Fixture::Smoke);
    assert_eq!(kind("ws_lookalike"), operator::Fixture::None);
    assert_eq!(kind("ws_unknown"), operator::Fixture::None);
    assert_eq!(kind("ws_real"), operator::Fixture::Smoke);
    user("usr_journey", &at("journey-1", FIXTURE_DOMAIN));
    user("usr_journey_like", &at("journey-1", "example.com"));
    workspace("ws_journey", "usr_journey");
    workspace("ws_journey_like", "usr_journey_like");
    assert_eq!(kind("ws_journey"), operator::Fixture::Journey);
    assert_eq!(kind("ws_journey_like"), operator::Fixture::None);
    assert!(marked("ws_journey"));
    db.exec(
        "INSERT INTO api_members (workspace_id, user_id, role, status, created_at) \
         VALUES ('ws_journey', 'usr_fixture', 'viewer', 'active', ?1)",
        &[Value::from(T0)],
    );
    assert_eq!(kind("ws_journey"), operator::Fixture::Smoke);
    user("usr_bare", &at("journey-", FIXTURE_DOMAIN));
    workspace("ws_bare", "usr_bare");
    assert_eq!(kind("ws_bare"), operator::Fixture::Smoke);
    user("usr_journey_2", &at("journey-2", FIXTURE_DOMAIN));
    workspace("ws_mixed", "usr_real");
    db.exec(
        "INSERT INTO api_members (workspace_id, user_id, role, status, created_at) \
         VALUES ('ws_mixed', 'usr_journey_2', 'viewer', 'active', ?1)",
        &[Value::from(T0)],
    );
    assert_eq!(kind("ws_mixed"), operator::Fixture::Smoke);
}

#[test]
fn a_journey_workspace_with_an_orphan_member_is_not_classified_as_journey() {
    let db = SqliteDb::new();
    let journey = at("journey-orphan", FIXTURE_DOMAIN);
    db.exec(
        "INSERT INTO account_users (id, email, email_key, name, password_hash, \
         email_verified_at, epoch, created_at, updated_at) \
         VALUES ('usr_j', ?1, ?1, 'N', 'x', ?2, 0, ?2, ?2)",
        &[Value::from(&journey), Value::from(T0)],
    );
    db.exec(
        "INSERT INTO api_workspaces (id, name, tenant_id, state, created_at) \
         VALUES ('ws_orphan', '', NULL, 'setting_up', ?1)",
        &[Value::from(T0)],
    );
    db.exec(
        "INSERT INTO api_members (workspace_id, user_id, role, status, created_at) \
         VALUES ('ws_orphan', 'usr_j', 'owner', 'active', ?1)",
        &[Value::from(T0)],
    );
    assert_eq!(
        block_on(operator::fixture_kind(&db, "ws_orphan")).unwrap(),
        operator::Fixture::Journey
    );
    db.exec(
        "INSERT INTO api_members (workspace_id, user_id, role, status, created_at) \
         VALUES ('ws_orphan', 'usr_missing', 'viewer', 'active', ?1)",
        &[Value::from(T0)],
    );
    assert_eq!(
        block_on(operator::fixture_kind(&db, "ws_orphan")).unwrap(),
        operator::Fixture::Smoke
    );
}
