#![allow(clippy::unwrap_used)]

#[path = "common/sqlite.rs"]
mod sqlite;

use std::rc::Rc;

use kofra_api_core::{
    audit::{ActorType, AuditFilter, AuditRecord, Outcome},
    cidr::IpRange,
    idempotency::{Begin, Stored},
    memory::{MemoryAudit, MemoryDirectory, MemoryIdempotency, MemoryRate},
    ports::{
        AuditStore, DeletionRequest, Directory, IdempotencyStore, MemberStatus, RateLimiter,
        TokenRecord, WorkspaceState,
    },
    ratelimit::{self, Policy},
    scope::{Role, ScopeSet},
};
use kofra_store::{
    Value,
    api::{SqlAudit, SqlDirectory, SqlIdempotency, SqlRate},
    fixture::{self, AuditRow, Fixture},
};
use pollster::block_on;
use sqlite::SqliteDb;

const T0: u64 = 1_795_082_400_000;

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_f491_4f6c_dd1d)
    }
    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
    fn pick<'a, T>(&mut self, items: &'a [T]) -> &'a T {
        &items[self.below(items.len() as u64) as usize]
    }
}

fn db() -> Rc<SqliteDb> {
    Rc::new(SqliteDb::new())
}

fn seed_directory(db: &SqliteDb, mem: &MemoryDirectory) {
    for (ws, tenant, state) in [
        ("ws_a", Some("t_a"), "active"),
        ("ws_b", None, "setting_up"),
        ("ws_c", None, "closed"),
    ] {
        db.exec(
            "INSERT INTO api_workspaces (id, tenant_id, state, created_at) VALUES (?1, ?2, ?3, 1)",
            &[ws.into(), tenant.into(), state.into()],
        );
        mem.add_workspace(
            ws,
            tenant,
            match state {
                "active" => WorkspaceState::Active,
                "setting_up" => WorkspaceState::SettingUp,
                _ => WorkspaceState::Closed,
            },
        );
    }
    for (ws, user, role, status) in [
        ("ws_a", "usr_1", Role::Owner, MemberStatus::Active),
        ("ws_a", "usr_2", Role::Viewer, MemberStatus::Disabled),
        ("ws_b", "usr_1", Role::Admin, MemberStatus::Active),
        ("ws_b", "usr_2", Role::Member, MemberStatus::Active),
    ] {
        db.exec(
            "INSERT INTO api_members (workspace_id, user_id, role, status, created_at) \
             VALUES (?1, ?2, ?3, ?4, 1)",
            &[
                ws.into(),
                user.into(),
                role.as_str().into(),
                if status == MemberStatus::Active {
                    "active"
                } else {
                    "disabled"
                }
                .into(),
            ],
        );
        mem.add_member(ws, user, role, status);
    }
}

#[test]
fn workspaces_and_members_read_back() {
    let db = db();
    let mem = MemoryDirectory::default();
    seed_directory(&db, &mem);
    let sql = SqlDirectory::new(Rc::clone(&db));
    for ws in ["ws_a", "ws_b", "ws_c", "ws_none"] {
        assert_eq!(
            block_on(sql.workspace(ws)).unwrap(),
            block_on(mem.workspace(ws)).unwrap()
        );
        for user in ["usr_1", "usr_2", "usr_3"] {
            assert_eq!(
                block_on(sql.member(ws, user)).unwrap(),
                block_on(mem.member(ws, user)).unwrap()
            );
        }
    }
}

#[test]
fn memberships_read_in_one_keyed_statement_as_the_reference() {
    let db = db();
    let mem = MemoryDirectory::default();
    seed_directory(&db, &mem);
    let rec = Rc::new(Recording {
        db: Rc::clone(&db),
        seen: Default::default(),
    });
    let sql = SqlDirectory::new(Rc::clone(&rec));
    let mut rng = Rng(7);
    db.exec(
        "INSERT INTO api_members (workspace_id, user_id, role, status, created_at) \
         VALUES ('ws_c', 'usr_1', 'owner', 'active', 1)",
        &[],
    );
    mem.add_member("ws_c", "usr_1", Role::Owner, MemberStatus::Active);
    let holders = [
        ("ws_a", "usr_1"),
        ("ws_a", "usr_2"),
        ("ws_b", "usr_1"),
        ("ws_b", "usr_2"),
        ("ws_c", "usr_1"),
    ];
    for (n, (ws, user)) in (1..).zip(holders) {
        let t = TokenRecord {
            workspace_id: ws.into(),
            user_id: user.into(),
            idempotency_key: None,
            idempotency_fingerprint: None,
            ..a_token(&mut rng, n, T0)
        };
        block_on(sql.insert_token(&t)).unwrap();
        block_on(mem.insert_token(&t)).unwrap();
    }
    assert!(block_on(sql.revoke_token("ws_a", "tok_0001", T0)).unwrap());
    assert!(block_on(mem.revoke_token("ws_a", "tok_0001", T0)).unwrap());
    let read = |f: &dyn Fn() -> String| {
        rec.seen.borrow_mut().clear();
        let what = f();
        let seen = rec.seen.borrow();
        assert_eq!(seen.len(), 1, "{what}: one statement");
        let plan = plan(&db, &seen[0]);
        assert!(!plan.contains("SCAN api_"), "{what}: {plan}");
    };
    for n in 0..=6 {
        let id = format!("tok_{n:04}");
        read(&|| {
            let got = block_on(sql.token_membership(&id)).unwrap();
            assert_eq!(got, block_on(mem.token_membership(&id)).unwrap(), "{id}");
            assert_eq!(got.is_some(), (1..=5).contains(&n), "{id}");
            id.clone()
        });
    }
    for ws in ["ws_a", "ws_b", "ws_c", "ws_none"] {
        for user in ["usr_1", "usr_2", "usr_3"] {
            read(&|| {
                assert_eq!(
                    block_on(sql.membership(ws, user)).unwrap(),
                    block_on(mem.membership(ws, user)).unwrap(),
                    "{ws} {user}"
                );
                format!("{ws} {user}")
            });
        }
    }
}

fn a_token(rng: &mut Rng, n: u32, now: u64) -> TokenRecord {
    let ws = *rng.pick(&["ws_a", "ws_b"]);
    let user = if ws == "ws_a" {
        "usr_1"
    } else {
        *rng.pick(&["usr_1", "usr_2"])
    };
    let key = *rng.pick(&[None, Some("k1"), Some("k2")]);
    TokenRecord {
        id: format!("tok_{n:04}"),
        workspace_id: ws.into(),
        user_id: user.into(),
        name: format!("token {n}"),
        secret_hash: [u8::try_from(n % 251).unwrap(); 32],
        scopes: ScopeSet::parse_names(&["buckets:read", "keys:write"]).unwrap(),
        buckets: rng
            .pick(&[None, Some(vec!["photos".to_owned(), "backups".to_owned()])])
            .clone(),
        allowed_ips: rng
            .pick(&[
                None,
                Some(vec![
                    IpRange::parse("203.0.113.0/24").unwrap(),
                    IpRange::parse("2001:db8::/32").unwrap(),
                ]),
            ])
            .clone(),
        agent: rng.below(2) == 0,
        created_at_ms: now,
        expires_at_ms: now + 86_400_000,
        last_used_at_ms: None,
        revoked_at_ms: None,
        idempotency_key: key.map(str::to_owned),
        idempotency_fingerprint: key.map(|_| [*rng.pick(&[1_u8, 2]); 32]),
    }
}

#[test]
fn tokens_match_the_reference_over_random_calls() {
    for seed in 1..=20_u64 {
        let db = db();
        let mem = MemoryDirectory::default();
        seed_directory(&db, &mem);
        let sql = SqlDirectory::new(Rc::clone(&db));
        let mut rng = Rng(seed * 7919);
        let mut now = T0;
        let mut ids = Vec::new();
        for n in 0..120_u32 {
            now += rng.below(4) * 3_600_000 * u64::from(rng.below(8) == 0) * 6 + rng.below(1000);
            match rng.below(8) {
                0 | 1 => {
                    let t = a_token(&mut rng, n, now);
                    ids.push(t.id.clone());
                    assert_eq!(
                        block_on(sql.insert_token(&t)).unwrap(),
                        block_on(mem.insert_token(&t)).unwrap(),
                        "insert {n} (seed {seed})"
                    );
                }
                2 if !ids.is_empty() => {
                    let id = rng.pick(&ids).clone();
                    let ws = *rng.pick(&["ws_a", "ws_b"]);
                    assert_eq!(
                        block_on(sql.revoke_token(ws, &id, now)).unwrap(),
                        block_on(mem.revoke_token(ws, &id, now)).unwrap()
                    );
                }
                3 if !ids.is_empty() => {
                    let id = rng.pick(&ids).clone();
                    block_on(sql.touch_token(&id, now)).unwrap();
                    block_on(mem.touch_token(&id, now)).unwrap();
                }
                4 if !ids.is_empty() => {
                    let id = if rng.below(5) == 0 {
                        "tok_missing".to_owned()
                    } else {
                        rng.pick(&ids).clone()
                    };
                    let ws = *rng.pick(&["ws_a", "ws_b"]);
                    let new_id = match rng.below(6) {
                        0 => String::new(),
                        1 => rng.pick(&ids).clone(),
                        _ => format!("tok_r_{n:04}"),
                    };
                    let fp = [*rng.pick(&[1_u8, 2]); 32];
                    let idem = rng.pick(&[None, Some("k1"), Some("k2")]).map(|k| (k, &fp));
                    let hash = [u8::try_from(n % 251 + 1).unwrap(); 32];
                    let got_sql = block_on(sql.roll_token(ws, &id, &new_id, &hash, now, idem));
                    let got_mem = block_on(mem.roll_token(ws, &id, &new_id, &hash, now, idem));
                    assert_eq!(
                        got_sql.is_err(),
                        got_mem.is_err(),
                        "roll err mismatch {n} (seed {seed}): sql={got_sql:?} mem={got_mem:?}"
                    );
                    if let (Ok(s), Ok(m)) = (got_sql, got_mem) {
                        assert_eq!(s, m, "roll {n} (seed {seed})");
                        if matches!(s, kofra_api_core::ports::RollToken::Rolled) {
                            ids.push(new_id);
                        }
                    }
                }
                5 => {
                    let ws = *rng.pick(&["ws_a", "ws_b"]);
                    let key = *rng.pick(&["k1", "k2"]);
                    assert_eq!(
                        block_on(sql.token_by_idempotency(ws, key, now)).unwrap(),
                        block_on(mem.token_by_idempotency(ws, key, now)).unwrap(),
                        "token_by_idempotency {n} (seed {seed})"
                    );
                }
                _ => {
                    let ws = *rng.pick(&["ws_a", "ws_b"]);
                    let user = *rng.pick(&[None, Some("usr_1"), Some("usr_2")]);
                    let limit = usize::try_from(rng.below(5) + 1).unwrap();
                    let first_sql = block_on(sql.list_tokens(ws, user, None, limit)).unwrap();
                    let first_mem = block_on(mem.list_tokens(ws, user, None, limit)).unwrap();
                    assert_eq!(first_sql, first_mem);
                    if let Some(last) = first_mem.last() {
                        let after = (last.created_at_ms, last.id.clone());
                        assert_eq!(
                            block_on(sql.list_tokens(ws, user, Some(&after), limit)).unwrap(),
                            block_on(mem.list_tokens(ws, user, Some(&after), limit)).unwrap()
                        );
                    }
                }
            }
        }
        for id in &ids {
            assert_eq!(
                block_on(sql.token(id)).unwrap(),
                block_on(mem.token(id)).unwrap()
            );
        }
    }
}

#[test]
fn deletion_requests_match_the_reference() {
    let db = db();
    let mem = MemoryDirectory::default();
    seed_directory(&db, &mem);
    let sql = SqlDirectory::new(Rc::clone(&db));
    let mut rng = Rng(42);
    let mut now = T0;
    for n in 0..300_u32 {
        now += rng.below(3_000);
        let ws = *rng.pick(&["ws_a", "ws_b"]);
        match rng.below(3) {
            0 => {
                let q = DeletionRequest {
                    id: format!("del_{n:04}"),
                    workspace_id: ws.into(),
                    user_id: "usr_1".into(),
                    requested_at_ms: now,
                    confirm_by_ms: now + 5_000,
                };
                assert_eq!(
                    block_on(sql.insert_deletion_request(&q)).unwrap(),
                    block_on(mem.insert_deletion_request(&q)).unwrap()
                );
            }
            1 => assert_eq!(
                block_on(sql.drop_deletion_request(ws, now)).unwrap(),
                block_on(mem.drop_deletion_request(ws, now)).unwrap()
            ),
            _ => assert_eq!(
                block_on(sql.deletion_request(ws, now)).unwrap(),
                block_on(mem.deletion_request(ws, now)).unwrap()
            ),
        }
    }
}

#[test]
fn idempotency_matches_the_reference_over_random_calls() {
    const LEASE: u64 = 60_000;
    const TTL: u64 = 500_000;
    for seed in 1..=20_u64 {
        let sql = SqlIdempotency::new(db());
        let mem = MemoryIdempotency::default();
        let mut rng = Rng(seed * 104_729);
        let mut now = T0;
        let mut claims: Vec<(String, [u8; 32], u64)> = Vec::new();
        for n in 0..200_u32 {
            now += rng.below(40_000);
            let ws = *rng.pick(&["ws_a", "ws_b"]);
            let key = *rng.pick(&["a", "b", "c"]);
            let fp = [*rng.pick(&[1_u8, 2]); 32];
            match rng.below(4) {
                0 | 1 => {
                    let s = block_on(sql.begin(ws, key, &fp, now, LEASE, TTL)).unwrap();
                    let m = block_on(mem.begin(ws, key, &fp, now, LEASE, TTL)).unwrap();
                    assert_eq!(s, m, "begin {n} (seed {seed})");
                    if let Begin::Started { claimed_at_ms } = s {
                        claims.push((format!("{ws}|{key}"), fp, claimed_at_ms));
                    }
                }
                2 if !claims.is_empty() => {
                    let (wk, fp, at) = rng.pick(&claims).clone();
                    let (ws, key) = wk.split_once('|').unwrap();
                    let stored = Stored {
                        status: 201,
                        headers: vec![("Content-Type".into(), "application/json".into())],
                        body: format!("{{\"n\":{n}}}").into_bytes(),
                    };
                    block_on(sql.finish(ws, key, &fp, at, &stored)).unwrap();
                    block_on(mem.finish(ws, key, &fp, at, &stored)).unwrap();
                }
                3 if !claims.is_empty() => {
                    let (wk, fp, at) = rng.pick(&claims).clone();
                    let (ws, key) = wk.split_once('|').unwrap();
                    block_on(sql.release(ws, key, &fp, at)).unwrap();
                    block_on(mem.release(ws, key, &fp, at)).unwrap();
                }
                _ => {}
            }
        }
    }
}

fn audit_record(rng: &mut Rng, n: u32, now: u64) -> AuditRecord {
    let token = rng.below(2) == 0;
    AuditRecord {
        id: format!("aud_{n:04}"),
        workspace_id: (*rng.pick(&["ws_a", "ws_b"])).into(),
        created_at_ms: now,
        actor_type: if token {
            ActorType::Token
        } else {
            ActorType::User
        },
        actor_id: Some((*rng.pick(&["usr_1", "usr_2"])).into()),
        credential_id: token.then(|| (*rng.pick(&["tok_1", "tok_2"])).into()),
        operation: (*rng.pick(&["buckets.create", "keys.create", "tokens.revoke"])).into(),
        target: rng.pick(&[None, Some("photos".to_owned())]).clone(),
        dry_run: rng.below(5) == 0,
        outcome: Outcome::Pending,
        status: None,
        code: None,
        request_id: format!("req_{n}"),
        ip: Some("203.0.113.7".into()),
        user_agent: rng.pick(&[None, Some("curl/8".to_owned())]).clone(),
    }
}

#[test]
fn audit_matches_the_reference_over_random_calls() {
    let sql = SqlAudit::new(db());
    let mem = MemoryAudit::default();
    let mut rng = Rng(7);
    let mut now = T0;
    let mut ids = Vec::new();
    for n in 0..400_u32 {
        now += rng.below(3);
        match rng.below(4) {
            0 | 1 => {
                let row = audit_record(&mut rng, n, now);
                ids.push((row.workspace_id.clone(), row.id.clone()));
                block_on(sql.begin(&row)).unwrap();
                block_on(mem.begin(&row)).unwrap();
            }
            2 if !ids.is_empty() => {
                let (ws, id) = rng.pick(&ids).clone();
                let (outcome, status, code) = *rng.pick(&[
                    (Outcome::Succeeded, 201, None),
                    (Outcome::Refused, 403, Some("forbidden")),
                    (Outcome::Failed, 503, Some("service_unavailable")),
                ]);
                let target = *rng.pick(&[None, Some("key_1")]);
                if rng.below(3) == 0 {
                    block_on(sql.finish_replacing_target(&ws, &id, outcome, status, code, "key_2"))
                        .unwrap();
                    block_on(mem.finish_replacing_target(&ws, &id, outcome, status, code, "key_2"))
                        .unwrap();
                } else {
                    block_on(sql.finish(&ws, &id, outcome, status, code, target)).unwrap();
                    block_on(mem.finish(&ws, &id, outcome, status, code, target)).unwrap();
                }
            }
            _ => {
                let filter = AuditFilter {
                    actor: rng
                        .pick(&[None, Some("usr_1"), Some("tok_2")])
                        .map(str::to_owned),
                    operation: rng.pick(&[None, Some("keys.create")]).map(str::to_owned),
                    since_ms: *rng.pick(&[None, Some(T0 + 50)]),
                    until_ms: *rng.pick(&[None, Some(now.saturating_sub(10))]),
                };
                let ws = *rng.pick(&["ws_a", "ws_b"]);
                let limit = usize::try_from(rng.below(6) + 1).unwrap();
                let mut after = None;
                for _ in 0..4 {
                    let s = block_on(sql.list(ws, &filter, after.as_ref(), limit)).unwrap();
                    let m = block_on(mem.list(ws, &filter, after.as_ref(), limit)).unwrap();
                    assert_eq!(s, m);
                    let Some(last) = m.last() else { break };
                    after = Some((last.created_at_ms, last.id.clone()));
                }
            }
        }
    }
}

#[test]
fn an_audit_window_and_cursor_match_the_reference_at_every_edge() {
    let sql = SqlAudit::new(db());
    let mem = MemoryAudit::default();
    let mut rng = Rng(11);
    for n in 0..48 {
        let row = audit_record(&mut rng, n, T0 + u64::from(n / 12));
        block_on(sql.begin(&row)).unwrap();
        block_on(mem.begin(&row)).unwrap();
    }
    let times = (T0 - 1)..=(T0 + 4);
    let bounds: Vec<_> = std::iter::once(None)
        .chain(times.clone().map(Some))
        .collect();
    let mut cursors = vec![None];
    for at in times {
        for id in ["", "aud_0006", "aud_0018", "aud_0030", "aud_0042", "b"] {
            cursors.push(Some((at, id.to_owned())));
        }
    }
    for actor in [None, Some("usr_1"), Some("tok_2")] {
        for &since_ms in &bounds {
            for &until_ms in &bounds {
                let filter = AuditFilter {
                    actor: actor.map(str::to_owned),
                    since_ms,
                    until_ms,
                    ..AuditFilter::default()
                };
                for after in &cursors {
                    for limit in [3, 100] {
                        let s = block_on(sql.list("ws_a", &filter, after.as_ref(), limit)).unwrap();
                        let m = block_on(mem.list("ws_a", &filter, after.as_ref(), limit)).unwrap();
                        assert_eq!(s, m, "{filter:?} after {after:?} limit {limit}");
                    }
                }
            }
        }
    }
}

#[test]
fn rate_limits_match_gcra_over_random_calls() {
    let policies = [
        ratelimit::CREDENTIAL_DEFAULT,
        ratelimit::CREDENTIAL_WRITES,
        ratelimit::CREDENTIAL_REFUSALS,
        Policy {
            name: "tiny",
            quota: 1,
            window_secs: 1,
        },
    ];
    for seed in 1..=10_u64 {
        let sql = SqlRate::new(db());
        let mem = MemoryRate::default();
        let mut rng = Rng(seed * 31);
        let mut now = T0;
        let mut refused = 0;
        for n in 0..2_000_u32 {
            if rng.below(3) == 0 {
                now += rng.below(2_500);
            }
            let key = *rng.pick(&["tok_a", "tok_b", "ws_a"]);
            let policy = rng.pick(&policies);
            let s = block_on(sql.take(key, policy, now)).unwrap();
            let m = block_on(mem.take(key, policy, now)).unwrap();
            assert_eq!(s, m, "take {n} (seed {seed}, {key}, {})", policy.name);
            refused += u32::from(!s.allowed);
        }
        assert!(refused > 0, "the sequence must reach the limits");
    }
}

struct Counting {
    inner: Rc<SqliteDb>,
    runs: std::cell::Cell<u32>,
    batches: std::cell::Cell<u32>,
}

impl kofra_store::Db for Counting {
    async fn run(
        &self,
        stmt: &kofra_store::Stmt,
    ) -> Result<kofra_store::Done, kofra_store::DbError> {
        self.runs.set(self.runs.get() + 1);
        self.inner.run(stmt).await
    }
    async fn batch(
        &self,
        stmts: &[kofra_store::Stmt],
    ) -> Result<Vec<kofra_store::Done>, kofra_store::DbError> {
        self.batches.set(self.batches.get() + 1);
        self.inner.batch(stmts).await
    }
}

#[test]
fn an_allowed_take_is_one_statement_and_only_a_refusal_reads() {
    let counting = Rc::new(Counting {
        inner: db(),
        runs: 0.into(),
        batches: 0.into(),
    });
    let sql = SqlRate::new(Rc::clone(&counting));
    let policy = Policy {
        name: "tiny",
        quota: 2,
        window_secs: 1,
    };
    for _ in 0..2 {
        assert!(block_on(sql.take("tok_a", &policy, T0)).unwrap().allowed);
    }
    assert_eq!((counting.runs.get(), counting.batches.get()), (2, 0));
    let before = counting.inner.rows("SELECT tat FROM api_rate_limits", &[]);
    assert!(!block_on(sql.take("tok_a", &policy, T0)).unwrap().allowed);
    assert_eq!((counting.runs.get(), counting.batches.get()), (3, 1));
    let after = counting.inner.rows("SELECT tat FROM api_rate_limits", &[]);
    assert_eq!(before.len(), 1);
    assert_eq!(before[0].u64("tat").unwrap(), after[0].u64("tat").unwrap());
}

#[test]
fn the_purge_deletes_only_what_has_expired() {
    const DAY: u64 = 86_400_000;
    let db = db();
    db.exec(
        "INSERT INTO account_users (id, email, email_key, name, password_hash, epoch, created_at, \
         updated_at) VALUES ('usr_p', 'p@example.com', 'p@example.com', 'P', 'h', 0, 1, 1)",
        &[],
    );
    let cases: [(&str, &str, u64, u64); 8] = [
        (
            "api_rate_limits",
            "INSERT INTO api_rate_limits (key, policy, tat) VALUES (?1, 'p', ?2)",
            T0 - 1,
            T0 + 1,
        ),
        (
            "account_throttle",
            "INSERT INTO account_throttle (key_hash, window_start, hits) VALUES (randomblob(32), ?2, 1)",
            T0 - DAY - 1,
            T0 - DAY + 1,
        ),
        (
            "api_idempotency",
            "INSERT INTO api_idempotency (workspace_id, key, fingerprint, claimed_at, state) \
             VALUES ('ws', ?1, zeroblob(32), ?2, 'pending')",
            T0 - DAY - 1,
            T0 - 1,
        ),
        (
            "account_challenges",
            "INSERT INTO account_challenges (id, purpose, challenge, created_at, expires_at) \
             VALUES (?1, 'login', zeroblob(32), 1, ?2)",
            T0,
            T0 + 1,
        ),
        (
            "account_sessions",
            "INSERT INTO account_sessions (id, user_id, epoch, token_hash, stage, level, step_at, \
             created_at, last_seen_at, expires_at) VALUES (?1, 'usr_p', 0, randomblob(32), 'full', \
             1, 1, 1, 1, ?2)",
            T0,
            T0 + 1,
        ),
        (
            "account_email_tokens",
            "INSERT INTO account_email_tokens (token_hash, purpose, user_id, email, epoch, created_at, \
             expires_at) VALUES (randomblob(32), 'verify', 'usr_p', ?1, 0, 1, ?2)",
            T0 - DAY,
            T0 - DAY + 1,
        ),
        (
            "account_mail_outbox",
            "INSERT INTO account_mail_outbox (to_addr, subject, text_body, created_at) \
             VALUES (?1, 's', 't', ?2)",
            T0 - 3_600_001,
            T0,
        ),
        (
            "account_security_events",
            "INSERT INTO account_security_events (id, user_id, kind, at) VALUES (?1, 'usr_p', 'sign_in', ?2)",
            T0 - 400 * DAY - 1,
            T0 - 400 * DAY + 1,
        ),
    ];
    for (table, insert, old, new) in cases {
        db.exec(insert, &[format!("{table}-old").into(), Value::from(old)]);
        db.exec(insert, &[format!("{table}-new").into(), Value::from(new)]);
    }
    let counts = block_on(kofra_store::purge::run(&*db, T0, false)).unwrap();
    assert_eq!(counts.deleted, vec![1; 8]);
    let times = [
        "tat",
        "window_start",
        "claimed_at",
        "expires_at",
        "expires_at",
        "expires_at",
        "created_at",
        "at",
    ];
    for ((table, _, _, new), column) in cases.into_iter().zip(times) {
        let rows = db.rows(&format!("SELECT {column} AS t FROM {table}"), &[]);
        assert_eq!(rows.len(), 1, "{table} keeps one row");
        assert_eq!(rows[0].u64("t").unwrap(), new, "{table} keeps its live row");
    }
}

fn db_with_audit_retention() -> Rc<SqliteDb> {
    let db = db();
    db.conn
        .borrow()
        .execute_batch(include_str!(
            "../../../migrations/pending/audit-retention/0009_audit_client_data_retention.sql"
        ))
        .unwrap();
    db
}

#[test]
fn the_purge_clears_old_ip_and_user_agent() {
    const DAY: u64 = 86_400_000;
    let db = db_with_audit_retention();
    db.exec(
        "INSERT INTO account_users (id, email, email_key, name, password_hash, epoch, created_at, \
         updated_at) VALUES ('usr_p', 'p@example.com', 'p@example.com', 'P', 'h', 0, 1, 1)",
        &[],
    );
    for (days, ip, agent) in [
        (364, Some("192.0.2.1"), Some("Example/1")),
        (365, Some("192.0.2.1"), Some("Example/1")),
        (366, Some("192.0.2.1"), Some("Example/1")),
        (367, None, Some("Example/1")),
        (368, Some("192.0.2.1"), None),
        (401, Some("192.0.2.1"), Some("Example/1")),
    ] {
        let at = T0 - days * DAY;
        db.exec(
            "INSERT INTO api_audit (id, workspace_id, created_at, actor_type, operation, \
             dry_run, outcome, request_id, ip, user_agent) \
             VALUES (?1, 'ws', ?2, 'user', 'example', 0, 'succeeded', 'req', ?3, ?4)",
            &[
                format!("aud_{days}").into(),
                at.into(),
                ip.into(),
                agent.into(),
            ],
        );
        db.exec(
            "INSERT INTO account_security_events (id, user_id, kind, at, ip, user_agent) \
             VALUES (?1, 'usr_p', 'sign_in', ?2, ?3, ?4)",
            &[
                format!("sev_{days}").into(),
                at.into(),
                ip.into(),
                agent.unwrap_or("").into(),
            ],
        );
    }

    let counts = block_on(kofra_store::purge::run(&*db, T0, true)).unwrap();
    assert_eq!(counts.api_audit_redacted, 4);
    assert_eq!(counts.account_security_events_redacted, 3);
    for (sql, blank_agent, days) in [
        (
            "SELECT id, ip, user_agent FROM api_audit ORDER BY id",
            None,
            &[364, 365, 366, 367, 368, 401][..],
        ),
        (
            "SELECT id, ip, user_agent FROM account_security_events ORDER BY id",
            Some(""),
            &[364, 365, 366, 367, 368][..],
        ),
    ] {
        let rows = db.rows(sql, &[]);
        assert_eq!(rows.len(), days.len());
        for (row, day) in rows.iter().zip(days) {
            assert!(row.text("id").unwrap().ends_with(&day.to_string()));
            let (ip, agent) = if *day <= 365 {
                (Some("192.0.2.1"), Some("Example/1"))
            } else {
                (None, blank_agent)
            };
            assert_eq!(row.opt_text("ip").unwrap().as_deref(), ip);
            assert_eq!(row.opt_text("user_agent").unwrap().as_deref(), agent);
        }
    }

    let repeated = block_on(kofra_store::purge::run(&*db, T0, true)).unwrap();
    assert_eq!(repeated.deleted, vec![0; 8]);
    assert_eq!(repeated.api_audit_redacted, 0);
    assert_eq!(repeated.account_security_events_redacted, 0);
}

#[test]
fn the_purge_clears_the_oldest_audit_rows_in_bounded_batches() {
    let db = db_with_audit_retention();
    let old = T0 - 366 * 86_400_000;
    db.exec(
        "WITH RECURSIVE items(n) AS (SELECT 0 UNION ALL SELECT n + 1 FROM items WHERE n < 1000) \
         INSERT INTO api_audit (id, workspace_id, created_at, actor_type, operation, \
         dry_run, outcome, request_id, ip) \
         SELECT 'aud_' || n, 'ws', ?1 - n, 'user', 'example', 0, 'succeeded', 'req', '192.0.2.1' \
         FROM items",
        &[old.into()],
    );

    let statements = kofra_store::purge::statements(T0);
    let update = statements
        .iter()
        .find(|stmt| stmt.sql.starts_with("UPDATE api_audit"))
        .unwrap();
    let batch = block_on(kofra_store::Db::run(&*db, update)).unwrap();
    assert_eq!(batch.changes, 1_000);
    let remaining = db.rows("SELECT id FROM api_audit WHERE ip IS NOT NULL", &[]);
    assert_eq!(remaining.len(), 1);
    assert_eq!(remaining[0].text("id").unwrap(), "aud_0");

    db.exec("UPDATE api_audit SET ip = '192.0.2.1'", &[]);
    let counts = block_on(kofra_store::purge::run(&*db, T0, true)).unwrap();
    assert_eq!(counts.api_audit_redacted, 1_001);
    assert!(
        db.rows("SELECT id FROM api_audit WHERE ip IS NOT NULL", &[])
            .is_empty()
    );
}

struct Recording {
    db: Rc<SqliteDb>,
    seen: std::cell::RefCell<Vec<kofra_store::Stmt>>,
}

impl kofra_store::Db for Recording {
    async fn run(&self, s: &kofra_store::Stmt) -> Result<kofra_store::Done, kofra_store::DbError> {
        self.seen.borrow_mut().push(s.clone());
        self.db.run(s).await
    }
    async fn batch(
        &self,
        s: &[kofra_store::Stmt],
    ) -> Result<Vec<kofra_store::Done>, kofra_store::DbError> {
        self.seen.borrow_mut().extend(s.iter().cloned());
        self.db.batch(s).await
    }
}

fn plan(db: &SqliteDb, s: &kofra_store::Stmt) -> String {
    db.rows(&format!("EXPLAIN QUERY PLAN {}", s.sql), &s.params)
        .iter()
        .map(|r| r.text("detail").unwrap())
        .collect::<Vec<_>>()
        .join(" | ")
}

#[test]
fn filtered_lists_seek_the_index_of_their_filter() {
    let db = db();
    let rec = Rc::new(Recording {
        db: Rc::clone(&db),
        seen: Default::default(),
    });
    let audit = SqlAudit::new(Rc::clone(&rec));
    let after = (T0, "aud_9".to_owned());
    for (filter, index) in [
        (
            AuditFilter {
                actor: Some("usr_1".into()),
                ..AuditFilter::default()
            },
            "api_audit_by_actor",
        ),
        (
            AuditFilter {
                actor: Some("tok_1".into()),
                ..AuditFilter::default()
            },
            "api_audit_by_credential",
        ),
        (
            AuditFilter {
                operation: Some("keys.create".into()),
                ..AuditFilter::default()
            },
            "api_audit_by_operation",
        ),
        (AuditFilter::default(), "api_audit_by_workspace"),
        (
            AuditFilter {
                until_ms: Some(T0 + 1),
                ..AuditFilter::default()
            },
            "api_audit_by_workspace",
        ),
        (
            AuditFilter {
                since_ms: Some(T0 - 1),
                until_ms: Some(T0 + 1),
                ..AuditFilter::default()
            },
            "api_audit_by_workspace",
        ),
        (
            AuditFilter {
                actor: Some("usr_1".into()),
                until_ms: Some(T0 + 1),
                ..AuditFilter::default()
            },
            "api_audit_by_actor",
        ),
    ] {
        block_on(audit.list("ws_a", &filter, Some(&after), 10)).unwrap();
        let s = rec.seen.borrow_mut().pop().unwrap();
        let p = plan(&db, &s);
        assert!(p.contains(index), "{p}");
        assert!(p.contains("(created_at,id)<(?,?)"), "cursor as range: {p}");
        assert!(!p.contains("TEMP B-TREE"), "no sort step: {p}");
    }
    let dir = SqlDirectory::new(Rc::clone(&rec));
    block_on(dir.list_tokens("ws_a", Some("usr_1"), Some(&(T0, "tok_9".into())), 10)).unwrap();
    let s = rec.seen.borrow_mut().pop().unwrap();
    let p = plan(&db, &s);
    assert!(p.contains("api_tokens_by_member"), "{p}");
    assert!(p.contains("(created_at,id)<(?,?)"), "cursor as range: {p}");
}

#[test]
fn fixture_erase_lookups_never_scan_tokens_or_invites() {
    let db = db();
    seed_directory(&db, &MemoryDirectory::default());
    let address = format!("smoke-1{}{}", '@', kofra_account::email::FIXTURE_DOMAIN);
    db.exec(
        "INSERT INTO account_users (id, email, email_key, name, password_hash, created_at, \
         updated_at) VALUES ('usr_1', ?1, ?1, 'T', 'x', 1, 1)",
        &[address.as_str().into()],
    );
    let audit = AuditRow {
        id: "aud_erase".into(),
        workspace_id: "_operator".into(),
        operation: fixture::OPERATION,
        request_id: "req".into(),
        at_ms: 1,
        target: None,
        outcome: "succeeded",
        status: Some(200),
        code: None,
    };
    let f = Fixture {
        user_id: "usr_1".into(),
        email: address.clone(),
        email_key: address.clone(),
        workspaces: vec![],
        tokens: vec![],
        billing: false,
    };
    let rec = Recording {
        db: Rc::clone(&db),
        seen: Default::default(),
    };
    block_on(fixture::find(&rec, &address)).unwrap();
    block_on(fixture::counts(&rec, &f)).unwrap();
    block_on(fixture::erase_invites(&rec, &address, &audit)).unwrap();
    let mut seen = rec.seen.into_inner();
    // Planned, not run: the plan of a delete includes its foreign-key checks.
    seen.extend(fixture::statements(&f, &audit));
    for s in &seen {
        for step in plan(&db, s).split(" | ") {
            assert!(
                !["SCAN t", "SCAN api_tokens", "SCAN account_invites"]
                    .iter()
                    .any(|scan| step.starts_with(scan)),
                "{step}: {}",
                s.sql
            );
        }
    }
}

#[test]
fn token_roll_copies_restrictions_and_revokes_exactly_one_source() {
    let db = db();
    seed_directory(&db, &MemoryDirectory::default());
    let dir = SqlDirectory::new(db);
    let mut old = a_token(&mut Rng(3), 4, T0);
    old.workspace_id = "ws_a".into();
    old.user_id = "usr_1".into();
    old.expires_at_ms = T0 + 100;
    old.buckets = Some(vec!["backups".into()]);
    block_on(dir.insert_token(&old)).unwrap();
    assert_eq!(
        block_on(dir.roll_token("ws_b", &old.id, "tok_new", &[8; 32], T0 + 1, None)).unwrap(),
        kofra_api_core::ports::RollToken::NotFound
    );
    assert_eq!(
        block_on(dir.roll_token(
            "ws_a",
            &old.id,
            "tok_new",
            &[8; 32],
            T0 + 2,
            Some(("rk", &[3; 32]))
        ))
        .unwrap(),
        kofra_api_core::ports::RollToken::Rolled
    );
    assert_eq!(
        block_on(dir.roll_token("ws_a", &old.id, "tok_again", &[9; 32], T0 + 3, None)).unwrap(),
        kofra_api_core::ports::RollToken::NotFound
    );
    let revoked = block_on(dir.token(&old.id)).unwrap().unwrap();
    assert_eq!(revoked.revoked_at_ms, Some(T0 + 2));
    let replacement = block_on(dir.token("tok_new")).unwrap().unwrap();
    assert_eq!(replacement.secret_hash, [8; 32]);
    assert_eq!(replacement.expires_at_ms, old.expires_at_ms);
    assert_eq!(replacement.scopes, old.scopes);
    assert_eq!(replacement.buckets, old.buckets);
    assert_eq!(replacement.allowed_ips, old.allowed_ips);
    assert_eq!(
        block_on(dir.roll_token(
            "ws_a",
            &old.id,
            "tok_retry",
            &[10; 32],
            T0 + 4,
            Some(("rk", &[3; 32]))
        ))
        .unwrap(),
        kofra_api_core::ports::RollToken::Replayed(Box::new(replacement.clone()))
    );
    assert_eq!(
        block_on(dir.roll_token(
            "ws_a",
            &old.id,
            "tok_reuse",
            &[11; 32],
            T0 + 5,
            Some(("rk", &[4; 32]))
        ))
        .unwrap(),
        kofra_api_core::ports::RollToken::KeyReused
    );
    assert!(block_on(dir.token("tok_again")).unwrap().is_none());
}

#[test]
fn a_repeated_insert_of_the_same_keyed_token_answers_the_stored_one() {
    use kofra_api_core::ports::InsertToken;
    let db = db();
    let mem = MemoryDirectory::default();
    seed_directory(&db, &mem);
    let sql = SqlDirectory::new(Rc::clone(&db));
    let mut rng = Rng(5);
    let mut t = a_token(&mut rng, 1, T0);
    t.workspace_id = "ws_a".into();
    t.user_id = "usr_1".into();
    t.idempotency_key = Some("k".into());
    t.idempotency_fingerprint = Some([1; 32]);
    assert_eq!(
        block_on(sql.insert_token(&t)).unwrap(),
        InsertToken::Created
    );
    assert_eq!(
        block_on(sql.insert_token(&t)).unwrap(),
        InsertToken::Replayed(Box::new(t.clone()))
    );
    assert_eq!(
        block_on(mem.insert_token(&t)).unwrap(),
        InsertToken::Created
    );
    assert_eq!(
        block_on(mem.insert_token(&t)).unwrap(),
        InsertToken::Replayed(Box::new(t.clone()))
    );
    // Revoking does not let a retry mint a second active token.
    assert!(block_on(sql.revoke_token("ws_a", &t.id, T0 + 10)).unwrap());
    assert!(block_on(mem.revoke_token("ws_a", &t.id, T0 + 10)).unwrap());
    let mut revoked = t.clone();
    revoked.revoked_at_ms = Some(T0 + 10);
    let mut retry = t.clone();
    retry.id = "tok_retry".into();
    assert_eq!(
        block_on(sql.insert_token(&retry)).unwrap(),
        InsertToken::Replayed(Box::new(revoked.clone()))
    );
    assert_eq!(
        block_on(mem.insert_token(&retry)).unwrap(),
        InsertToken::Replayed(Box::new(revoked))
    );
    let mut other_body = retry;
    other_body.idempotency_fingerprint = Some([9; 32]);
    assert_eq!(
        block_on(sql.insert_token(&other_body)).unwrap(),
        InsertToken::KeyReused
    );
    assert_eq!(
        block_on(mem.insert_token(&other_body)).unwrap(),
        InsertToken::KeyReused
    );
}

#[test]
fn last_use_never_moves_back() {
    let db = db();
    let mem = MemoryDirectory::default();
    seed_directory(&db, &mem);
    let sql = SqlDirectory::new(Rc::clone(&db));
    let mut rng = Rng(9);
    let mut t = a_token(&mut rng, 2, T0);
    t.idempotency_key = None;
    t.idempotency_fingerprint = None;
    t.workspace_id = "ws_a".into();
    t.user_id = "usr_1".into();
    block_on(sql.insert_token(&t)).unwrap();
    block_on(mem.insert_token(&t)).unwrap();
    for at in [T0 + 7_200_000, T0 + 3_600_000] {
        block_on(sql.touch_token(&t.id, at)).unwrap();
        block_on(mem.touch_token(&t.id, at)).unwrap();
    }
    assert_eq!(
        block_on(sql.token(&t.id)).unwrap().unwrap().last_used_at_ms,
        Some(T0 + 7_200_000)
    );
    assert_eq!(
        block_on(mem.token(&t.id)).unwrap().unwrap().last_used_at_ms,
        Some(T0 + 7_200_000)
    );
}

#[test]
fn every_purge_statement_searches_an_index() {
    let db = db_with_audit_retention();
    for s in kofra_store::purge::statements(T0) {
        let p = plan(&db, &s);
        assert!(!p.contains("SCAN"), "{}: {p}", s.sql);
    }
}

#[test]
fn a_name_with_a_later_nul_is_stored_and_read_back_intact() {
    let db = db();
    let mem = MemoryDirectory::default();
    seed_directory(&db, &mem);
    let sql = SqlDirectory::new(Rc::clone(&db));
    let mut t = a_token(&mut Rng(3), 4, T0);
    t.workspace_id = "ws_a".into();
    t.user_id = "usr_1".into();
    t.idempotency_key = None;
    t.idempotency_fingerprint = None;
    t.name = "c\u{0}i".into();
    block_on(sql.insert_token(&t)).unwrap();
    assert_eq!(block_on(sql.token(&t.id)).unwrap().unwrap().name, "c\u{0}i");
}
