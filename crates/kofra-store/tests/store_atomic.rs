#![allow(clippy::unwrap_used)]

#[path = "common/sqlite.rs"]
mod sqlite;

use std::rc::Rc;

use kofra_account::{
    model::{
        ChallengePurpose, ChallengeRecord, EmailToken, EventKind, FactorAdded, FactorCode,
        InviteRecord, MemberRecord, PasskeyRecord, PasskeyUse, Purpose, Role, SecurityEvent,
        SessionRecord, Stage, TotpRecord, UserRecord, WorkspaceRecord, WorkspaceState,
    },
    ports::{
        DeletePasskey, DeleteSession, InsertPasskey, InsertUser, InsertWorkspace, RenamePasskey,
        ResetPassword, StepUp, Store, UserSecuritySummary,
    },
    service::{PROVISION_RETRY_MAX_MS, PROVISION_RETRY_MS, provision_backoff_ms},
};
use kofra_store::account::SqlStore;
use pollster::block_on;
use sqlite::SqliteDb;

const T0: u64 = 1_763_546_400_000;
const TABLES: [&str; 15] = [
    "account_users",
    "account_sessions",
    "account_email_tokens",
    "account_invites",
    "account_totp_credentials",
    "account_recovery_codes",
    "account_provisioning",
    "account_security_events",
    "account_notices",
    "account_event_notices",
    "account_passkeys",
    "account_challenges",
    "api_workspaces",
    "api_members",
    "account_throttle",
];

struct S {
    db: Rc<SqliteDb>,
    store: SqlStore<Rc<SqliteDb>>,
}

fn snapshot(db: &SqliteDb) -> Vec<String> {
    TABLES
        .iter()
        .flat_map(|t| {
            db.rows(&format!("SELECT * FROM {t} ORDER BY 1, 2"), &[])
                .into_iter()
                .map(move |r| format!("{t}: {r:?}"))
        })
        .collect()
}

fn user(id: &str, email: &str) -> UserRecord {
    UserRecord {
        id: id.into(),
        email: email.into(),
        email_key: email.into(),
        name: "N".into(),
        password_hash: "$argon2id$x".into(),
        email_verified_at: Some(T0),
        epoch: 3,
        created_at: T0,
        updated_at: T0,
    }
}

fn session(id: &str, user: &str, epoch: u64, level: u8) -> SessionRecord {
    SessionRecord {
        id: id.into(),
        user_id: user.into(),
        epoch,
        token_hash: {
            let mut h = [0_u8; 32];
            h[..id.len().min(32)].copy_from_slice(&id.as_bytes()[..id.len().min(32)]);
            h
        },
        stage: Stage::Full,
        level,
        step_at: T0,
        created_at: T0,
        last_seen_at: T0,
        expires_at: T0 + 1_000_000,
        ip: None,
        country: None,
        user_agent: String::new(),
    }
}

fn passkey(id: &str, user: &str, credential: u8) -> PasskeyRecord {
    PasskeyRecord {
        id: id.into(),
        user_id: user.into(),
        credential_id: vec![credential; 16],
        public_key: vec![1, 2, 3],
        alg: -7,
        sign_count: 0,
        backup_eligible: true,
        backed_up: false,
        name: "key".into(),
        created_at: T0,
        last_used_at: None,
    }
}

fn pending(user: &str, sealed: &[u8]) -> TotpRecord {
    TotpRecord {
        user_id: user.into(),
        sealed: sealed.to_vec(),
        enabled: false,
        last_step: 0,
        created_at: T0,
    }
}

fn removal(user: &str, kind: EventKind, epoch: u64) -> SecurityEvent {
    event(&format!("sev_{epoch}"), user, kind, T0)
}

fn added(user: &str, epoch: u64) -> FactorAdded {
    let event = |kind: EventKind| event(&format!("{kind:?}_{user}_{epoch}"), user, kind, T0);
    FactorAdded {
        factor: event(EventKind::PasskeyAdded),
        codes: event(EventKind::RecoveryCodesCreated),
    }
}

fn codes_created(user: &str, epoch: u64) -> SecurityEvent {
    event(
        &format!("sev_codes_{user}_{epoch}"),
        user,
        EventKind::RecoveryCodesCreated,
        T0,
    )
}

fn event(id: &str, user: &str, kind: EventKind, at: u64) -> SecurityEvent {
    SecurityEvent {
        id: id.into(),
        user_id: user.into(),
        kind,
        at,
        ip: None,
        country: None,
        user_agent: String::new(),
    }
}

fn setup() -> S {
    let db = Rc::new(SqliteDb::new());
    let store = SqlStore::new(Rc::clone(&db));
    for (u, e) in [("usr_a", "a@example.com"), ("usr_b", "b@example.com")] {
        assert_eq!(
            block_on(store.insert_user(&user(u, e), None, None, T0, None)).unwrap(),
            InsertUser::Created
        );
    }
    for s in [
        session("ses_a", "usr_a", 3, 1),
        session("ses_a2", "usr_a", 3, 1),
        session("ses_b", "usr_b", 3, 1),
    ] {
        block_on(store.insert_session(&s)).unwrap();
    }
    S { db, store }
}

impl S {
    fn epoch(&self, user: &str) -> u64 {
        block_on(self.store.user(user)).unwrap().unwrap().epoch
    }
    fn session(&self, id: &str) -> (u64, u8) {
        let r = &self.db.rows(
            "SELECT epoch, level FROM account_sessions WHERE id = ?1",
            &[id.into()],
        )[0];
        (
            r.u64("epoch").unwrap(),
            u8::try_from(r.u64("level").unwrap()).unwrap(),
        )
    }
    fn pending_totp(&self, user: &str, sealed: &[u8]) {
        let keep = if user == "usr_a" { "ses_a" } else { "ses_b" };
        assert!(
            block_on(
                self.store
                    .begin_totp(&pending(user, sealed), self.epoch(user), keep)
            )
            .unwrap()
        );
    }
    fn use_code(&self, user: &str, hash: [u8; 32]) {
        let used = self.db.exec(
            "UPDATE account_recovery_codes SET used_at = 1 WHERE user_id = ?1 AND code_hash = ?2",
            &[user.into(), (&hash).into()],
        );
        assert_eq!(used, 1);
    }
    fn enable_totp(
        &self,
        sealed: &[u8],
        codes: &[[u8; 32]],
        epoch: u64,
        keep: &str,
    ) -> Option<(u64, bool)> {
        let pending = pending("usr_a", sealed);
        let added = added("usr_a", epoch);
        block_on(
            self.store
                .enable_totp(&pending, 7, codes, epoch, keep, &added),
        )
        .unwrap()
    }
    fn disable_totp(&self, epoch: u64, keep: &str) -> Option<(u64, bool)> {
        let removed = removal("usr_a", EventKind::TotpDisabled, epoch);
        block_on(self.store.disable_totp(epoch, keep, &removed)).unwrap()
    }
    fn delete_passkey(&self, user: &str, id: &str, epoch: u64, keep: &str) -> DeletePasskey {
        let removed = removal(user, EventKind::PasskeyRemoved, epoch);
        block_on(self.store.delete_passkey(id, epoch, keep, &removed)).unwrap()
    }
    fn unchanged<T>(&self, f: impl FnOnce() -> T) -> T {
        let before = snapshot(&self.db);
        let out = f();
        assert_eq!(snapshot(&self.db), before, "a refused write changed rows");
        out
    }
}

#[test]
fn user_security_summary_counts_only_the_requested_users_current_factors() {
    let s = setup();
    s.pending_totp("usr_a", b"a");
    s.pending_totp("usr_b", b"b");
    assert_eq!(s.enable_totp(b"a", &[], 3, "ses_a"), Some((4, false)));
    assert_eq!(
        block_on(s.store.insert_passkey(
            &passkey("pk_a", "usr_a", 1),
            &[],
            4,
            "ses_a",
            &added("usr_a", 4)
        ))
        .unwrap(),
        InsertPasskey::Created {
            epoch: 5,
            codes_saved: false
        }
    );
    assert!(
        block_on(s.store.replace_recovery_codes(
            &[[1; 32], [2; 32]],
            5,
            "ses_a",
            &codes_created("usr_a", 5)
        ))
        .unwrap()
    );
    s.use_code("usr_a", [1; 32]);

    assert_eq!(
        block_on(s.store.user_security_summary("usr_a")).unwrap(),
        UserSecuritySummary {
            totp: true,
            recovery_codes_left: 1,
            passkeys: 1
        }
    );
    assert_eq!(
        block_on(s.store.user_security_summary("usr_b")).unwrap(),
        UserSecuritySummary {
            totp: false,
            recovery_codes_left: 0,
            passkeys: 0
        }
    );
}

#[test]
fn enabling_totp_moves_the_epoch_the_keep_session_and_nothing_else() {
    let s = setup();
    s.pending_totp("usr_a", b"sealed-1");
    assert_eq!(
        s.enable_totp(b"sealed-1", &[], 3, "ses_a"),
        Some((4, false))
    );
    assert_eq!(s.epoch("usr_a"), 4);
    assert_eq!(s.session("ses_a"), (4, 2));
    assert_eq!(s.session("ses_a2"), (3, 1));
    assert_eq!(s.session("ses_b"), (3, 1));
    let t = block_on(s.store.totp("usr_a")).unwrap().unwrap();
    assert!(t.enabled);
    assert_eq!(t.last_step, 7);
}

#[test]
fn a_refused_totp_enable_writes_nothing() {
    let s = setup();
    s.pending_totp("usr_a", b"sealed-1");
    for (sealed, epoch, keep) in [
        (&b"other"[..], 3, "ses_a"),
        (&b"sealed-1"[..], 2, "ses_a"),
        (&b"sealed-1"[..], 3, "ses_b"),
        (&b"sealed-1"[..], 3, "ses_none"),
    ] {
        assert_eq!(
            s.unchanged(|| s.enable_totp(sealed, &[[1; 32]], epoch, keep)),
            None
        );
    }
    s.db.exec(
        "UPDATE account_sessions SET epoch = 4 WHERE id = 'ses_a'",
        &[],
    );
    assert_eq!(
        s.unchanged(|| s.enable_totp(b"sealed-1", &[[1; 32]], 3, "ses_a")),
        None
    );
}

#[test]
fn disabling_totp_voids_codes_only_without_a_passkey() {
    let s = setup();
    s.pending_totp("usr_a", b"x");
    assert_eq!(s.enable_totp(b"x", &[], 3, "ses_a"), Some((4, false)));
    assert!(
        block_on(s.store.replace_recovery_codes(
            &[[1; 32], [2; 32]],
            4,
            "ses_a",
            &codes_created("usr_a", 4)
        ))
        .unwrap()
    );
    for (epoch, keep) in [(3, "ses_a"), (4, "ses_a2"), (4, "ses_b")] {
        assert_eq!(s.unchanged(|| s.disable_totp(epoch, keep)), None);
    }
    s.add_links(&[
        link(1, "usr_a", Purpose::Reset, 4),
        link(2, "usr_b", Purpose::Reset, 3),
    ]);
    assert_eq!(s.disable_totp(4, "ses_a"), Some((5, true)));
    assert_eq!(s.unused_links(), [2], "other users keep their links");
    assert_eq!(s.session("ses_b"), (3, 1));
    assert_eq!(s.session("ses_a"), (5, 1));
    assert_eq!(block_on(s.store.recovery_codes_left("usr_a")).unwrap(), 0);
    assert!(block_on(s.store.totp("usr_a")).unwrap().is_none());
    assert_eq!(s.unchanged(|| s.disable_totp(5, "ses_a")), None);

    let s = setup();
    assert_eq!(
        block_on(s.store.insert_passkey(
            &passkey("pk_1", "usr_a", 1),
            &[],
            3,
            "ses_a",
            &added("usr_a", 3)
        ))
        .unwrap(),
        InsertPasskey::Created {
            epoch: 4,
            codes_saved: false
        }
    );
    s.pending_totp("usr_a", b"y");
    assert_eq!(s.enable_totp(b"y", &[], 4, "ses_a"), Some((5, false)));
    assert!(
        block_on(s.store.replace_recovery_codes(
            &[[3; 32]],
            5,
            "ses_a",
            &codes_created("usr_a", 5)
        ))
        .unwrap()
    );
    assert_eq!(s.disable_totp(5, "ses_a"), Some((6, false)));
    assert_eq!(s.session("ses_a"), (6, 2));
    assert_eq!(block_on(s.store.recovery_codes_left("usr_a")).unwrap(), 1);
}

#[test]
fn passkey_inserts_refuse_stale_and_duplicate_without_writing() {
    let s = setup();
    assert_eq!(
        block_on(s.store.insert_passkey(
            &passkey("pk_1", "usr_a", 1),
            &[],
            3,
            "ses_a",
            &added("usr_a", 3)
        ))
        .unwrap(),
        InsertPasskey::Created {
            epoch: 4,
            codes_saved: false
        }
    );
    assert_eq!(s.session("ses_a"), (4, 2));
    assert_eq!(
        s.unchanged(|| block_on(s.store.insert_passkey(
            &passkey("pk_2", "usr_b", 1),
            &[[1; 32]],
            3,
            "ses_b",
            &added("usr_b", 3)
        ))
        .unwrap()),
        InsertPasskey::Duplicate
    );
    for (epoch, keep) in [(3, "ses_a"), (4, "ses_a2"), (4, "ses_b")] {
        assert_eq!(
            s.unchanged(|| block_on(s.store.insert_passkey(
                &passkey("pk_3", "usr_a", 3),
                &[[1; 32]],
                epoch,
                keep,
                &added("usr_a", epoch)
            ))
            .unwrap()),
            InsertPasskey::Stale
        );
    }
}

#[test]
fn passkey_deletes_tell_not_found_from_stale_and_keep_factors() {
    let s = setup();
    assert_eq!(
        block_on(s.store.insert_passkey(
            &passkey("pk_1", "usr_a", 1),
            &[],
            3,
            "ses_a",
            &added("usr_a", 3)
        ))
        .unwrap(),
        InsertPasskey::Created {
            epoch: 4,
            codes_saved: false
        }
    );
    assert_eq!(
        block_on(s.store.insert_passkey(
            &passkey("pk_2", "usr_a", 2),
            &[],
            4,
            "ses_a",
            &added("usr_a", 4)
        ))
        .unwrap(),
        InsertPasskey::Created {
            epoch: 5,
            codes_saved: false
        }
    );
    assert!(
        block_on(s.store.replace_recovery_codes(
            &[[1; 32]],
            5,
            "ses_a",
            &codes_created("usr_a", 5)
        ))
        .unwrap()
    );
    assert_eq!(
        s.unchanged(|| s.delete_passkey("usr_a", "pk_9", 5, "ses_a")),
        DeletePasskey::NotFound
    );
    assert_eq!(
        s.unchanged(|| s.delete_passkey("usr_b", "pk_1", 3, "ses_b")),
        DeletePasskey::NotFound
    );
    assert_eq!(
        s.unchanged(|| s.delete_passkey("usr_a", "pk_1", 4, "ses_a")),
        DeletePasskey::Stale
    );
    s.add_links(&[
        link(1, "usr_a", Purpose::Reset, 5),
        link(2, "usr_b", Purpose::Reset, 3),
    ]);
    assert_eq!(
        s.delete_passkey("usr_a", "pk_1", 5, "ses_a"),
        DeletePasskey::Deleted {
            epoch: 6,
            last_factor: false
        }
    );
    assert_eq!(s.unused_links(), [2], "other users keep their links");
    assert_eq!(s.session("ses_b"), (3, 1));
    assert_eq!(s.session("ses_a"), (6, 2));
    assert_eq!(block_on(s.store.recovery_codes_left("usr_a")).unwrap(), 1);
    assert_eq!(
        s.delete_passkey("usr_a", "pk_2", 6, "ses_a"),
        DeletePasskey::Deleted {
            epoch: 7,
            last_factor: true
        }
    );
    assert_eq!(s.session("ses_a"), (7, 1));
    assert_eq!(block_on(s.store.recovery_codes_left("usr_a")).unwrap(), 0);
}

#[test]
fn epoch_bumps_and_code_sets_refuse_stale_epochs() {
    let s = setup();
    for keep in [Some("ses_b"), Some("ses_none")] {
        assert_eq!(
            s.unchanged(|| block_on(s.store.bump_epoch("usr_a", 3, keep, T0)).unwrap()),
            None
        );
    }
    assert_eq!(
        s.unchanged(|| block_on(s.store.bump_epoch("usr_a", 2, None, T0)).unwrap()),
        None
    );
    assert_eq!(
        block_on(s.store.bump_epoch("usr_a", 3, Some("ses_a"), T0)).unwrap(),
        Some(4)
    );
    assert_eq!(s.session("ses_a"), (4, 1));
    assert_eq!(s.session("ses_a2"), (3, 1));

    assert!(!s.unchanged(|| {
        block_on(
            s.store
                .replace_recovery_codes(&[[1; 32]], 3, "ses_a", &codes_created("usr_a", 3)),
        )
        .unwrap()
    }));
    assert!(
        block_on(s.store.replace_recovery_codes(
            &[[1; 32], [2; 32]],
            4,
            "ses_a",
            &codes_created("usr_a", 4)
        ))
        .unwrap()
    );
}

#[test]
fn a_new_factor_saves_first_codes_unless_one_is_unused() {
    type Add = fn(&S, &[[u8; 32]]) -> (u64, bool);
    let totp: Add = |s, codes| {
        s.pending_totp("usr_a", b"sealed-1");
        s.enable_totp(b"sealed-1", codes, 3, "ses_a").unwrap()
    };
    let passkey: Add = |s, codes| {
        let pk = passkey("pk_1", "usr_a", 1);
        match block_on(
            s.store
                .insert_passkey(&pk, codes, 3, "ses_a", &added("usr_a", 3)),
        )
        .unwrap()
        {
            InsertPasskey::Created { epoch, codes_saved } => (epoch, codes_saved),
            refused => panic!("{refused:?}"),
        }
    };
    let hashes = |ids: &[u8]| -> Vec<[u8; 32]> { ids.iter().map(|i| [*i; 32]).collect() };
    let candidates: [&[u8]; 5] = [&[], &[10, 11, 12], &[1, 11, 12], &[2, 11, 12], &[10, 11, 2]];
    let old_sets: [&[(u8, bool)]; 5] = [
        &[],
        &[(1, false), (2, false)],
        &[(1, true), (2, false)],
        &[(1, false), (2, true)],
        &[(1, true), (2, true)],
    ];
    for add in [totp, passkey] {
        for (new, old) in candidates.iter().flat_map(|n| old_sets.map(|o| (*n, o))) {
            let s = setup();
            let rows: Vec<[u8; 32]> = old.iter().map(|(id, _)| [*id; 32]).collect();
            for (user, keep) in [("usr_a", "ses_a"), ("usr_b", "ses_b")] {
                assert!(
                    block_on(s.store.replace_recovery_codes(
                        &rows,
                        3,
                        keep,
                        &codes_created(user, 3)
                    ))
                    .unwrap()
                );
            }
            for (id, _) in old.iter().filter(|(_, used)| *used) {
                s.use_code("usr_a", [*id; 32]);
            }
            let codes = |user: &str| -> Vec<(u8, bool)> {
                s.db.rows(
                    "SELECT code_hash, used_at IS NOT NULL AS used FROM account_recovery_codes \
                     WHERE user_id = ?1 ORDER BY 1",
                    &[user.into()],
                )
                .iter()
                .map(|r| (r.hash("code_hash").unwrap()[0], r.bool("used").unwrap()))
                .collect()
            };
            let saves = !new.is_empty() && old.iter().all(|(_, used)| *used);
            let mut kept = old.to_vec();
            if saves {
                kept = new.iter().map(|id| (*id, false)).collect();
                kept.sort_unstable();
            }
            assert_eq!(add(&s, &hashes(new)), (4, saves), "{new:?} over {old:?}");
            assert_eq!(codes("usr_a"), kept, "{new:?} over {old:?}");
            assert_eq!(codes("usr_b").len(), old.len());
        }
    }
}

#[test]
fn sign_up_with_an_invite_is_all_or_nothing() {
    let s = setup();
    s.db.conn
        .borrow()
        .execute_batch(include_str!(
            "../../../migrations/pending/signup-legal/0008_signup_legal_version.sql"
        ))
        .unwrap();
    let version = Some("2026-01-01");
    let invite = |hash: u8, expires_at: u64, used_at: Option<u64>| InviteRecord {
        id: format!("inv_{hash}"),
        token_hash: [hash; 32],
        email_key: "c@example.com".into(),
        created_at: T0,
        expires_at,
        used_at,
    };
    block_on(s.store.insert_invite(&invite(1, T0 + 10, None))).unwrap();
    block_on(s.store.insert_invite(&invite(2, T0, None))).unwrap();
    block_on(s.store.insert_invite(&invite(3, T0 + 10, Some(T0)))).unwrap();
    let confirm = |user| link(1, user, Purpose::Verify, 3);
    for hash in [2, 3, 9] {
        assert_eq!(
            s.unchanged(|| block_on(s.store.insert_user(
                &user("usr_c", "c@example.com"),
                Some(&[hash; 32]),
                Some(&confirm("usr_c")),
                T0,
                version,
            ))
            .unwrap()),
            InsertUser::InviteUnusable
        );
    }
    assert_eq!(
        s.unchanged(|| block_on(s.store.insert_user(
            &user("usr_x", "a@example.com"),
            Some(&[1; 32]),
            Some(&confirm("usr_x")),
            T0,
            version,
        ))
        .unwrap()),
        InsertUser::AddressTaken
    );
    assert_eq!(
        block_on(s.store.insert_user(
            &user("usr_c", "c@example.com"),
            Some(&[1; 32]),
            Some(&confirm("usr_c")),
            T0,
            version
        ))
        .unwrap(),
        InsertUser::Created
    );
    let rows = s.db.rows(
        "SELECT legal_version, created_at FROM account_users WHERE id = 'usr_c'",
        &[],
    );
    assert_eq!(
        rows[0].opt_text("legal_version").unwrap().as_deref(),
        version
    );
    assert_eq!(rows[0].u64("created_at").unwrap(), T0);
    assert_eq!(
        block_on(s.store.email_token(&[1; 32], Purpose::Verify, T0)).unwrap(),
        Some(confirm("usr_c"))
    );
    assert_eq!(
        block_on(s.store.invite(&[1; 32])).unwrap().unwrap().used_at,
        Some(T0)
    );
    assert_eq!(
        s.unchanged(|| block_on(s.store.insert_user(
            &user("usr_d", "d@example.com"),
            Some(&[1; 32]),
            Some(&confirm("usr_d")),
            T0,
            version,
        ))
        .unwrap()),
        InsertUser::InviteUnusable
    );
}

#[test]
fn workspace_creation_respects_the_owner_cap_in_one_statement() {
    let s = setup();
    let ws = |id: &str| WorkspaceRecord {
        id: id.into(),
        name: "W".into(),
        tenant_id: None,
        state: WorkspaceState::SettingUp,
        provision_tried_at: None,
        created_at: T0,
    };
    let owner = |id: &str| MemberRecord {
        workspace_id: id.into(),
        user_id: "usr_a".into(),
        role: Role::Owner,
        active: true,
        created_at: T0,
    };
    assert_eq!(
        block_on(
            s.store
                .insert_workspace(&ws("ws_1"), &owner("ws_1"), 2, None)
        )
        .unwrap(),
        InsertWorkspace::Created
    );
    assert_eq!(
        block_on(
            s.store
                .insert_workspace(&ws("ws_2"), &owner("ws_2"), 2, None)
        )
        .unwrap(),
        InsertWorkspace::Created
    );
    assert_eq!(
        s.unchanged(|| block_on(
            s.store
                .insert_workspace(&ws("ws_3"), &owner("ws_3"), 2, None)
        )
        .unwrap()),
        InsertWorkspace::LimitReached
    );
    block_on(s.store.close_workspace("ws_1")).unwrap();
    assert_eq!(
        block_on(
            s.store
                .insert_workspace(&ws("ws_3"), &owner("ws_3"), 2, None)
        )
        .unwrap(),
        InsertWorkspace::Created
    );
    assert_eq!(block_on(s.store.owned_workspaces("usr_a")).unwrap(), 2);
    assert!(block_on(s.store.claim_provisioning("ws_2", T0)).unwrap());
    assert!(
        !block_on(
            s.store
                .claim_provisioning("ws_2", T0 + PROVISION_RETRY_MS - 1)
        )
        .unwrap()
    );
    assert!(block_on(s.store.claim_provisioning("ws_2", T0 + PROVISION_RETRY_MS)).unwrap());
    block_on(s.store.set_tenant("ws_2", "t_1")).unwrap();
    assert!(
        !block_on(
            s.store
                .claim_provisioning("ws_2", T0 + 2 * PROVISION_RETRY_MS)
        )
        .unwrap()
    );
    let rows = s.db.rows(
        "SELECT state, tenant_id FROM api_workspaces WHERE id = 'ws_2'",
        &[],
    );
    assert_eq!(rows[0].text("state").unwrap(), "active");
    assert_eq!(rows[0].text("tenant_id").unwrap(), "t_1");
}

#[test]
fn a_keep_session_ahead_of_its_user_never_lets_a_batch_through() {
    let s = setup();
    assert_eq!(
        block_on(s.store.insert_passkey(
            &passkey("pk_1", "usr_a", 1),
            &[],
            3,
            "ses_a",
            &added("usr_a", 3)
        ))
        .unwrap(),
        InsertPasskey::Created {
            epoch: 4,
            codes_saved: false
        }
    );
    s.pending_totp("usr_a", b"z");
    s.db.exec(
        "UPDATE account_sessions SET epoch = 5 WHERE id = 'ses_a2'",
        &[],
    );
    assert_eq!(
        s.unchanged(|| block_on(s.store.bump_epoch("usr_a", 4, Some("ses_a2"), T0)).unwrap()),
        None
    );
    assert_eq!(s.unchanged(|| s.enable_totp(b"z", &[], 4, "ses_a2")), None);
    assert_eq!(
        s.unchanged(|| block_on(s.store.insert_passkey(
            &passkey("pk_2", "usr_a", 2),
            &[],
            4,
            "ses_a2",
            &added("usr_a", 4)
        ))
        .unwrap()),
        InsertPasskey::Stale
    );
    assert_eq!(
        s.unchanged(|| s.delete_passkey("usr_a", "pk_1", 4, "ses_a2")),
        DeletePasskey::Stale
    );
    assert_eq!(s.unchanged(|| s.disable_totp(4, "ses_a2")), None);
    assert_eq!(
        block_on(s.store.bump_epoch("usr_a", 4, Some("ses_a"), T0)).unwrap(),
        Some(5)
    );
    assert!(
        s.db.rows("SELECT 1 FROM account_sessions WHERE epoch < 0", &[])
            .is_empty()
    );
}

fn link(hash: u8, user: &str, purpose: Purpose, epoch: u64) -> EmailToken {
    EmailToken {
        token_hash: [hash; 32],
        purpose,
        user_id: user.into(),
        email: "c@example.com".into(),
        epoch,
        created_at: T0,
        expires_at: T0 + 10,
        used_at: None,
    }
}

impl S {
    fn add_links(&self, links: &[EmailToken]) {
        for l in links {
            self.db.exec(
                "INSERT INTO account_email_tokens \
                 (token_hash, purpose, user_id, email, epoch, created_at, expires_at, used_at) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                &[
                    (&l.token_hash).into(),
                    l.purpose.as_str().into(),
                    l.user_id.as_str().into(),
                    l.email.as_str().into(),
                    l.epoch.into(),
                    l.created_at.into(),
                    l.expires_at.into(),
                    l.used_at.into(),
                ],
            );
        }
    }
    fn unused_links(&self) -> Vec<u8> {
        self.db
            .rows(
                "SELECT token_hash FROM account_email_tokens WHERE used_at IS NULL ORDER BY 1",
                &[],
            )
            .iter()
            .map(|r| r.hash("token_hash").unwrap()[0])
            .collect()
    }
}

#[test]
fn an_address_change_spends_every_link_or_writes_nothing() {
    let s = setup();
    let good = link(1, "usr_a", Purpose::EmailChange, 3);
    s.add_links(&[
        good.clone(),
        link(2, "usr_a", Purpose::EmailChange, 3),
        link(3, "usr_a", Purpose::Reset, 3),
        link(4, "usr_a", Purpose::EmailChange, 2),
        link(5, "usr_b", Purpose::EmailChange, 3),
    ]);
    let change = |l: &EmailToken, display: &str, at: u64| {
        let changed = event("sev_1", &l.user_id, EventKind::EmailChanged, at);
        let key = display.to_lowercase();
        block_on(
            s.store
                .change_email(l, "old@example.com", display, &key, &changed),
        )
        .unwrap()
    };
    for (why, l, to, at) in [
        ("taken address", good.clone(), "B@example.com", T0),
        ("expired", good.clone(), "C@example.com", T0 + 10),
        (
            "stale epoch",
            link(4, "usr_a", Purpose::EmailChange, 2),
            "C@example.com",
            T0,
        ),
        (
            "other purpose",
            link(3, "usr_a", Purpose::Reset, 3),
            "C@example.com",
            T0,
        ),
        (
            "other user",
            link(1, "usr_b", Purpose::EmailChange, 3),
            "C@example.com",
            T0,
        ),
        (
            "unknown",
            link(9, "usr_a", Purpose::EmailChange, 3),
            "C@example.com",
            T0,
        ),
    ] {
        assert!(!s.unchanged(|| change(&l, to, at)), "{why}");
    }

    assert!(change(&good, "C@example.com", T0 + 1));
    let u = block_on(s.store.user("usr_a")).unwrap().unwrap();
    assert_eq!(
        (u.email.as_str(), u.email_key.as_str()),
        ("C@example.com", "c@example.com")
    );
    assert_eq!((u.email_verified_at, u.epoch), (Some(T0 + 1), 3));
    assert_eq!(s.unused_links(), [5], "only the other user's link is left");
    for l in [&good, &link(2, "usr_a", Purpose::EmailChange, 3)] {
        assert!(!s.unchanged(|| change(l, "d@example.com", T0 + 1)));
    }
}

#[test]
fn a_confirmation_applies_once_or_writes_nothing() {
    let s = setup();
    s.db.exec("UPDATE account_users SET email_verified_at = NULL", &[]);
    let good = link(1, "usr_a", Purpose::Verify, 3);
    s.add_links(&[
        good.clone(),
        link(2, "usr_a", Purpose::Verify, 3),
        link(3, "usr_a", Purpose::Reset, 3),
        link(4, "usr_a", Purpose::Verify, 2),
        link(5, "usr_b", Purpose::Verify, 3),
    ]);
    let confirm = |l: &EmailToken, at: u64| block_on(s.store.confirm_email(l, at)).unwrap();
    for (why, l, at) in [
        ("expired", good.clone(), T0 + 10),
        ("stale epoch", link(4, "usr_a", Purpose::Verify, 2), T0),
        ("other purpose", link(3, "usr_a", Purpose::Reset, 3), T0),
        ("other user", link(1, "usr_b", Purpose::Verify, 3), T0),
        ("unknown", link(9, "usr_a", Purpose::Verify, 3), T0),
    ] {
        assert!(!s.unchanged(|| confirm(&l, at)), "{why}");
    }

    assert!(confirm(&good, T0 + 1));
    let u = block_on(s.store.user("usr_a")).unwrap().unwrap();
    assert_eq!((u.email_verified_at, u.epoch), (Some(T0 + 1), 4));
    assert_eq!(s.unused_links(), [3, 5]);
    let left = s.db.rows("SELECT id FROM account_sessions", &[]);
    assert_eq!(left.len(), 1);
    assert_eq!(left[0].text("id").unwrap(), "ses_b");
    for l in [&good, &link(2, "usr_a", Purpose::Verify, 3)] {
        assert!(!s.unchanged(|| confirm(l, T0 + 1)));
    }
}

#[test]
fn a_refused_passkey_step_writes_nothing() {
    let s = setup();
    let add = |user, keep| {
        let (id, credential) = if user == "usr_a" {
            ("pk_a", 1)
        } else {
            ("pk_b", 2)
        };
        let passkey = passkey(id, user, credential);
        let events = added(user, 3);
        let added = s.store.insert_passkey(&passkey, &[], 3, keep, &events);
        let created = InsertPasskey::Created {
            epoch: 4,
            codes_saved: false,
        };
        assert_eq!(block_on(added).unwrap(), created);
    };
    add("usr_a", "ses_a");
    add("usr_b", "ses_b");
    let used = |id: &str, expected_count| PasskeyUse {
        id: id.into(),
        user_id: "usr_a".into(),
        expected_count,
        sign_count: 7,
        backed_up: true,
    };
    let receipt = ChallengeRecord {
        id: "chl_1".into(),
        purpose: ChallengePurpose::Reauth,
        user_id: Some("usr_a".into()),
        challenge: [7; 32],
        created_at: T0 + 1,
        expires_at: T0 + 2,
    };
    let step = |from: Option<&SessionRecord>, to: &SessionRecord, used: &PasskeyUse| {
        block_on(s.store.step_up_with_passkey(from, to, used, &receipt)).unwrap()
    };
    let (from, good) = (session("ses_a", "usr_a", 4, 2), used("pk_a", 0));
    let full = |epoch| session("ses_new", "usr_a", epoch, 2);
    for bad in [used("pk_a", 1), used("pk_b", 0), used("pk_x", 0)] {
        for from in [Some(&from), None] {
            let refused = s.unchanged(|| step(from, &full(4), &bad));
            assert_eq!(refused, StepUp::CodeRefused, "{bad:?}");
        }
    }
    let ended = session("ses_a2", "usr_a", 3, 1);
    let theirs = session("ses_b", "usr_a", 4, 2);
    for (from, epoch) in [(Some(&ended), 3), (Some(&theirs), 4), (None, 3), (None, 5)] {
        let refused = s.unchanged(|| step(from, &full(epoch), &good));
        assert_eq!(refused, StepUp::SessionEnded, "{from:?}");
    }

    assert_eq!(step(None, &full(4), &good), StepUp::Done);
    let saved = block_on(s.store.passkeys("usr_a")).unwrap().remove(0);
    let recorded = (saved.sign_count, saved.backed_up, saved.last_used_at);
    assert_eq!(recorded, (7, true, Some(T0 + 1)));
    let theirs = block_on(s.store.passkeys("usr_b")).unwrap().remove(0);
    assert_eq!((theirs.sign_count, theirs.last_used_at), (0, None));
    let mine = block_on(s.store.sessions("usr_a", T0)).unwrap();
    assert!(mine.contains(&from) && mine.contains(&full(4)), "{mine:?}");
}

#[test]
fn a_code_or_password_write_stays_with_its_user_and_a_refused_one_writes_nothing() {
    let code = FactorCode::Recovery { hash: [1; 32] };
    let from = session("ses_a", "usr_a", 3, 1);
    let reset = link(1, "usr_a", Purpose::Reset, 3);
    let setup = || {
        let s = setup();
        for (user, keep, first) in [("usr_a", "ses_a", 1), ("usr_b", "ses_b", 11)] {
            let set = [[1; 32], [2; 32]];
            assert!(
                block_on(
                    s.store
                        .replace_recovery_codes(&set, 3, keep, &codes_created(user, 3))
                )
                .unwrap()
            );
            s.add_links(&[
                link(first, user, Purpose::Reset, 3),
                link(first + 1, user, Purpose::Verify, 3),
            ]);
        }
        s
    };
    let theirs = |s: &S| -> Vec<String> {
        let rows = snapshot(&s.db).into_iter();
        rows.filter(|r| r.contains("usr_b")).collect()
    };
    let stale = |epoch| SessionRecord {
        epoch,
        ..from.clone()
    };
    let receipt = |id: &str| ChallengeRecord {
        id: id.into(),
        purpose: ChallengePurpose::Reauth,
        user_id: Some("usr_a".into()),
        challenge: [7; 32],
        created_at: T0,
        expires_at: T0 + 1,
    };
    let used = |id: &str| {
        event(
            &format!("sev_{id}"),
            "usr_a",
            EventKind::RecoveryCodeUsed,
            T0,
        )
    };
    let changed = event("sev_pw", "usr_a", EventKind::PasswordChanged, T0 + 1);

    let s = setup();
    let before = theirs(&s);
    let refused = |from: &SessionRecord| {
        let step = || {
            block_on(
                s.store
                    .step_up(from, from, &code, Some(&used("chl_1")), &receipt("chl_1")),
            )
            .unwrap()
        };
        assert_eq!(s.unchanged(step), StepUp::SessionEnded);
        let change = || block_on(s.store.change_password(from, from, "new", &changed)).unwrap();
        assert!(!s.unchanged(change));
    };
    for from in [stale(2), stale(4), session("ses_b", "usr_a", 3, 1)] {
        refused(&from);
    }
    let epoch = |n| format!("UPDATE account_users SET epoch = {n} WHERE id = 'usr_a'");
    s.db.exec(&epoch(4), &[]);
    refused(&from);
    s.db.exec(&epoch(3), &[]);
    let full = SessionRecord {
        level: 2,
        ..session("ses_new", "usr_a", 3, 2)
    };
    let step = |from, to, id| {
        block_on(
            s.store
                .step_up(from, to, &code, Some(&used(id)), &receipt(id)),
        )
        .unwrap()
    };
    let saved = |id| {
        let reauth = ChallengePurpose::Reauth;
        block_on(s.store.take_challenge(id, reauth, T0)).unwrap()
    };
    assert_eq!(step(&from, &full, "chl_1"), StepUp::Done);
    assert_eq!(s.session("ses_new"), (3, 2));
    assert_eq!(block_on(s.store.recovery_codes_left("usr_a")).unwrap(), 1);
    let other = session("ses_a2", "usr_a", 3, 1);
    assert_eq!(
        s.unchanged(|| step(&other, &other, "chl_2")),
        StepUp::CodeRefused
    );
    assert_eq!(saved("chl_2"), None);
    assert_eq!(
        saved("chl_1"),
        Some(receipt("chl_1")),
        "only the save left a receipt"
    );
    assert_eq!(theirs(&s), before);

    let s = setup();
    let next = session("ses_new", "usr_a", 4, 1);
    assert!(block_on(s.store.change_password(&from, &next, "new", &changed)).unwrap());
    let mine = block_on(s.store.sessions("usr_a", T0)).unwrap();
    assert_eq!(mine, [next]);
    assert_eq!(s.epoch("usr_a"), 4);
    assert_eq!(theirs(&s), before);

    let s = setup();
    let write = |link: &EmailToken, code, hash| {
        let done = event("sev_reset", &link.user_id, EventKind::PasswordReset, T0 + 1);
        let used = event(
            "sev_code",
            &link.user_id,
            EventKind::RecoveryCodeUsed,
            T0 + 1,
        );
        block_on(
            s.store
                .reset_password(link, Some(code), Some(&used), hash, &done),
        )
        .unwrap()
    };
    for bad in [
        link(1, "usr_a", Purpose::Reset, 2),
        link(1, "usr_b", Purpose::Reset, 3),
        link(2, "usr_a", Purpose::Reset, 3),
        link(9, "usr_a", Purpose::Reset, 3),
    ] {
        assert_eq!(
            s.unchanged(|| write(&bad, &code, "new")),
            ResetPassword::LinkUnusable
        );
    }
    assert_eq!(write(&reset, &code, "new"), ResetPassword::Saved);
    assert!(block_on(s.store.sessions("usr_a", T0)).unwrap().is_empty());
    assert_eq!(s.epoch("usr_a"), 4);
    assert_eq!(theirs(&s), before);
    assert_eq!(
        s.unchanged(|| write(&reset, &code, "newer")),
        ResetPassword::LinkUnusable
    );
}

fn add_setting_up(s: &S, id: &str, at: u64) {
    let ws = WorkspaceRecord {
        id: id.into(),
        name: "W".into(),
        tenant_id: None,
        state: WorkspaceState::SettingUp,
        provision_tried_at: None,
        created_at: at,
    };
    let owner = MemberRecord {
        workspace_id: id.into(),
        user_id: "usr_b".into(),
        role: Role::Owner,
        active: true,
        created_at: at,
    };
    assert_eq!(
        block_on(s.store.insert_workspace(&ws, &owner, 100, None)).unwrap(),
        InsertWorkspace::Created
    );
}

fn due(s: &S, now: u64, limit: usize) -> Vec<(String, Option<u64>)> {
    block_on(s.store.workspaces_setting_up(now, limit))
        .unwrap()
        .into_iter()
        .map(|w| (w.id, w.provision_tried_at))
        .collect()
}

#[test]
fn workspaces_still_setting_up_come_newest_first_once_due() {
    let s = setup();
    for (id, at) in [("ws_b", T0 + 2), ("ws_a", T0 + 1), ("ws_c", T0 + 3)] {
        add_setting_up(&s, id, at);
    }
    assert!(block_on(s.store.claim_provisioning("ws_b", T0 + 10)).unwrap());
    block_on(s.store.set_tenant("ws_c", "t_c")).unwrap();
    assert_eq!(due(&s, T0 + 10, 10), vec![("ws_a".to_owned(), None)]);
    let later = T0 + 10 + PROVISION_RETRY_MS;
    assert_eq!(
        due(&s, later, 10),
        vec![
            ("ws_b".to_owned(), Some(T0 + 10)),
            ("ws_a".to_owned(), None)
        ]
    );
    assert_eq!(due(&s, later, 1), vec![("ws_b".to_owned(), Some(T0 + 10))]);
    assert_eq!(
        block_on(s.store.owners("ws_a")).unwrap(),
        vec!["usr_b".to_owned()]
    );
}

#[test]
fn throttle_keys_are_stored_under_a_keyed_hash_only() {
    use kofra_account::ports::Throttle;
    use kofra_store::account::SqlThrottle;
    let db = Rc::new(SqliteDb::new());
    let a = SqlThrottle::new(Rc::clone(&db), [1; 32]);
    let b = SqlThrottle::new(Rc::clone(&db), [2; 32]);
    let key = "login:ip:198.51.100.23";
    assert_ne!(a.key_hash(key), b.key_hash(key));
    assert_eq!(block_on(a.hit(key, 1, 60_000, T0)).unwrap(), None);
    assert_eq!(block_on(a.hit(key, 1, 60_000, T0)).unwrap(), Some(60));
    let stored = db.rows("SELECT key_hash FROM account_throttle", &[]);
    assert_eq!(stored.len(), 1);
    assert_eq!(stored[0].hash("key_hash").unwrap(), a.key_hash(key));
    use sha2::{Digest, Sha256};
    let plain: [u8; 32] = Sha256::digest(key.as_bytes()).into();
    assert_ne!(stored[0].hash("key_hash").unwrap(), plain);
    assert_eq!(block_on(a.hit(key, 1, 60_000, T0 + 60_000)).unwrap(), None);
}

#[test]
fn a_late_hit_from_an_older_window_counts_in_the_newer_one() {
    use kofra_account::{memory::MemoryThrottle, ports::Throttle};
    use kofra_store::account::SqlThrottle;
    let db = Rc::new(SqliteDb::new());
    let t = SqlThrottle::new(Rc::clone(&db), [1; 32]);
    let m = MemoryThrottle::default();
    let w = 60_000;
    let next = (T0 / w + 1) * w;
    for (now, want) in [(next + 10, None), (next - 5, None), (next + 20, Some(60))] {
        assert_eq!(block_on(t.hit("k", 2, w, now)).unwrap(), want);
        assert_eq!(block_on(m.hit("k", 2, w, now)).unwrap(), want);
    }
    let r = &db.rows("SELECT window_start, hits FROM account_throttle", &[])[0];
    assert_eq!(
        (r.u64("window_start").unwrap(), r.u64("hits").unwrap()),
        (next, 3)
    );
}

#[test]
fn a_refused_workspace_insert_never_adds_to_an_existing_workspace() {
    let s = setup();
    let ws = WorkspaceRecord {
        id: "ws_1".into(),
        name: "W".into(),
        tenant_id: None,
        state: WorkspaceState::SettingUp,
        provision_tried_at: Some(T0),
        created_at: T0,
    };
    let owner = |user: &str| MemberRecord {
        workspace_id: "ws_1".into(),
        user_id: user.into(),
        role: Role::Owner,
        active: true,
        created_at: T0,
    };
    assert_eq!(
        block_on(s.store.insert_workspace(&ws, &owner("usr_a"), 1, None)).unwrap(),
        InsertWorkspace::Created
    );
    let p = s.db.rows(
        "SELECT tried_at FROM account_provisioning WHERE workspace_id = 'ws_1'",
        &[],
    );
    assert_eq!(p[0].u64("tried_at").unwrap(), T0);
    for tried in [None, Some(T0 + 5)] {
        let mut again = ws.clone();
        again.provision_tried_at = tried;
        assert_eq!(
            s.unchanged(
                || block_on(s.store.insert_workspace(&again, &owner("usr_b"), 0, None)).unwrap()
            ),
            InsertWorkspace::LimitReached
        );
    }
    s.db.exec("DELETE FROM account_provisioning", &[]);
    let mut again = ws.clone();
    again.provision_tried_at = Some(T0 + 6);
    s.unchanged(|| {
        assert!(block_on(s.store.insert_workspace(&again, &owner("usr_b"), 5, None)).is_err());
    });
}

#[test]
fn stuck_workspaces_back_off_and_never_hold_back_a_new_one() {
    const DAY: u64 = 24 * 60 * 60 * 1000;
    let s = setup();
    for i in 0..12 {
        let id = format!("ws_old{i:02}");
        add_setting_up(&s, &id, T0);
        assert!(block_on(s.store.claim_provisioning(&id, T0 + DAY)).unwrap());
    }
    let new_at = T0 + DAY + 5_000;
    add_setting_up(&s, "ws_new", new_at);
    assert!(block_on(s.store.claim_provisioning("ws_new", new_at)).unwrap());
    assert!(due(&s, new_at + PROVISION_RETRY_MS - 1, 10).is_empty());
    assert_eq!(
        due(&s, new_at + PROVISION_RETRY_MS, 10),
        vec![("ws_new".to_owned(), Some(new_at))]
    );
    assert_eq!(provision_backoff_ms(DAY), PROVISION_RETRY_MAX_MS);
    assert!(
        due(&s, T0 + DAY + PROVISION_RETRY_MAX_MS - 1, 10)
            .iter()
            .all(|(id, _)| id == "ws_new")
    );
    let all = due(&s, T0 + DAY + PROVISION_RETRY_MAX_MS, 10);
    assert_eq!(all.len(), 10);
    assert_eq!(all[0].0, "ws_new");
    let deadline = T0 + DAY + PROVISION_RETRY_MAX_MS;
    assert!(
        s.unchanged(|| !block_on(s.store.claim_provisioning("ws_old00", deadline - 1)).unwrap())
    );
    assert!(block_on(s.store.claim_provisioning("ws_old00", deadline)).unwrap());
    assert!(s.unchanged(|| !block_on(s.store.claim_provisioning("ws_old00", deadline)).unwrap()));
    assert_eq!(provision_backoff_ms(0), PROVISION_RETRY_MS);
    assert_eq!(
        provision_backoff_ms(10 * PROVISION_RETRY_MS),
        5 * PROVISION_RETRY_MS
    );
}

#[test]
fn a_saturated_retry_queue_still_serves_the_longest_overdue() {
    let s = setup();
    add_setting_up(&s, "ws_old", T0);
    assert!(block_on(s.store.claim_provisioning("ws_old", T0)).unwrap());
    let later = T0 + 10 * PROVISION_RETRY_MS;
    for i in 0..12 {
        add_setting_up(&s, &format!("ws_new{i:02}"), later + i);
    }
    let batch = due(&s, later + 100, 10);
    assert_eq!(batch.len(), 10);
    assert_eq!(batch[0].0, "ws_new11");
    assert!(batch.iter().any(|(id, _)| id == "ws_old"), "{batch:?}");
    let two = due(&s, later + 100, 2);
    assert_eq!(two.len(), 2);
    assert_eq!(two[0].0, "ws_new11");
    assert_eq!(two[1].0, "ws_old");
}

#[test]
fn disabling_a_pending_totp_setup_refuses_without_writing() {
    let s = setup();
    s.pending_totp("usr_a", b"pending-only");
    assert_eq!(s.unchanged(|| s.disable_totp(3, "ses_a")), None);
    let row = block_on(s.store.totp("usr_a")).unwrap().unwrap();
    assert!(!row.enabled);
}

#[test]
fn revoked_or_stale_sessions_refuse_all_session_bound_writes() {
    let s = setup();
    assert_eq!(
        block_on(s.store.insert_passkey(
            &passkey("pk_1", "usr_a", 1),
            &[],
            3,
            "ses_a",
            &added("usr_a", 3)
        ))
        .unwrap(),
        InsertPasskey::Created {
            epoch: 4,
            codes_saved: false,
        }
    );
    let ws = WorkspaceRecord {
        id: "ws_raced".into(),
        name: "W".into(),
        tenant_id: None,
        state: WorkspaceState::SettingUp,
        provision_tried_at: None,
        created_at: T0,
    };
    let owner = MemberRecord {
        workspace_id: "ws_raced".into(),
        user_id: "usr_a".into(),
        role: Role::Owner,
        active: true,
        created_at: T0,
    };
    let change_link = link(77, "usr_a", Purpose::EmailChange, 4);

    for (epoch, keep) in [(4, "ses_gone"), (4, "ses_b"), (4, "ses_a2"), (3, "ses_a")] {
        assert!(!s.unchanged(|| {
            block_on(s.store.set_name("usr_a", "Moved", epoch, keep, T0 + 1)).unwrap()
        }));
        assert!(!s.unchanged(|| {
            block_on(
                s.store
                    .insert_email_token(&change_link, Some((keep, epoch))),
            )
            .unwrap()
        }));
        assert!(!s.unchanged(|| {
            block_on(s.store.begin_totp(&pending("usr_a", b"s"), epoch, keep)).unwrap()
        }));
        assert!(!s.unchanged(|| {
            block_on(s.store.replace_recovery_codes(
                &[[8; 32]],
                epoch,
                keep,
                &codes_created("usr_a", epoch),
            ))
            .unwrap()
        }));
        assert_eq!(
            s.unchanged(|| {
                block_on(
                    s.store
                        .insert_workspace(&ws, &owner, 5, Some((keep, epoch))),
                )
                .unwrap()
            }),
            InsertWorkspace::Stale
        );
        assert_eq!(
            s.unchanged(|| {
                block_on(s.store.rename_passkey("usr_a", "pk_1", "New", epoch, keep)).unwrap()
            }),
            RenamePasskey::Stale
        );
        assert!(
            !s.unchanged(|| { block_on(s.store.check_session("usr_a", keep, epoch)).unwrap() })
        );
        assert_eq!(
            s.unchanged(|| {
                block_on(
                    s.store
                        .delete_session("usr_a", "ses_a", Some((keep, epoch))),
                )
                .unwrap()
            }),
            DeleteSession::Stale
        );
        assert_eq!(
            s.unchanged(|| {
                block_on(s.store.delete_sessions("usr_a", Some(keep), Some(epoch))).unwrap()
            }),
            None
        );
        let challenge = ChallengeRecord {
            id: "chl_raced".into(),
            purpose: ChallengePurpose::Register,
            user_id: Some("usr_a".into()),
            challenge: [9; 32],
            created_at: T0 + 1,
            expires_at: T0 + 100,
        };
        assert!(!s.unchanged(|| {
            block_on(s.store.insert_challenge(&challenge, Some((keep, epoch)))).unwrap()
        }));
    }

    assert!(block_on(s.store.set_name("usr_a", "Renamed", 4, "ses_a", T0 + 1)).unwrap());
    assert_eq!(
        block_on(s.store.rename_passkey("usr_a", "pk_1", "New", 4, "ses_a")).unwrap(),
        RenamePasskey::Renamed
    );
    assert_eq!(
        s.unchanged(|| {
            block_on(
                s.store
                    .rename_passkey("usr_a", "pk_missing", "New", 4, "ses_a"),
            )
            .unwrap()
        }),
        RenamePasskey::NotFound
    );
}

#[test]
fn stale_user_epoch_refuses_session_insert_update_and_touch() {
    let s = setup();
    let stale_new = session("ses_stale", "usr_a", 2, 1);
    assert!(!s.unchanged(|| block_on(s.store.insert_session(&stale_new)).unwrap()));

    let mut ses_a = session("ses_a", "usr_a", 3, 2);
    ses_a.last_seen_at = T0 + 100;
    s.db.exec("UPDATE account_users SET epoch = 4 WHERE id = 'usr_a'", &[]);
    assert!(!s.unchanged(|| block_on(s.store.update_session(&ses_a)).unwrap()));
    assert!(!s.unchanged(|| block_on(s.store.touch_session("ses_a", 3, T0 + 200)).unwrap()));
    assert!(!s.unchanged(|| {
        block_on(
            s.store
                .insert_email_token(&link(88, "usr_a", Purpose::Reset, 3), None),
        )
        .unwrap()
    }));
}

#[test]
fn sign_up_retires_every_unused_invite_for_that_email() {
    let s = setup();
    let make = |id: &str, h: u8| InviteRecord {
        id: id.into(),
        token_hash: [h; 32],
        email_key: "dup@example.com".into(),
        created_at: T0,
        expires_at: T0 + 100,
        used_at: None,
    };
    block_on(s.store.insert_invite(&make("inv_1", 11))).unwrap();
    block_on(s.store.insert_invite(&make("inv_2", 12))).unwrap();
    assert_eq!(
        block_on(s.store.insert_user(
            &user("usr_dup", "dup@example.com"),
            Some(&[11; 32]),
            None,
            T0,
            None,
        ))
        .unwrap(),
        InsertUser::Created
    );
    assert_eq!(
        block_on(s.store.invite(&[11; 32]))
            .unwrap()
            .unwrap()
            .used_at,
        Some(T0)
    );
    assert_eq!(
        block_on(s.store.invite(&[12; 32]))
            .unwrap()
            .unwrap()
            .used_at,
        Some(T0)
    );
}

#[test]
fn step_up_refuses_pending_totp_without_writing() {
    let s = setup();
    s.pending_totp("usr_a", b"not-enabled");
    let from = session("ses_a", "usr_a", 3, 1);
    let to = session("ses_step", "usr_a", 3, 2);
    let receipt = ChallengeRecord {
        id: "chl_pending".into(),
        purpose: ChallengePurpose::Reauth,
        user_id: Some("usr_a".into()),
        challenge: [3; 32],
        created_at: T0 + 1,
        expires_at: T0 + 2,
    };
    assert_eq!(
        s.unchanged(|| {
            block_on(
                s.store
                    .step_up(&from, &to, &FactorCode::Totp { step: 1 }, None, &receipt),
            )
            .unwrap()
        }),
        StepUp::CodeRefused
    );
}
