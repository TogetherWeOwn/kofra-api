#![allow(clippy::unwrap_used)]

#[path = "common/sqlite.rs"]
mod sqlite;

use kofra_store::{
    Value,
    fixture::{self, AuditRow, Found, TABLES},
    operator::AUDIT_WORKSPACE as OPERATOR_SCOPE,
};
use pollster::block_on;
use sqlite::SqliteDb;

const T0: i64 = 1_763_546_400_000;
fn at(local: &str, domain: &str) -> String {
    format!("{local}{}{domain}", '@')
}

fn fixture_address() -> String {
    at("smoke-1", kofra_account::email::FIXTURE_DOMAIN)
}

fn person_address() -> String {
    at("person", "example.com")
}

const ALL: [&str; 18] = TABLES;

fn t(s: &str) -> Value {
    Value::Text(s.to_owned())
}

fn account(db: &SqliteDb, n: u8, email: &str) -> (String, String) {
    let usr = format!("usr_{n:026}");
    let ws = format!("ws_{n:026}");
    let tok = format!("tok_{n:026}");
    let key = email.to_ascii_lowercase();
    let b = |x: u8| Value::Blob(vec![x; 32]);
    db.exec(
        "INSERT INTO account_users (id, email, email_key, name, password_hash, \
           email_verified_at, created_at, updated_at) VALUES (?1, ?2, ?3, 'Test', 'x', ?4, ?4, ?4)",
        &[t(&usr), t(email), t(&key), Value::Int(T0)],
    );
    db.exec(
        "INSERT INTO account_sessions (id, user_id, epoch, token_hash, stage, level, step_at, \
           created_at, last_seen_at, expires_at) VALUES (?1, ?2, 0, ?3, 'full', 1, ?4, ?4, ?4, ?5)",
        &[
            t(&format!("ses_{n}")),
            t(&usr),
            b(n),
            Value::Int(T0),
            Value::Int(T0 + 1),
        ],
    );
    db.exec(
        "INSERT INTO account_email_tokens (token_hash, purpose, user_id, email, epoch, \
           created_at, expires_at) VALUES (?1, 'verify', ?2, ?3, 0, ?4, ?4)",
        &[b(n), t(&usr), t(email), Value::Int(T0)],
    );
    db.exec(
        "INSERT INTO account_totp_credentials (user_id, sealed, enabled, created_at) \
         VALUES (?1, x'00', 1, ?2)",
        &[t(&usr), Value::Int(T0)],
    );
    db.exec(
        "INSERT INTO account_recovery_codes (user_id, code_hash, created_at) VALUES (?1, ?2, ?3)",
        &[t(&usr), b(n), Value::Int(T0)],
    );
    db.exec(
        "INSERT INTO account_security_events (id, user_id, kind, at) VALUES (?1, ?2, 'login', ?3)",
        &[t(&format!("sev_{n}")), t(&usr), Value::Int(T0)],
    );
    db.exec(
        "INSERT INTO account_passkeys (id, user_id, credential_id, public_key, alg, sign_count, \
           backup_eligible, backed_up, name, created_at) VALUES (?1, ?2, ?3, x'00', -7, 0, 0, 0, 'k', ?4)",
        &[t(&format!("pk_{n}")), t(&usr), b(n), Value::Int(T0)],
    );
    db.exec(
        "INSERT INTO account_challenges (id, purpose, user_id, challenge, created_at, expires_at) \
         VALUES (?1, 'reauth', ?2, x'00', ?3, ?3)",
        &[t(&format!("chl_{n}")), t(&usr), Value::Int(T0)],
    );
    db.exec(
        "INSERT INTO account_invites (id, token_hash, email_key, created_at, expires_at, used_at) \
         VALUES (?1, ?2, ?3, ?4, ?4, ?4)",
        &[t(&format!("inv_{n}")), b(n), t(&key), Value::Int(T0)],
    );
    db.exec(
        "INSERT INTO account_mail_outbox (to_addr, subject, text_body, created_at) \
         VALUES (?1, 's', 'b', ?2)",
        &[t(email), Value::Int(T0)],
    );
    db.exec(
        "INSERT INTO api_workspaces (id, name, tenant_id, state, created_at) \
         VALUES (?1, 'W', ?2, 'active', ?3)",
        &[t(&ws), t(&format!("t_{n:016}")), Value::Int(T0)],
    );
    db.exec(
        "INSERT INTO api_members (workspace_id, user_id, role, status, created_at) \
         VALUES (?1, ?2, 'owner', 'active', ?3)",
        &[t(&ws), t(&usr), Value::Int(T0)],
    );
    db.exec(
        "INSERT INTO account_provisioning (workspace_id, tried_at) VALUES (?1, ?2)",
        &[t(&ws), Value::Int(T0)],
    );
    db.exec(
        "INSERT INTO api_tokens (id, workspace_id, user_id, name, secret_hash, scopes, agent, \
           created_at, expires_at) VALUES (?1, ?2, ?3, 'n', ?4, '[]', 0, ?5, ?6)",
        &[
            t(&tok),
            t(&ws),
            t(&usr),
            b(n),
            Value::Int(T0),
            Value::Int(T0 + 1),
        ],
    );
    db.exec(
        "INSERT INTO api_audit (id, workspace_id, created_at, actor_type, actor_id, operation, \
           dry_run, outcome, request_id, ip, user_agent) \
         VALUES (?1, ?2, ?3, 'user', ?4, 'tokens.create', 0, 'succeeded', 'req_x', '192.0.2.1', 'ua')",
        &[t(&format!("aud_{n}")), t(&ws), Value::Int(T0), t(&usr)],
    );
    db.exec(
        "INSERT INTO api_idempotency (workspace_id, key, fingerprint, claimed_at, state) \
         VALUES (?1, 'k', ?2, ?3, 'pending')",
        &[t(&ws), b(n), Value::Int(T0)],
    );
    db.exec(
        "INSERT INTO api_deletion_requests (workspace_id, id, user_id, requested_at, confirm_by) \
         VALUES (?1, ?2, ?3, ?4, ?5)",
        &[
            t(&ws),
            t(&format!("del_{n}")),
            t(&usr),
            Value::Int(T0),
            Value::Int(T0 + 1),
        ],
    );
    for key in [
        format!("ws:{ws}"),
        format!("cred:{tok}"),
        format!("cred:console:{ws}:{usr}"),
    ] {
        db.exec(
            "INSERT INTO api_rate_limits (key, policy, tat) VALUES (?1, 'p', ?2)",
            &[t(&key), Value::Int(T0)],
        );
    }
    (usr, ws)
}

fn whole(db: &SqliteDb) -> Vec<(String, u64)> {
    ALL.iter()
        .map(|t| {
            let n = db.rows(&format!("SELECT COUNT(*) AS n FROM {t}"), &[])[0]
                .u64("n")
                .unwrap();
            ((*t).to_owned(), n)
        })
        .collect()
}

fn audit(target: Option<String>) -> AuditRow {
    AuditRow {
        id: "aud_erase".into(),
        workspace_id: OPERATOR_SCOPE.into(),
        operation: fixture::OPERATION,
        request_id: "req_erase".into(),
        at_ms: 1,
        target,
        outcome: "succeeded",
        status: Some(200),
        code: None,
    }
}

fn found(db: &SqliteDb, key: &str) -> Found {
    block_on(fixture::find(db, key)).unwrap()
}

fn the_fixture(db: &SqliteDb) -> fixture::Fixture {
    match found(db, &fixture_address()) {
        Found::Fixture(f) => f,
        other => panic!("{other:?}"),
    }
}

#[test]
fn only_fixture_addresses_are_looked_up() {
    let db = SqliteDb::new();
    account(&db, 1, &person_address());
    let before = whole(&db);
    assert_eq!(found(&db, &person_address()), Found::NotFixture);
    for key in [
        at("a", "fixtures.kofra.invalid.example.com"),
        at("a", "xfixtures.kofra.invalid"),
        at("fixtures.kofra.invalid", "example.com"),
        at("a", "sub.fixtures.kofra.invalid"),
        at("a", "fixtures.kofra.invalid."),
    ] {
        assert_eq!(found(&db, &key), Found::NotFixture, "{key}");
    }
    assert_eq!(found(&db, &fixture_address()), Found::Missing);
    assert_eq!(whole(&db), before);
}

#[test]
fn the_erase_removes_every_fixture_row_and_nothing_else() {
    let db = SqliteDb::new();
    let (person, person_ws) = account(&db, 1, &person_address());
    let empty = whole(&db);
    let (usr, ws) = account(&db, 2, &fixture_address());
    let f = the_fixture(&db);
    assert_eq!(f.user_id, usr);
    assert_eq!(f.workspaces.len(), 1);
    assert_eq!(f.workspaces[0].id, ws);
    assert_eq!(f.tokens, vec![format!("tok_{:026}", 2)]);

    let before = block_on(fixture::counts(&db, &f)).unwrap();
    assert_eq!(before.len(), TABLES.len());
    for (table, n) in &before {
        let want = match *table {
            "api_rate_limits" => 3,
            _ => 1,
        };
        assert_eq!(*n, want, "{table}");
    }

    block_on(fixture::erase(&db, &f, &audit(Some(usr.clone())))).unwrap();

    let after = block_on(fixture::counts(&db, &f)).unwrap();
    assert!(after.iter().all(|(_, n)| *n == 0), "{after:?}");
    let mut now = whole(&db);
    for (table, n) in &mut now {
        if table == "api_audit" {
            *n -= 1;
        }
    }
    assert_eq!(now, empty);
    let rows = db.rows(
        "SELECT (SELECT COUNT(*) FROM account_users WHERE id = ?1) AS u, \
           (SELECT COUNT(*) FROM api_workspaces WHERE id = ?2) AS w",
        &[t(&person), t(&person_ws)],
    );
    assert_eq!(rows[0].u64("u").unwrap(), 1);
    assert_eq!(rows[0].u64("w").unwrap(), 1);
    assert_eq!(found(&db, &fixture_address()), Found::Missing);

    let a = &db.rows(
        "SELECT workspace_id, actor_type, actor_id, credential_id, operation, target, \
           outcome, status, ip, user_agent FROM api_audit WHERE id = 'aud_erase'",
        &[],
    )[0];
    assert_eq!(a.text("workspace_id").unwrap(), OPERATOR_SCOPE);
    assert_eq!(a.text("actor_type").unwrap(), "token");
    assert_eq!(a.opt_text("actor_id").unwrap(), None);
    assert_eq!(a.text("credential_id").unwrap(), "operator");
    assert_eq!(a.text("operation").unwrap(), "operator.fixtures.erase");
    assert_eq!(a.opt_text("target").unwrap(), Some(usr));
    assert_eq!(a.text("outcome").unwrap(), "succeeded");
    assert_eq!(a.u64("status").unwrap(), 200);
    assert_eq!(a.opt_text("ip").unwrap(), None);
    assert_eq!(a.opt_text("user_agent").unwrap(), None);
}

#[test]
fn a_fixture_without_a_workspace_is_erased() {
    let db = SqliteDb::new();
    let empty = whole(&db);
    account(&db, 2, &fixture_address());
    for sql in [
        "DELETE FROM api_rate_limits",
        "DELETE FROM api_tokens",
        "DELETE FROM api_audit",
        "DELETE FROM api_idempotency",
        "DELETE FROM api_deletion_requests",
        "DELETE FROM account_provisioning",
        "DELETE FROM api_members",
        "DELETE FROM api_workspaces",
    ] {
        db.exec(sql, &[]);
    }
    let f = the_fixture(&db);
    assert!(f.workspaces.is_empty());
    block_on(fixture::erase(&db, &f, &audit(Some(f.user_id.clone())))).unwrap();
    assert!(
        block_on(fixture::counts(&db, &f))
            .unwrap()
            .iter()
            .all(|(_, n)| *n == 0)
    );
    let mut now = whole(&db);
    for (table, n) in &mut now {
        if table == "api_audit" {
            *n -= 1;
        }
    }
    assert_eq!(now, empty);
}

#[test]
fn a_workspace_with_another_member_is_not_a_fixture() {
    let db = SqliteDb::new();
    let (person, _) = account(&db, 1, &person_address());
    let (_, ws) = account(&db, 2, &fixture_address());
    db.exec(
        "INSERT INTO api_members (workspace_id, user_id, role, status, created_at) \
         VALUES (?1, ?2, 'viewer', 'disabled', ?3)",
        &[t(&ws), t(&person), Value::Int(T0)],
    );
    assert_eq!(found(&db, &fixture_address()), Found::Shared);
}

#[test]
fn a_member_added_after_the_lookup_rolls_the_whole_erase_back() {
    let db = SqliteDb::new();
    let (person, _) = account(&db, 1, &person_address());
    let (_, ws) = account(&db, 2, &fixture_address());
    let f = the_fixture(&db);
    db.exec(
        "INSERT INTO api_members (workspace_id, user_id, role, status, created_at) \
         VALUES (?1, ?2, 'viewer', 'active', ?3)",
        &[t(&ws), t(&person), Value::Int(T0)],
    );
    let before = whole(&db);
    assert!(block_on(fixture::erase(&db, &f, &audit(None))).is_err());
    assert_eq!(whole(&db), before);
}

#[test]
fn a_workspace_made_after_the_lookup_stops_the_erase_until_a_repeat() {
    let db = SqliteDb::new();
    let (usr, _) = account(&db, 2, &fixture_address());
    let f = the_fixture(&db);
    let late = "ws_late00000000000000000000000";
    db.exec(
        "INSERT INTO api_workspaces (id, state, created_at) VALUES (?1, 'setting_up', ?2)",
        &[t(late), Value::Int(T0)],
    );
    db.exec(
        "INSERT INTO api_members (workspace_id, user_id, role, status, created_at) \
         VALUES (?1, ?2, 'owner', 'active', ?3)",
        &[t(late), t(&usr), Value::Int(T0)],
    );
    let before = whole(&db);
    assert!(block_on(fixture::reserve(&db, &f, 1, None)).is_err());
    assert!(block_on(fixture::erase(&db, &f, &audit(None))).is_err());
    assert_eq!(whole(&db), before);
    let again = the_fixture(&db);
    assert_eq!(again.workspaces.len(), 2);
    block_on(fixture::reserve(&db, &again, 1, None)).unwrap();
    block_on(fixture::erase(&db, &again, &audit(None))).unwrap();
    assert_eq!(found(&db, &fixture_address()), Found::Missing);
}

#[test]
fn an_address_that_left_the_domain_after_the_lookup_stops_both_batches() {
    let db = SqliteDb::new();
    let (usr, _) = account(&db, 2, &fixture_address());
    let f = the_fixture(&db);
    db.exec(
        "UPDATE account_users SET email = ?2, email_key = ?2 WHERE id = ?1",
        &[t(&usr), t(&at("moved", "example.com"))],
    );
    let before = whole(&db);
    assert!(block_on(fixture::reserve(&db, &f, 1, None)).is_err());
    assert!(block_on(fixture::erase(&db, &f, &audit(None))).is_err());
    assert_eq!(whole(&db), before);
}

#[test]
fn a_tenant_set_after_the_lookup_stops_both_batches() {
    let db = SqliteDb::new();
    let (_, ws) = account(&db, 2, &fixture_address());
    db.exec(
        "UPDATE api_workspaces SET tenant_id = NULL, state = 'setting_up' WHERE id = ?1",
        &[t(&ws)],
    );
    let f = the_fixture(&db);
    db.exec(
        "UPDATE api_workspaces SET tenant_id = 't_late000000000000', state = 'active' WHERE id = ?1",
        &[t(&ws)],
    );
    let before = whole(&db);
    assert!(block_on(fixture::reserve(&db, &f, 1, None)).is_err());
    assert!(block_on(fixture::erase(&db, &f, &audit(None))).is_err());
    assert_eq!(whole(&db), before);
}

#[test]
fn reserving_stops_the_fixture_and_nothing_else() {
    let db = SqliteDb::new();
    let (person, person_ws) = account(&db, 1, &person_address());
    let (usr, ws) = account(&db, 2, &fixture_address());
    let f = the_fixture(&db);
    block_on(fixture::reserve(&db, &f, 7, None)).unwrap();
    let r = &db.rows(
        "SELECT (SELECT COUNT(*) FROM account_sessions WHERE user_id = ?1) AS fs, \
           (SELECT revoked_at FROM api_tokens WHERE workspace_id = ?2) AS ft, \
           (SELECT state FROM api_workspaces WHERE id = ?2) AS fw, \
           (SELECT COUNT(*) FROM account_sessions WHERE user_id = ?3) AS ps, \
           (SELECT revoked_at FROM api_tokens WHERE workspace_id = ?4) AS pt, \
           (SELECT state FROM api_workspaces WHERE id = ?4) AS pw",
        &[t(&usr), t(&ws), t(&person), t(&person_ws)],
    )[0];
    assert_eq!(r.u64("fs").unwrap(), 0);
    assert_eq!(r.opt_u64("ft").unwrap(), Some(7));
    assert_eq!(r.text("fw").unwrap(), "closed");
    assert_eq!(r.u64("ps").unwrap(), 1);
    assert_eq!(r.opt_u64("pt").unwrap(), None);
    assert_eq!(r.text("pw").unwrap(), "active");
    block_on(fixture::reserve(&db, &f, 8, None)).unwrap();
}

#[test]
fn a_refusal_is_recorded_without_personal_data() {
    let db = SqliteDb::new();
    let mut a = audit(None);
    a.outcome = "refused";
    a.status = Some(403);
    a.code = Some("fixture_required");
    block_on(fixture::record(&db, &a)).unwrap();
    let r = &db.rows(
        "SELECT workspace_id, target, code, ip, user_agent FROM api_audit",
        &[],
    )[0];
    assert_eq!(r.text("workspace_id").unwrap(), OPERATOR_SCOPE);
    assert_eq!(r.opt_text("target").unwrap(), None);
    assert_eq!(r.text("code").unwrap(), "fixture_required");
    assert_eq!(r.opt_text("ip").unwrap(), None);
}

#[test]
fn a_workspace_with_billing_records_rolls_the_whole_erase_back() {
    let db = SqliteDb::new();
    let (_, ws) = account(&db, 2, &fixture_address());
    db.exec(
        "INSERT INTO billing_accounts (workspace_id) VALUES (?1)",
        &[t(&ws)],
    );
    let f = the_fixture(&db);
    assert!(f.billing);
    let before = whole(&db);
    assert!(block_on(fixture::reserve(&db, &f, 1, None)).is_err());
    assert!(block_on(fixture::erase(&db, &f, &audit(None))).is_err());
    assert_eq!(whole(&db), before);
    db.exec("DELETE FROM billing_accounts", &[]);
    block_on(fixture::reserve(&db, &f, 1, None)).unwrap();
    block_on(fixture::erase(&db, &f, &audit(None))).unwrap();
}

mod operator_request {

    use kofra_api_core::{
        memory::Memory,
        ports::{Acting, Storage, StorageError},
    };
    use kofra_store::fixture::{Reply, run};
    use serde_json::json;

    use super::*;

    const TENANT: &str = "t_0000000000000002";

    fn call(db: &SqliteDb, m: &Memory, email: &str) -> Reply {
        let body = serde_json::to_vec(&json!({ "email": email })).unwrap();
        block_on(run(db, Some(&m.storage), &*m.env, "req_test", &body))
    }

    fn erase(db: &SqliteDb, m: &Memory, email: &str) -> Reply {
        let first = call(db, m, email);
        if first.status != 202 {
            return first;
        }
        m.env.advance(fixture::DRAIN_MS);
        call(db, m, email)
    }

    fn audit_codes(db: &SqliteDb) -> Vec<(String, Option<String>)> {
        db.rows(
            "SELECT outcome, code FROM api_audit WHERE workspace_id = ?1 ORDER BY rowid",
            &[t(OPERATOR_SCOPE)],
        )
        .iter()
        .map(|r| (r.text("outcome").unwrap(), r.opt_text("code").unwrap()))
        .collect()
    }

    fn setup() -> (SqliteDb, Memory) {
        let db = SqliteDb::new();
        let m = Memory::new(1_764_547_200_000);
        m.storage.add_tenant(TENANT);
        (db, m)
    }

    #[test]
    fn a_persons_account_is_refused_and_untouched() {
        let (db, m) = setup();
        account(&db, 1, &person_address());
        let before = whole(&db);
        for email in [
            person_address(),
            at("Person", "Example.com"),
            at("person", "fixtures.kofra.invalid.example.com"),
        ] {
            let r = erase(&db, &m, &email);
            assert_eq!(r.status, 403, "{email}");
            assert_eq!(r.body, json!({ "error": "fixture_required" }));
        }
        let mut now = whole(&db);
        for (table, n) in &mut now {
            if table == "api_audit" {
                assert_eq!(*n, before.iter().find(|(t, _)| t == table).unwrap().1 + 3);
                *n -= 3;
            }
        }
        assert_eq!(now, before);
        assert_eq!(
            audit_codes(&db),
            vec![("refused".to_owned(), Some("fixture_required".to_owned())); 3]
        );
    }

    #[test]
    fn a_malformed_body_is_refused_before_anything_is_read() {
        let (db, m) = setup();
        for body in [
            &b""[..],
            b"{}",
            b"[]",
            br#"{"email": 1}"#,
            &serde_json::to_vec(&json!({ "email": fixture_address(), "force": true })).unwrap(),
            br#"{"email": "not an address"}"#,
        ] {
            let r = block_on(run(&db, Some(&m.storage), &*m.env, "req_test", body));
            assert_eq!(r.status, 400);
            assert_eq!(r.body, json!({ "error": "invalid_request" }));
        }
        assert!(audit_codes(&db).is_empty());
    }

    #[test]
    fn a_missing_fixture_is_not_found() {
        let (db, m) = setup();
        let r = erase(&db, &m, &fixture_address());
        assert_eq!(r.status, 404);
        assert_eq!(
            audit_codes(&db),
            vec![("refused".to_owned(), Some("fixture_not_found".to_owned()))]
        );
    }

    #[test]
    fn an_invite_whose_sign_up_never_happened_is_erased() {
        let (db, m) = setup();
        account(&db, 1, &person_address());
        for (n, key) in [(1, fixture_address()), (2, fixture_address())] {
            db.exec(
                "INSERT INTO account_invites (id, token_hash, email_key, created_at, expires_at) \
                 VALUES (?1, ?2, ?3, 1, 2)",
                &[
                    t(&format!("inv_smoke_{n}")),
                    Value::Blob(vec![40 + n; 32]),
                    t(&key),
                ],
            );
        }
        let before = whole(&db);
        let r = call(&db, &m, &fixture_address());
        assert_eq!(r.status, 200, "{}", r.body);
        assert_eq!(r.body["complete"], json!(true));
        assert_eq!(
            r.body["tables"],
            json!([{ "table": "account_invites", "before": 2, "after": 0 }])
        );
        let mut now = whole(&db);
        for (table, n) in &mut now {
            match table.as_str() {
                "account_invites" => *n += 2,
                "api_audit" => *n -= 1,
                _ => {}
            }
        }
        assert_eq!(now, before, "only the fixture's invites went");
        assert_eq!(audit_codes(&db), vec![("succeeded".to_owned(), None)]);
        assert_eq!(call(&db, &m, &fixture_address()).status, 404);
    }

    #[test]
    fn an_invite_is_kept_and_the_refusal_recorded_once_its_account_exists() {
        let db = SqliteDb::new();
        account(&db, 2, &fixture_address());
        let a = audit(None);
        let r = block_on(fixture::erase_invites(&db, &fixture_address(), &a)).unwrap();
        assert_eq!(r, fixture::InviteErase::AccountExists { invites: 1 });
        let row = &db.rows(
            "SELECT outcome, status, code FROM api_audit WHERE id = ?1",
            &[t(&a.id)],
        )[0];
        assert_eq!(row.text("outcome").unwrap(), "refused");
        assert_eq!(row.u64("status").unwrap(), 409);
        assert_eq!(row.text("code").unwrap(), "fixture_changed");
        let left = db.rows(
            "SELECT COUNT(*) AS n FROM account_invites WHERE email_key = ?1",
            &[t(&fixture_address())],
        )[0]
        .u64("n")
        .unwrap();
        assert_eq!(left, 1);
        assert!(block_on(fixture::erase_invites(&db, &person_address(), &a)).is_err());
    }

    #[test]
    fn a_second_overlapping_invite_erase_finds_nothing() {
        let db = SqliteDb::new();
        db.exec(
            "INSERT INTO account_invites (id, token_hash, email_key, created_at, expires_at) \
             VALUES ('inv_smoke_1', ?1, ?2, 1, 2)",
            &[Value::Blob(vec![41; 32]), t(&fixture_address())],
        );
        let mut a = audit(None);
        let first = block_on(fixture::erase_invites(&db, &fixture_address(), &a)).unwrap();
        assert_eq!(
            first,
            fixture::InviteErase::Erased {
                before: 1,
                after: 0
            }
        );
        a.id = "aud_second".into();
        let second = block_on(fixture::erase_invites(&db, &fixture_address(), &a)).unwrap();
        assert_eq!(second, fixture::InviteErase::None);
        let n = db.rows("SELECT COUNT(*) AS n FROM api_audit", &[])[0]
            .u64("n")
            .unwrap();
        assert_eq!(n, 1);
    }

    #[test]
    fn the_answer_counts_every_table_before_and_after() {
        let (db, m) = setup();
        let (usr, ws) = account(&db, 2, &fixture_address());
        let email = at("Smoke-1", "Fixtures.Kofra.Invalid");
        let first = call(&db, &m, &email);
        assert_eq!(first.status, 202, "{}", first.body);
        assert_eq!(first.body["status"], json!("draining"));
        assert_eq!(
            first.body["retry_after"],
            json!(fixture::DRAIN_MS.div_ceil(1000))
        );
        for (row, name) in first.body["tables"].as_array().unwrap().iter().zip(TABLES) {
            assert_eq!(row["table"], json!(name));
            assert!(row["before"].as_u64().unwrap() >= 1, "{row}");
        }
        m.env.advance(fixture::DRAIN_MS);
        let r = call(&db, &m, &email);
        assert_eq!(r.status, 200, "{}", r.body);
        assert_eq!(r.body["complete"], json!(true));
        assert_eq!(r.body["user_id"], json!(usr));
        assert_eq!(r.body["workspaces"], json!([ws]));
        assert_eq!(
            r.body["storage"],
            json!({ "keys_revoked": 0, "keys_left": 0, "buckets": 0, "tenants_retained": 1 })
        );
        let tables = r.body["tables"].as_array().unwrap();
        assert_eq!(tables.len(), TABLES.len());
        for (row, name) in tables.iter().zip(TABLES) {
            assert_eq!(row["table"], json!(name));
            if name != "account_sessions" {
                assert!(row["before"].as_u64().unwrap() >= 1, "{row}");
            }
            assert_eq!(row["after"], json!(0), "{row}");
        }
        assert_eq!(
            audit_codes(&db),
            vec![
                ("succeeded".to_owned(), None),
                ("succeeded".to_owned(), None)
            ]
        );
        assert_eq!(call(&db, &m, &fixture_address()).status, 404);
    }

    #[test]
    fn nothing_is_erased_until_the_drain_has_passed() {
        let (db, m) = setup();
        account(&db, 2, &fixture_address());
        assert_eq!(call(&db, &m, &fixture_address()).status, 202);
        let stopped = whole(&db);
        m.env.advance(fixture::DRAIN_MS - 1_000);
        let early = call(&db, &m, &fixture_address());
        assert_eq!(early.status, 202);
        assert_eq!(early.body["retry_after"], json!(1));
        assert_eq!(whole(&db), stopped);
        m.env.advance(1_000);
        assert_eq!(call(&db, &m, &fixture_address()).status, 200);
    }

    #[test]
    fn a_workspace_made_after_the_stop_starts_the_drain_again() {
        let (db, m) = setup();
        let (usr, _) = account(&db, 2, &fixture_address());
        assert_eq!(call(&db, &m, &fixture_address()).status, 202);
        m.env.advance(fixture::DRAIN_MS);
        let late = "ws_late00000000000000000000000";
        db.exec(
            "INSERT INTO api_workspaces (id, state, created_at) VALUES (?1, 'setting_up', ?2)",
            &[t(late), Value::Int(T0)],
        );
        db.exec(
            "INSERT INTO api_members (workspace_id, user_id, role, status, created_at) \
             VALUES (?1, ?2, 'owner', 'active', ?3)",
            &[t(late), t(&usr), Value::Int(T0)],
        );
        let r = call(&db, &m, &fixture_address());
        assert_eq!(r.status, 202, "{}", r.body);
        assert_eq!(
            r.body["retry_after"],
            json!(fixture::DRAIN_MS.div_ceil(1000))
        );
        let state = &db.rows("SELECT state FROM api_workspaces WHERE id = ?1", &[t(late)])[0];
        assert_eq!(state.text("state").unwrap(), "closed");
        assert_eq!(call(&db, &m, &fixture_address()).status, 202);
        m.env.advance(fixture::DRAIN_MS);
        let done = call(&db, &m, &fixture_address());
        assert_eq!(done.status, 200, "{}", done.body);
        assert_eq!(done.body["workspaces"].as_array().unwrap().len(), 2);
    }

    #[test]
    fn keys_the_workspace_log_names_are_revoked_again() {
        let (db, m) = setup();
        let (usr, ws) = account(&db, 2, &fixture_address());
        let acting = Acting {
            tenant: TENANT,
            principal: &usr,
            idempotency_key: None,
            confirmation: None,
        };
        let half = block_on(m.storage.create_key(acting, Some("half"), &[]))
            .unwrap()
            .id
            .to_string();
        block_on(m.storage.revoke_key(acting, &half)).unwrap();
        for (n, (op, target)) in [
            ("keys.create", half.as_str()),
            ("keys.revoke", "AKgone"),
            ("keys.rotate", "AKrotated"),
        ]
        .into_iter()
        .enumerate()
        {
            db.exec(
                "INSERT INTO api_audit (id, workspace_id, created_at, actor_type, operation, \
                   target, dry_run, outcome, request_id) \
                 VALUES (?1, ?2, 1, 'user', ?3, ?4, 0, 'failed', 'req_x')",
                &[t(&format!("aud_key{n}")), t(&ws), t(op), t(target)],
            );
        }
        let r = erase(&db, &m, &fixture_address());
        assert_eq!(r.status, 200, "{}", r.body);
        assert_eq!(r.body["storage"]["keys_revoked"], json!(3));
    }

    #[test]
    fn without_the_storage_plane_a_tenant_refuses_and_none_erases() {
        use kofra_api_core::memory::MemoryStorage;
        let (db, m) = setup();
        let (_, ws) = account(&db, 2, &fixture_address());
        let body = serde_json::to_vec(&json!({ "email": fixture_address() })).unwrap();
        let go = || {
            block_on(run::<_, MemoryStorage, _>(
                &db, None, &*m.env, "req_test", &body,
            ))
        };
        assert_eq!(go().status, 202);
        m.env.advance(fixture::DRAIN_MS);
        let stopped = whole(&db);
        let r = go();
        assert_eq!(r.status, 409);
        assert_eq!(r.body, json!({ "error": "fixture_storage_unreachable" }));
        let mut now = whole(&db);
        for (table, n) in &mut now {
            if table == "api_audit" {
                *n -= 1;
            }
        }
        assert_eq!(now, stopped);
        db.exec(
            "UPDATE api_workspaces SET tenant_id = NULL WHERE id = ?1",
            &[t(&ws)],
        );
        let done = go();
        assert_eq!(done.status, 200, "{}", done.body);
    }

    #[test]
    fn refused_or_dry_run_key_rows_are_not_revoked_and_many_are_taken_in_pages() {
        let (db, m) = setup();
        let (_, ws) = account(&db, 2, &fixture_address());
        let log = |n: usize, outcome: &str, dry: i64| {
            db.exec(
                "INSERT INTO api_audit (id, workspace_id, created_at, actor_type, operation, \
                   target, dry_run, outcome, request_id) \
                 VALUES (?1, ?2, 1, 'token', 'keys.revoke', ?3, ?4, ?5, 'req_x')",
                &[
                    t(&format!("aud_{outcome}{dry}{n}")),
                    t(&ws),
                    t(&format!("AK{outcome}{dry}{n}")),
                    Value::Int(dry),
                    t(outcome),
                ],
            );
        };
        for n in 0..300 {
            log(n, "refused", 0);
            log(n, "succeeded", 1);
        }
        for n in 0..150 {
            log(n, "failed", 0);
        }
        assert_eq!(call(&db, &m, &fixture_address()).status, 202);
        m.env.advance(fixture::DRAIN_MS);
        let mut revoked = 0;
        let mut last = call(&db, &m, &fixture_address());
        for _ in 0..5 {
            if last.status != 202 {
                break;
            }
            assert_eq!(last.body["status"], json!("revoking"), "{}", last.body);
            last = call(&db, &m, &fixture_address());
            revoked += 1;
        }
        assert_eq!(last.status, 200, "{}", last.body);
        assert!(revoked >= 1, "the log took more than one request");
        let sent = db.rows(
            "SELECT COUNT(*) AS n FROM api_audit WHERE operation = ?1",
            &[t(fixture::REVOKE_KEY)],
        )[0]
        .u64("n")
        .unwrap();
        assert_eq!(sent, 0, "erased with the workspace's log");
    }

    #[test]
    fn a_failed_revoke_is_tried_again() {
        let (db, m) = setup();
        let (usr, _) = account(&db, 2, &fixture_address());
        let acting = Acting {
            tenant: TENANT,
            principal: &usr,
            idempotency_key: None,
            confirmation: None,
        };
        block_on(m.storage.create_key(acting, Some("a"), &[])).unwrap();
        assert_eq!(call(&db, &m, &fixture_address()).status, 202);
        m.env.advance(fixture::DRAIN_MS);
        m.storage.fail_skip.set(2);
        m.storage
            .fail_next
            .set(Some(StorageError::Unavailable { retry_after: 1 }));
        let r = call(&db, &m, &fixture_address());
        assert_eq!(r.status, 200, "{}", r.body);
        assert_eq!(r.body["storage"]["keys_revoked"], json!(1));
        assert!(
            block_on(m.storage.keys(TENANT, None, 10))
                .unwrap()
                .items
                .is_empty()
        );
    }

    #[test]
    fn a_key_still_listed_after_its_revocation_erases_nothing() {
        let (db, m) = setup();
        let (usr, _) = account(&db, 2, &fixture_address());
        let acting = Acting {
            tenant: TENANT,
            principal: &usr,
            idempotency_key: None,
            confirmation: None,
        };
        block_on(m.storage.create_key(acting, Some("a"), &[])).unwrap();
        assert_eq!(call(&db, &m, &fixture_address()).status, 202);
        m.env.advance(fixture::DRAIN_MS);
        m.storage.fail_skip.set(2);
        m.storage.fail_next.set(Some(StorageError::KeyNotFound));
        let r = call(&db, &m, &fixture_address());
        assert_eq!(
            (r.status, &r.body),
            (409, &json!({ "error": "fixture_erase_incomplete" })),
            "nothing is erased while storage still holds a key"
        );
        assert_ne!(found(&db, &fixture_address()), Found::Missing);
    }

    #[test]
    fn a_tenant_with_a_bucket_is_refused_and_nothing_is_erased() {
        let (db, m) = setup();
        account(&db, 2, &fixture_address());
        m.storage.add_bucket(TENANT, "kept", 0, 0);
        assert_eq!(call(&db, &m, &fixture_address()).status, 202);
        m.env.advance(fixture::DRAIN_MS);
        let stopped = whole(&db);
        let r = call(&db, &m, &fixture_address());
        assert_eq!(r.status, 409);
        assert_eq!(r.body, json!({ "error": "fixture_storage_not_empty" }));
        let mut now = whole(&db);
        for (table, n) in &mut now {
            if table == "api_audit" {
                *n -= 1;
            }
        }
        assert_eq!(now, stopped);
        let page = block_on(m.storage.buckets(TENANT, None, 10)).unwrap();
        assert_eq!(page.items.len(), 1);
    }

    #[test]
    fn every_access_key_is_revoked_before_the_rows_go() {
        let (db, m) = setup();
        let (usr, _) = account(&db, 2, &fixture_address());
        let acting = Acting {
            tenant: TENANT,
            principal: &usr,
            idempotency_key: None,
            confirmation: None,
        };
        for name in ["a", "b"] {
            block_on(m.storage.create_key(acting, Some(name), &[])).unwrap();
        }
        assert_eq!(
            block_on(m.storage.keys(TENANT, None, 10))
                .unwrap()
                .items
                .len(),
            2
        );
        let r = erase(&db, &m, &fixture_address());
        assert_eq!(r.status, 200, "{}", r.body);
        assert_eq!(r.body["storage"]["keys_revoked"], json!(2));
        let live = block_on(m.storage.keys(TENANT, None, 10)).unwrap().items;
        assert!(live.is_empty(), "{live:?}");
    }

    #[test]
    fn a_refused_erase_revokes_no_key() {
        let (db, m) = setup();
        let (usr, ws) = account(&db, 2, &fixture_address());
        db.exec(
            "INSERT INTO billing_accounts (workspace_id) VALUES (?1)",
            &[t(&ws)],
        );
        let acting = Acting {
            tenant: TENANT,
            principal: &usr,
            idempotency_key: None,
            confirmation: None,
        };
        block_on(m.storage.create_key(acting, Some("kept"), &[])).unwrap();
        let r = erase(&db, &m, &fixture_address());
        assert_eq!(r.status, 409);
        assert_eq!(r.body, json!({ "error": "fixture_not_erasable" }));
        assert_eq!(
            block_on(m.storage.keys(TENANT, None, 10))
                .unwrap()
                .items
                .len(),
            1,
            "the key is still live"
        );
        let state = &db.rows("SELECT state FROM api_workspaces WHERE id = ?1", &[t(&ws)])[0];
        assert_eq!(state.text("state").unwrap(), "active");
    }

    #[test]
    fn storage_that_cannot_answer_leaves_every_row() {
        let (db, m) = setup();
        account(&db, 2, &fixture_address());
        assert_eq!(call(&db, &m, &fixture_address()).status, 202);
        m.env.advance(fixture::DRAIN_MS);
        let stopped = whole(&db);
        m.storage
            .fail_next
            .set(Some(StorageError::Unavailable { retry_after: 1 }));
        let r = call(&db, &m, &fixture_address());
        assert_eq!(r.status, 503);
        assert_eq!(r.body, json!({ "error": "service_unavailable" }));
        assert_eq!(whole(&db), stopped);
        assert_eq!(call(&db, &m, &fixture_address()).status, 200);
    }

    #[test]
    fn a_shared_workspace_is_refused() {
        let (db, m) = setup();
        let (person, _) = account(&db, 1, &person_address());
        let (_, ws) = account(&db, 2, &fixture_address());
        db.exec(
            "INSERT INTO api_members (workspace_id, user_id, role, status, created_at) \
             VALUES (?1, ?2, 'viewer', 'active', ?3)",
            &[t(&ws), t(&person), Value::Int(T0)],
        );
        let before = whole(&db);
        let r = erase(&db, &m, &fixture_address());
        assert_eq!(r.status, 409);
        assert_eq!(r.body, json!({ "error": "fixture_workspace_shared" }));
        let mut now = whole(&db);
        for (table, n) in &mut now {
            if table == "api_audit" {
                *n -= 1;
            }
        }
        assert_eq!(now, before);
    }

    #[test]
    fn an_erased_smoke_tenant_skips_logged_and_pending_key_revocations() {
        let (db, m) = setup();
        let (_, ws) = account(&db, 2, &fixture_address());
        m.storage.smoke_erased.set(Some(1));
        for n in 0..250 {
            db.exec(
                "INSERT INTO api_audit (id, workspace_id, created_at, actor_type, operation, \
                   target, dry_run, outcome, request_id) \
                 VALUES (?1, ?2, 1, 'user', 'keys.create', ?3, 0, 'succeeded', 'req_x')",
                &[
                    t(&format!("aud_smoke{n}")),
                    t(&ws),
                    t(&format!("AKsmoke{n}")),
                ],
            );
        }
        db.exec(
            "INSERT INTO api_audit (id, workspace_id, created_at, actor_type, operation, \
               target, dry_run, outcome, request_id) \
             VALUES ('aud_prior_rev', ?1, 1, 'token', ?2, 'AKprior', 0, 'pending', 'req_x')",
            &[t(&ws), t(fixture::REVOKE_KEY)],
        );
        assert_eq!(call(&db, &m, &fixture_address()).status, 202);
        m.env.advance(fixture::DRAIN_MS);
        let done = call(&db, &m, &fixture_address());
        assert_eq!(done.status, 200, "{}", done.body);
        assert_eq!(done.body["storage"]["keys_revoked"], json!(0));
        assert_eq!(
            done.body["storage"]["smoke_tenants"],
            json!({ "before": 1, "after": 0 })
        );
        assert_eq!(done.body["complete"], json!(true));
    }
}

#[test]
fn a_request_under_way_cannot_give_an_erased_fixture_a_workspace() {
    use kofra_account::{
        model::{MemberRecord, Role, WorkspaceRecord, WorkspaceState},
        ports::Store,
    };
    let db = std::rc::Rc::new(SqliteDb::new());
    let (usr, _) = account(&db, 2, &fixture_address());
    let f = the_fixture(&db);
    block_on(fixture::reserve(&*db, &f, 1, None)).unwrap();
    block_on(fixture::erase(&*db, &f, &audit(None))).unwrap();
    let store = kofra_store::account::SqlStore::new(std::rc::Rc::clone(&db));
    let id = "ws_late00000000000000000000000";
    let ws = WorkspaceRecord {
        id: id.into(),
        name: "W".into(),
        tenant_id: None,
        state: WorkspaceState::SettingUp,
        provision_tried_at: Some(1),
        created_at: 1,
    };
    let owner = MemberRecord {
        workspace_id: id.into(),
        user_id: usr,
        role: Role::Owner,
        active: true,
        created_at: 1,
    };
    assert_eq!(
        block_on(store.insert_workspace(&ws, &owner, 5, None)).unwrap(),
        kofra_account::ports::InsertWorkspace::LimitReached
    );
    let n = db.rows("SELECT COUNT(*) AS n FROM api_workspaces", &[])[0]
        .u64("n")
        .unwrap();
    assert_eq!(n, 0);
}

#[test]
fn a_revocation_recorded_by_an_earlier_attempt_is_found_again() {
    let db = SqliteDb::new();
    let (_, ws) = account(&db, 2, &fixture_address());
    let f = the_fixture(&db);
    let mut row = audit(Some("key-1".into()));
    row.workspace_id = ws.clone();
    row.operation = fixture::REVOKE_KEY;
    row.outcome = "pending";
    row.status = None;
    let first = block_on(fixture::pending_keys(&db, &f, &[row])).unwrap();
    assert_eq!(first, vec![(ws.clone(), "key-1".to_owned())]);
    let again = block_on(fixture::pending_keys(&db, &f, &[])).unwrap();
    assert_eq!(again, first);
    block_on(fixture::revoked(&db, &ws, "key-1")).unwrap();
    assert!(
        block_on(fixture::pending_keys(&db, &f, &[]))
            .unwrap()
            .is_empty()
    );
    db.exec(
        "UPDATE account_users SET email_key = 'moved' WHERE id = ?1",
        &[t(&f.user_id)],
    );
    let mut late = audit(Some("key-2".into()));
    late.id = "aud_late".into();
    late.workspace_id = ws.clone();
    late.operation = fixture::REVOKE_KEY;
    assert!(block_on(fixture::pending_keys(&db, &f, &[late])).is_err());
    db.exec(
        "UPDATE account_users SET email_key = ?2 WHERE id = ?1",
        &[t(&f.user_id), t(&f.email_key)],
    );
    block_on(fixture::reserve(&db, &f, 1, None)).unwrap();
    block_on(fixture::erase(&db, &f, &audit(None))).unwrap();
    let left = db.rows(
        "SELECT COUNT(*) AS n FROM api_audit WHERE operation = ?1",
        &[t(fixture::REVOKE_KEY)],
    )[0]
    .u64("n")
    .unwrap();
    assert_eq!(left, 0);
    assert!(block_on(fixture::pending_keys(&db, &f, &[])).is_err());
}

#[test]
fn a_token_made_after_the_lookup_stops_the_erase_until_a_repeat() {
    let db = SqliteDb::new();
    let (usr, ws) = account(&db, 2, &fixture_address());
    let f = the_fixture(&db);
    db.exec(
        "INSERT INTO api_tokens (id, workspace_id, user_id, name, secret_hash, scopes, agent, \
           created_at, expires_at) VALUES ('tok_late', ?1, ?2, 'n', ?3, '[]', 0, 1, 2)",
        &[t(&ws), t(&usr), Value::Blob(vec![9; 32])],
    );
    db.exec(
        "INSERT INTO api_rate_limits (key, policy, tat) VALUES ('cred:tok_late', 'p', 1)",
        &[],
    );
    let before = whole(&db);
    assert!(block_on(fixture::erase(&db, &f, &audit(None))).is_err());
    assert_eq!(whole(&db), before);
    let again = the_fixture(&db);
    assert_eq!(again.tokens.len(), 2);
    block_on(fixture::reserve(&db, &again, 1, None)).unwrap();
    block_on(fixture::erase(&db, &again, &audit(None))).unwrap();
    for table in ["api_tokens", "api_rate_limits"] {
        let n = db.rows(&format!("SELECT COUNT(*) AS n FROM {table}"), &[])[0]
            .u64("n")
            .unwrap();
        assert_eq!(n, 0, "{table}");
    }
}

#[test]
fn reserve_writes_the_audit_mark_atomically_or_leaves_nothing() {
    let db = SqliteDb::new();
    let (usr, _) = account(&db, 2, &fixture_address());
    let f = the_fixture(&db);
    let mut mark = audit(Some(usr.clone()));
    mark.id = "aud_reserve_mark".into();
    mark.operation = fixture::RESERVE;
    mark.status = Some(202);

    db.exec(
        "UPDATE account_users SET email_key = 'moved@example.com' WHERE id = ?1",
        &[t(&usr)],
    );
    let before = whole(&db);
    assert!(block_on(fixture::reserve(&db, &f, 1, Some(&mark))).is_err());
    assert_eq!(whole(&db), before);

    db.exec(
        "UPDATE account_users SET email_key = ?2 WHERE id = ?1",
        &[t(&usr), t(&f.email_key)],
    );
    block_on(fixture::reserve(&db, &f, 1, Some(&mark))).unwrap();
    assert_eq!(block_on(fixture::reserved_at(&db, &f)).unwrap(), Some(1));
    let marks = db.rows(
        "SELECT id FROM api_audit WHERE id = 'aud_reserve_mark' AND operation = ?1",
        &[t(fixture::RESERVE)],
    );
    assert_eq!(marks.len(), 1);
}

#[test]
fn a_finished_audit_row_replaces_its_pending_state() {
    let db = SqliteDb::new();
    let mut pending = audit(None);
    pending.id = "aud_teardown".into();
    pending.outcome = "pending";
    pending.status = Some(202);
    block_on(fixture::record(&db, &pending)).unwrap();
    block_on(fixture::finish_audit(
        &db,
        "aud_teardown",
        "refused",
        409,
        Some("live_billing"),
    ))
    .unwrap();
    let left = |filter: &str| {
        let sql = format!("SELECT id FROM api_audit WHERE {filter}");
        db.rows(&sql, &[]).len()
    };
    assert_eq!(left("outcome = 'pending'"), 0);
    assert_eq!(
        left("outcome = 'refused' AND status = 409 AND code = 'live_billing'"),
        1
    );
    assert_eq!(left("1"), 1);
}
