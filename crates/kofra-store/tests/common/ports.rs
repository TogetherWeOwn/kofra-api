#![allow(dead_code)]

use std::{cell::Cell, rc::Rc};

use kofra_account::{
    Accounts,
    handler::{Request, Response},
    memory::{MemoryBreach, MemoryMailer, StubTenancy, TestEnv},
    model::{
        ChallengePurpose, ChallengeRecord, EmailToken, EventNotice, FactorAdded, FactorCode,
        InviteRecord, MemberRecord, PasskeyRecord, PasskeyUse, Purpose, SecurityEvent,
        SessionRecord, Stage, TotpRecord, UserRecord, WorkspaceRecord, WorkspaceState,
    },
    ports::{
        DeletePasskey, DeleteSession, InsertPasskey, InsertUser, InsertWorkspace, PortError,
        PortResult, Ports, RemovalNotice, RenamePasskey, ResetPassword, StepUp, Store,
        UserSecuritySummary,
    },
    service::SESSION_IDLE_MS,
};
use kofra_store::{
    Value,
    account::{SqlStore, SqlThrottle},
};

use super::sqlite::SqliteDb;

pub struct SqlTestStore {
    pub inner: SqlStore<Rc<SqliteDb>>,
    pub db: Rc<SqliteDb>,
    pub equalised: Cell<u32>,
    pub expire_link_before_next_write: Cell<bool>,
    pub bump_epoch_before_passkey_insert: Cell<bool>,
    pub raise_epoch_before_next_write: Cell<bool>,
    pub restamp_before_next_session_update: Cell<bool>,
    pub race_next_sign_up: Cell<bool>,
    pub race_next_code_use: Cell<bool>,
    pub fail_next_step_up: Cell<bool>,
    pub race_next_passkey_use: Cell<bool>,
    pub race_next_session_delete: Cell<bool>,
    pub race_next_workspace: Cell<bool>,
    pub fail: Cell<Option<PortError>>,
}

impl SqlTestStore {
    pub fn add_invite(&self, invite: InviteRecord) {
        pollster::block_on(self.inner.insert_invite(&invite)).unwrap();
    }

    pub fn all_sessions(&self) -> Vec<SessionRecord> {
        self.db
            .rows(
                "SELECT id, user_id, epoch, token_hash, stage, level, step_at, created_at,
                        last_seen_at, expires_at, ip, country, user_agent
                 FROM account_sessions ORDER BY rowid",
                &[],
            )
            .into_iter()
            .map(|row| SessionRecord {
                id: row.text("id").unwrap(),
                user_id: row.text("user_id").unwrap(),
                epoch: row.u64("epoch").unwrap(),
                token_hash: row.hash("token_hash").unwrap(),
                stage: match row.text("stage").unwrap().as_str() {
                    "full" => Stage::Full,
                    "second_step" => Stage::SecondStep,
                    stage => panic!("unexpected session stage: {stage}"),
                },
                level: u8::try_from(row.u64("level").unwrap()).unwrap(),
                step_at: row.u64("step_at").unwrap(),
                created_at: row.u64("created_at").unwrap(),
                last_seen_at: row.u64("last_seen_at").unwrap(),
                expires_at: row.u64("expires_at").unwrap(),
                ip: row.opt_text("ip").unwrap(),
                country: row.opt_text("country").unwrap(),
                user_agent: row.text("user_agent").unwrap(),
            })
            .collect()
    }

    pub fn all_workspaces(&self) -> Vec<WorkspaceRecord> {
        self.db
            .rows(
                "SELECT w.id, w.name, w.tenant_id, w.state, p.tried_at, w.created_at
                 FROM api_workspaces w LEFT JOIN account_provisioning p ON p.workspace_id = w.id
                 ORDER BY w.rowid",
                &[],
            )
            .into_iter()
            .map(|row| WorkspaceRecord {
                id: row.text("id").unwrap(),
                name: row.text("name").unwrap(),
                tenant_id: row.opt_text("tenant_id").unwrap(),
                state: match row.text("state").unwrap().as_str() {
                    "setting_up" => WorkspaceState::SettingUp,
                    "active" => WorkspaceState::Active,
                    "closed" => WorkspaceState::Closed,
                    state => panic!("unexpected workspace state: {state}"),
                },
                provision_tried_at: row.opt_u64("tried_at").unwrap(),
                created_at: row.u64("created_at").unwrap(),
            })
            .collect()
    }

    pub fn challenge_count(&self) -> usize {
        let rows = self
            .db
            .rows("SELECT COUNT(*) AS count FROM account_challenges", &[]);
        usize::try_from(rows[0].u64("count").unwrap()).unwrap()
    }

    pub fn set_totp_row(&self, record: TotpRecord) {
        self.db.exec(
            "INSERT OR REPLACE INTO account_totp_credentials
             (user_id, sealed, enabled, last_step, created_at) VALUES (?1, ?2, ?3, ?4, ?5)",
            &[
                Value::from(record.user_id),
                Value::from(record.sealed),
                Value::from(record.enabled),
                Value::from(record.last_step),
                Value::from(record.created_at),
            ],
        );
    }

    pub fn totp_row(&self, user_id: &str) -> Option<TotpRecord> {
        self.db
            .rows(
                "SELECT user_id, sealed, enabled, last_step, created_at
                 FROM account_totp_credentials WHERE user_id = ?1",
                &[Value::from(user_id)],
            )
            .first()
            .map(|row| TotpRecord {
                user_id: row.text("user_id").unwrap(),
                sealed: row.blob("sealed").unwrap(),
                enabled: row.bool("enabled").unwrap(),
                last_step: row.u64("last_step").unwrap(),
                created_at: row.u64("created_at").unwrap(),
            })
    }

    pub fn outage_hit(&self) -> bool {
        self.db.outage_hit.get()
    }

    pub fn set_outage_after(&self, steps: Option<u32>) {
        self.db.outage_after.set(steps);
        self.db.outage_once.set(false);
    }

    /// Fails one step after `steps` more, then works again.
    pub fn fail_once_after(&self, steps: u32) {
        self.db.outage_after.set(Some(steps));
        self.db.outage_once.set(true);
    }

    fn check(&self) -> PortResult<()> {
        match self.fail.get() {
            Some(error) => Err(error),
            None => Ok(()),
        }
    }

    fn raise_epoch(&self, user_id: &str, now_ms: u64) {
        self.db.exec(
            "UPDATE account_users SET epoch = epoch + 1, updated_at = ?2 WHERE id = ?1",
            &[Value::from(user_id), Value::from(now_ms)],
        );
    }

    fn race_credential_write(&self, user_id: &str, now_ms: u64) {
        if self.raise_epoch_before_next_write.replace(false) {
            self.raise_epoch(user_id, now_ms);
        }
    }

    fn race_session_write(&self, user_id: &str) {
        if self.race_next_session_delete.replace(false) {
            self.db.exec(
                "DELETE FROM account_sessions WHERE user_id = ?1",
                &[Value::from(user_id)],
            );
        }
    }

    fn race_restamp(&self, session: &SessionRecord, now_ms: u64) {
        if self.restamp_before_next_session_update.replace(false) {
            self.raise_epoch(&session.user_id, now_ms);
            self.db.exec(
                "UPDATE account_sessions
                 SET epoch = (SELECT epoch FROM account_users WHERE id = ?2), level = 1
                 WHERE id = ?1 AND user_id = ?2",
                &[Value::from(&session.id), Value::from(&session.user_id)],
            );
        }
    }

    fn race_code_use(&self, user_id: &str, code: &FactorCode, now_ms: u64) {
        if self.race_next_code_use.replace(false) {
            match code {
                FactorCode::Totp { step } => self.db.exec(
                    "UPDATE account_totp_credentials SET last_step = ?2 WHERE user_id = ?1",
                    &[Value::from(user_id), Value::from(*step)],
                ),
                FactorCode::Recovery { hash } => self.db.exec(
                    "UPDATE account_recovery_codes SET used_at = ?3
                     WHERE user_id = ?1 AND code_hash = ?2",
                    &[Value::from(user_id), Value::from(hash), Value::from(now_ms)],
                ),
            };
        }
    }

    fn race_link_expiry(&self, hash: &[u8; 32], now_ms: u64) {
        if self.expire_link_before_next_write.replace(false) {
            self.db.exec(
                "UPDATE account_email_tokens SET expires_at = ?2 WHERE token_hash = ?1",
                &[Value::from(hash), Value::from(now_ms)],
            );
        }
    }
}

impl Store for SqlTestStore {
    async fn user(&self, id: &str) -> PortResult<Option<UserRecord>> {
        self.check()?;
        self.inner.user(id).await
    }

    async fn user_by_email(&self, email_key: &str) -> PortResult<Option<UserRecord>> {
        self.check()?;
        self.inner.user_by_email(email_key).await
    }

    async fn insert_user(
        &self,
        user: &UserRecord,
        invite: Option<&[u8; 32]>,
        link: Option<&EmailToken>,
        now_ms: u64,
        legal_version: Option<&str>,
    ) -> PortResult<InsertUser> {
        self.check()?;
        if self.race_next_sign_up.replace(false) {
            self.db.exec(
                "INSERT INTO account_users (id, email, email_key, name, password_hash, epoch,
                                            created_at, updated_at)
                 VALUES (?1 || 'x', ?2, ?3, ?4, ?5, 0, ?6, ?6)",
                &[
                    Value::from(&user.id),
                    Value::from(&user.email),
                    Value::from(&user.email_key),
                    Value::from(&user.name),
                    Value::from(&user.password_hash),
                    Value::from(now_ms),
                ],
            );
        }
        self.inner
            .insert_user(user, invite, link, now_ms, legal_version)
            .await
    }

    async fn set_name(
        &self,
        user_id: &str,
        name: &str,
        expected_epoch: u64,
        keep: &str,
        now_ms: u64,
    ) -> PortResult<bool> {
        self.race_credential_write(user_id, now_ms);
        self.race_session_write(user_id);
        self.check()?;
        self.inner
            .set_name(user_id, name, expected_epoch, keep, now_ms)
            .await
    }

    async fn change_password(
        &self,
        from: &SessionRecord,
        to: &SessionRecord,
        hash: &str,
        changed: &SecurityEvent,
    ) -> PortResult<bool> {
        self.race_credential_write(&from.user_id, changed.at);
        self.race_session_write(&from.user_id);
        self.check()?;
        self.inner.change_password(from, to, hash, changed).await
    }

    async fn reset_password(
        &self,
        link: &EmailToken,
        code: Option<&FactorCode>,
        used: Option<&SecurityEvent>,
        hash: &str,
        reset: &SecurityEvent,
    ) -> PortResult<ResetPassword> {
        let now_ms = reset.at;
        self.race_credential_write(&link.user_id, now_ms);
        self.race_link_expiry(&link.token_hash, now_ms);
        if let Some(code) = code {
            self.race_code_use(&link.user_id, code, now_ms);
        }
        self.check()?;
        self.inner
            .reset_password(link, code, used, hash, reset)
            .await
    }

    async fn bump_epoch(
        &self,
        user_id: &str,
        expected_epoch: u64,
        keep: Option<&str>,
        now_ms: u64,
    ) -> PortResult<Option<u64>> {
        self.race_credential_write(user_id, now_ms);
        self.check()?;
        self.inner
            .bump_epoch(user_id, expected_epoch, keep, now_ms)
            .await
    }

    async fn confirm_email(&self, link: &EmailToken, now_ms: u64) -> PortResult<bool> {
        self.race_credential_write(&link.user_id, now_ms);
        self.check()?;
        self.inner.confirm_email(link, now_ms).await
    }

    async fn change_email(
        &self,
        link: &EmailToken,
        old: &str,
        display: &str,
        key: &str,
        changed: &SecurityEvent,
    ) -> PortResult<bool> {
        self.race_credential_write(&link.user_id, changed.at);
        self.check()?;
        self.inner
            .change_email(link, old, display, key, changed)
            .await
    }

    async fn insert_session(&self, session: &SessionRecord) -> PortResult<bool> {
        self.race_credential_write(&session.user_id, session.created_at);
        self.check()?;
        self.inner.insert_session(session).await
    }

    async fn session_by_hash(&self, hash: &[u8; 32]) -> PortResult<Option<SessionRecord>> {
        self.check()?;
        self.inner.session_by_hash(hash).await
    }

    async fn update_session(&self, session: &SessionRecord) -> PortResult<bool> {
        self.race_credential_write(&session.user_id, session.last_seen_at);
        self.race_restamp(session, session.last_seen_at);
        self.check()?;
        self.inner.update_session(session).await
    }

    async fn step_up(
        &self,
        from: &SessionRecord,
        to: &SessionRecord,
        code: &FactorCode,
        used: Option<&SecurityEvent>,
        receipt: &ChallengeRecord,
    ) -> PortResult<StepUp> {
        let now_ms = receipt.created_at;
        self.race_session_write(&from.user_id);
        self.race_restamp(from, now_ms);
        self.race_code_use(&from.user_id, code, now_ms);
        if self.fail_next_step_up.replace(false) {
            self.fail_once_after(0);
        }
        self.check()?;
        self.inner.step_up(from, to, code, used, receipt).await
    }

    async fn step_up_with_passkey(
        &self,
        from: Option<&SessionRecord>,
        to: &SessionRecord,
        used: &PasskeyUse,
        receipt: &ChallengeRecord,
    ) -> PortResult<StepUp> {
        self.race_session_write(&used.user_id);
        if let Some(from) = from {
            self.race_restamp(from, receipt.created_at);
        }
        if self.race_next_passkey_use.replace(false) {
            self.db.exec(
                "UPDATE account_passkeys SET sign_count = ?2 WHERE id = ?1",
                &[Value::from(&used.id), Value::from(used.sign_count)],
            );
        }
        self.check()?;
        self.inner
            .step_up_with_passkey(from, to, used, receipt)
            .await
    }

    async fn touch_session(&self, id: &str, epoch: u64, last_seen_at: u64) -> PortResult<bool> {
        self.check()?;
        self.inner.touch_session(id, epoch, last_seen_at).await
    }

    async fn check_session(
        &self,
        user_id: &str,
        keep: &str,
        expected_epoch: u64,
    ) -> PortResult<bool> {
        self.race_credential_write(user_id, 0);
        self.race_session_write(user_id);
        self.check()?;
        self.inner
            .check_session(user_id, keep, expected_epoch)
            .await
    }

    async fn delete_session(
        &self,
        user_id: &str,
        id: &str,
        caller: Option<(&str, u64)>,
    ) -> PortResult<DeleteSession> {
        if caller.is_some() {
            self.race_credential_write(user_id, 0);
        }
        self.check()?;
        self.race_session_write(user_id);
        self.inner.delete_session(user_id, id, caller).await
    }

    async fn delete_sessions(
        &self,
        user_id: &str,
        keep: Option<&str>,
        expected_epoch: Option<u64>,
    ) -> PortResult<Option<u32>> {
        if keep.is_some() && expected_epoch.is_some() {
            self.race_credential_write(user_id, 0);
            self.race_session_write(user_id);
        }
        self.check()?;
        self.inner
            .delete_sessions(user_id, keep, expected_epoch)
            .await
    }

    async fn sessions(&self, user_id: &str, now_ms: u64) -> PortResult<Vec<SessionRecord>> {
        self.check()?;
        self.inner.sessions(user_id, now_ms).await
    }

    async fn insert_email_token(
        &self,
        token: &EmailToken,
        session: Option<(&str, u64)>,
    ) -> PortResult<bool> {
        if session.is_some() {
            self.race_credential_write(&token.user_id, token.created_at);
            self.race_session_write(&token.user_id);
        }
        self.check()?;
        self.inner.insert_email_token(token, session).await
    }

    async fn email_token(
        &self,
        hash: &[u8; 32],
        purpose: Purpose,
        now_ms: u64,
    ) -> PortResult<Option<EmailToken>> {
        self.check()?;
        self.inner.email_token(hash, purpose, now_ms).await
    }

    async fn take_email_token(
        &self,
        hash: &[u8; 32],
        purpose: Purpose,
        now_ms: u64,
    ) -> PortResult<Option<EmailToken>> {
        self.check()?;
        self.race_link_expiry(hash, now_ms);
        self.inner.take_email_token(hash, purpose, now_ms).await
    }

    async fn invite(&self, hash: &[u8; 32]) -> PortResult<Option<InviteRecord>> {
        self.check()?;
        self.inner.invite(hash).await
    }

    async fn totp(&self, user_id: &str) -> PortResult<Option<TotpRecord>> {
        self.check()?;
        self.inner.totp(user_id).await
    }

    async fn begin_totp(
        &self,
        record: &TotpRecord,
        expected_epoch: u64,
        keep: &str,
    ) -> PortResult<bool> {
        self.race_credential_write(&record.user_id, record.created_at);
        self.race_session_write(&record.user_id);
        self.check()?;
        self.inner.begin_totp(record, expected_epoch, keep).await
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
        self.race_credential_write(&pending.user_id, added.factor.at);
        self.check()?;
        self.inner
            .enable_totp(pending, step, first_codes, expected_epoch, keep, added)
            .await
    }

    async fn disable_totp(
        &self,
        expected_epoch: u64,
        keep: &str,
        removed: &SecurityEvent,
    ) -> PortResult<Option<(u64, bool)>> {
        self.race_credential_write(&removed.user_id, removed.at);
        self.check()?;
        self.inner.disable_totp(expected_epoch, keep, removed).await
    }

    async fn replace_recovery_codes(
        &self,
        hashes: &[[u8; 32]],
        expected_epoch: u64,
        keep: &str,
        created: &SecurityEvent,
    ) -> PortResult<bool> {
        self.race_credential_write(&created.user_id, created.at);
        self.race_session_write(&created.user_id);
        self.check()?;
        self.inner
            .replace_recovery_codes(hashes, expected_epoch, keep, created)
            .await
    }

    async fn recovery_codes_left(&self, user_id: &str) -> PortResult<u32> {
        self.check()?;
        self.inner.recovery_codes_left(user_id).await
    }

    async fn user_security_summary(&self, user_id: &str) -> PortResult<UserSecuritySummary> {
        self.check()?;
        self.inner.user_security_summary(user_id).await
    }

    async fn memberships(&self, user_id: &str) -> PortResult<Vec<(WorkspaceRecord, MemberRecord)>> {
        self.check()?;
        self.inner.memberships(user_id).await
    }

    async fn owned_workspaces(&self, user_id: &str) -> PortResult<u32> {
        self.check()?;
        self.inner.owned_workspaces(user_id).await
    }

    async fn insert_workspace(
        &self,
        workspace: &WorkspaceRecord,
        owner: &MemberRecord,
        max_owned: u32,
        session: Option<(&str, u64)>,
    ) -> PortResult<InsertWorkspace> {
        if session.is_some() {
            self.race_credential_write(&owner.user_id, workspace.created_at);
            self.race_session_write(&owner.user_id);
        }
        self.check()?;
        if self.race_next_workspace.replace(false) {
            self.inner
                .insert_workspace(workspace, owner, max_owned, session)
                .await?;
        }
        self.inner
            .insert_workspace(workspace, owner, max_owned, session)
            .await
    }

    async fn claim_provisioning(&self, workspace_id: &str, now_ms: u64) -> PortResult<bool> {
        self.check()?;
        self.inner.claim_provisioning(workspace_id, now_ms).await
    }

    async fn set_tenant(&self, workspace_id: &str, tenant_id: &str) -> PortResult<()> {
        self.check()?;
        self.inner.set_tenant(workspace_id, tenant_id).await
    }

    async fn close_workspace(&self, workspace_id: &str) -> PortResult<()> {
        self.check()?;
        self.inner.close_workspace(workspace_id).await
    }

    async fn workspaces_setting_up(
        &self,
        now_ms: u64,
        limit: usize,
    ) -> PortResult<Vec<WorkspaceRecord>> {
        self.check()?;
        self.inner.workspaces_setting_up(now_ms, limit).await
    }

    async fn owners(&self, workspace_id: &str) -> PortResult<Vec<String>> {
        self.check()?;
        self.inner.owners(workspace_id).await
    }

    async fn equalise(&self) -> PortResult<()> {
        self.check()?;
        self.inner.equalise().await?;
        self.equalised.set(self.equalised.get() + 1);
        Ok(())
    }

    async fn insert_event(&self, event: &SecurityEvent) -> PortResult<()> {
        self.check()?;
        self.inner.insert_event(event).await
    }

    async fn has_event(&self, id: &str) -> PortResult<bool> {
        self.check()?;
        self.inner.has_event(id).await
    }

    async fn events(&self, user_id: &str, limit: usize) -> PortResult<Vec<SecurityEvent>> {
        self.check()?;
        self.inner.events(user_id, limit).await
    }

    async fn claim_notices(
        &self,
        only: Option<&str>,
        now_ms: u64,
        limit: usize,
    ) -> PortResult<Vec<RemovalNotice>> {
        self.check()?;
        self.inner.claim_notices(only, now_ms, limit).await
    }

    async fn claim_event_notices(
        &self,
        only: Option<&str>,
        now_ms: u64,
        limit: usize,
    ) -> PortResult<Vec<EventNotice>> {
        self.check()?;
        self.inner.claim_event_notices(only, now_ms, limit).await
    }

    async fn finish_notice(&self, event_id: &str) -> PortResult<()> {
        self.check()?;
        self.inner.finish_notice(event_id).await
    }

    async fn insert_passkey(
        &self,
        passkey: &PasskeyRecord,
        first_codes: &[[u8; 32]],
        expected_epoch: u64,
        keep: &str,
        added: &FactorAdded,
    ) -> PortResult<InsertPasskey> {
        self.check()?;
        if self.bump_epoch_before_passkey_insert.replace(false) {
            self.db.exec(
                "UPDATE account_users SET epoch = epoch + 1 WHERE id = ?1",
                &[Value::from(&passkey.user_id)],
            );
        }
        self.race_credential_write(&passkey.user_id, added.factor.at);
        self.inner
            .insert_passkey(passkey, first_codes, expected_epoch, keep, added)
            .await
    }

    async fn passkey_by_credential(
        &self,
        credential_id: &[u8],
    ) -> PortResult<Option<PasskeyRecord>> {
        self.check()?;
        self.inner.passkey_by_credential(credential_id).await
    }

    async fn passkeys(&self, user_id: &str) -> PortResult<Vec<PasskeyRecord>> {
        self.check()?;
        self.inner.passkeys(user_id).await
    }

    async fn rename_passkey(
        &self,
        user_id: &str,
        id: &str,
        name: &str,
        expected_epoch: u64,
        keep: &str,
    ) -> PortResult<RenamePasskey> {
        self.race_credential_write(user_id, 0);
        self.race_session_write(user_id);
        self.check()?;
        self.inner
            .rename_passkey(user_id, id, name, expected_epoch, keep)
            .await
    }

    async fn delete_passkey(
        &self,
        id: &str,
        expected_epoch: u64,
        keep: &str,
        removed: &SecurityEvent,
    ) -> PortResult<DeletePasskey> {
        self.race_credential_write(&removed.user_id, removed.at);
        self.check()?;
        self.inner
            .delete_passkey(id, expected_epoch, keep, removed)
            .await
    }

    async fn insert_challenge(
        &self,
        challenge: &ChallengeRecord,
        session: Option<(&str, u64)>,
    ) -> PortResult<bool> {
        if session.is_some()
            && let Some(user_id) = challenge.user_id.as_deref()
        {
            self.race_credential_write(user_id, challenge.created_at);
            self.race_session_write(user_id);
        }
        self.check()?;
        self.inner.insert_challenge(challenge, session).await
    }

    async fn delete_expired_challenges(&self, now_ms: u64) -> PortResult<()> {
        self.check()?;
        self.inner.delete_expired_challenges(now_ms).await
    }

    async fn take_challenge(
        &self,
        id: &str,
        purpose: ChallengePurpose,
        now_ms: u64,
    ) -> PortResult<Option<ChallengeRecord>> {
        self.check()?;
        self.inner.take_challenge(id, purpose, now_ms).await
    }
}

pub struct TestPorts {
    pub store: SqlTestStore,
    pub mailer: MemoryMailer,
    pub tenancy: StubTenancy,
    pub throttle: SqlThrottle<Rc<SqliteDb>>,
    pub breach: MemoryBreach,
    pub captcha: kofra_account::memory::MemoryCaptcha,
    pub env: TestEnv,
}

impl TestPorts {
    pub fn new(now_ms: u64) -> Self {
        let db = Rc::new(SqliteDb::new());
        Self {
            store: SqlTestStore {
                inner: SqlStore::new(Rc::clone(&db)),
                db: Rc::clone(&db),
                equalised: Cell::new(0),
                expire_link_before_next_write: Cell::new(false),
                bump_epoch_before_passkey_insert: Cell::new(false),
                raise_epoch_before_next_write: Cell::new(false),
                restamp_before_next_session_update: Cell::new(false),
                race_next_sign_up: Cell::new(false),
                race_next_code_use: Cell::new(false),
                fail_next_step_up: Cell::new(false),
                race_next_passkey_use: Cell::new(false),
                race_next_session_delete: Cell::new(false),
                race_next_workspace: Cell::new(false),
                fail: Cell::new(None),
            },
            mailer: MemoryMailer::default(),
            tenancy: StubTenancy::default(),
            throttle: SqlThrottle::new(db, [7; 32]),
            breach: MemoryBreach::default(),
            captcha: kofra_account::memory::MemoryCaptcha::default(),
            env: TestEnv::new(now_ms),
        }
    }

    pub fn reset_throttles(&self) {
        self.store.db.exec("DELETE FROM account_throttle", &[]);
    }
}

const LOG: &str = "INSERT INTO account_security_events ";

/// How the writes start that a request may commit apart from its change. All
/// others belong in one transaction.
const APART: [&str; 12] = [
    LOG,
    // Counts that stay when the request fails.
    "INSERT INTO account_throttle ",
    // A single-use challenge, spent before what it allows, or a step's receipt.
    "DELETE FROM account_challenges ",
    // Notices, which the cron sends again.
    "UPDATE account_notices ",
    "DELETE FROM account_notices ",
    "UPDATE account_event_notices ",
    "DELETE FROM account_event_notices ",
    // The writes that hide whether an address has an account.
    "UPDATE account_equalise ",
    // The steps around the call that creates a tenant, which the cron resumes.
    "INSERT INTO account_provisioning ",
    "UPDATE api_workspaces SET tenant_id ",
    "UPDATE api_workspaces SET state = 'closed' ",
    // When a session was last used.
    "UPDATE account_sessions SET last_seen_at = max(last_seen_at, ?3) WHERE ",
];

/// Drops the request's own session. That is no change when it had expired.
const DROP_SESSION: &str = "DELETE FROM account_sessions WHERE user_id = ?1 AND id = ?2";

/// Checks that one request, which made these `commits`, changed the account in
/// one transaction at most and logged only what was saved. `expired` says whether
/// a session had expired before it.
fn assert_one_change(commits: &[Vec<String>], expired: bool) {
    let is_change = |commit: &&Vec<String>| {
        let apart = |sql: &String| APART.iter().any(|start| sql.starts_with(start));
        !commit.iter().all(apart)
    };
    let mut changes: Vec<_> = commits.iter().filter(is_change).collect();
    if expired && changes.len() > 1 && *changes[0] == [DROP_SESSION] {
        changes.remove(0);
    }
    assert!(
        changes.len() <= 1,
        "one request changed the account in {} transactions, so an outage between them saves \
         half of it: give `Store` one operation that writes them in one batch, as `step_up` \
         does:\n{changes:#?}",
        changes.len()
    );
    let log = commits.iter().position(|c| c[0].starts_with(LOG));
    let change = commits.iter().position(|c| is_change(&c));
    assert!(
        change.is_none() || log.is_none() || log > change,
        "one request logged an event before the change it is about, so an outage between them \
         logs what never happened: call `log_event_best_effort` after the save:\n{commits:#?}"
    );
}

/// Answers `req` and checks how it saved what it changed.
pub async fn handle(acc: &Accounts<TestPorts>, req: &Request) -> Response {
    let db = &acc.ports().store.db;
    let now = acc.ports().env.now.get();
    let ended = db.rows(
        "SELECT id FROM account_sessions WHERE expires_at <= ?1 OR last_seen_at <= ?2",
        &[
            Value::from(now),
            Value::from(now.saturating_sub(SESSION_IDLE_MS)),
        ],
    );
    db.commits.take();
    let response = kofra_account::handler::handle(acc, req).await;
    assert_one_change(&db.commits.take(), !ended.is_empty());
    response
}

impl Ports for TestPorts {
    type Store = SqlTestStore;
    type Mailer = MemoryMailer;
    type Tenancy = StubTenancy;
    type Throttle = SqlThrottle<Rc<SqliteDb>>;
    type Breach = MemoryBreach;
    type Captcha = kofra_account::memory::MemoryCaptcha;
    type Env = TestEnv;

    fn store(&self) -> &Self::Store {
        &self.store
    }

    fn mailer(&self) -> &Self::Mailer {
        &self.mailer
    }

    fn tenancy(&self) -> &Self::Tenancy {
        &self.tenancy
    }

    fn throttle(&self) -> &Self::Throttle {
        &self.throttle
    }

    fn breach(&self) -> &Self::Breach {
        &self.breach
    }
    fn captcha(&self) -> &Self::Captcha {
        &self.captcha
    }

    fn env(&self) -> &Self::Env {
        &self.env
    }
}
