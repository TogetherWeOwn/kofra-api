use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    task::Poll,
};

use sha2::{Digest, Sha256};

use crate::{
    model::{
        ChallengePurpose, ChallengeRecord, EmailToken, EventKind, EventNotice, FactorAdded,
        FactorCode, InviteRecord, MemberRecord, PasskeyRecord, PasskeyUse, Purpose, SecurityEvent,
        SessionRecord, TotpRecord, UserRecord, WorkspaceRecord, WorkspaceState,
    },
    ports::{
        BreachCheck, Captcha, CreateTenant, DeletePasskey, EVENT_RETENTION_MS, Env, InsertPasskey,
        InsertUser, Mail, Mailer, NOTICE_MAX_RETRY_MS, NOTICE_RETRY_MS, PortError, PortResult,
        Ports, RemovalNotice, ResetPassword, StepUp, Store, Tenancy, TenancyError, Throttle,
    },
};

type RecoveryRow = (String, [u8; 32], Option<u64>);

struct NoticeRow<T> {
    event_id: String,
    what: T,
    last_try_at: u64,
}

/// Where the notice of an event goes, if not to the user's address, and its
/// detail.
type Told = (Option<String>, Option<String>);

#[derive(Default)]
pub struct MemoryStore {
    users: RefCell<Vec<UserRecord>>,
    legal_versions: RefCell<HashMap<String, String>>,
    sessions: RefCell<Vec<SessionRecord>>,
    email_tokens: RefCell<Vec<EmailToken>>,
    invites: RefCell<Vec<InviteRecord>>,
    totp: RefCell<HashMap<String, TotpRecord>>,
    recovery: RefCell<Vec<RecoveryRow>>,
    workspaces: RefCell<Vec<WorkspaceRecord>>,
    members: RefCell<Vec<MemberRecord>>,
    events: RefCell<Vec<SecurityEvent>>,
    /// Whether a removed factor was the last one.
    notices: RefCell<Vec<NoticeRow<bool>>>,
    event_notices: RefCell<Vec<NoticeRow<Told>>>,
    passkeys: RefCell<Vec<PasskeyRecord>>,
    challenges: RefCell<Vec<ChallengeRecord>>,
    pub fail: Cell<Option<PortError>>,
    outage_after: Cell<Option<u32>>,
    outage_once: Cell<bool>,
    outage_hit: Cell<bool>,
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
    /// The next workspace is saved by another request just before this one.
    pub race_next_workspace: Cell<bool>,
}

impl MemoryStore {
    pub fn legal_version(&self, user_id: &str) -> Option<String> {
        self.legal_versions.borrow().get(user_id).cloned()
    }

    pub fn set_outage_after(&self, calls: Option<u32>) {
        self.outage_after.set(calls);
        self.outage_once.set(false);
    }

    /// Whether an outage refused a call or lost its answer.
    pub fn outage_hit(&self) -> bool {
        self.outage_hit.get()
    }

    /// Fails one step after `calls` more, then works again.
    pub fn fail_once_after(&self, calls: u32) {
        self.outage_after.set(Some(calls));
        self.outage_once.set(true);
    }

    fn check(&self) -> PortResult<()> {
        if let Some(e) = self.fail.get() {
            return Err(e);
        }
        match self.outage_after.get() {
            Some(0) => {
                self.outage_hit.set(true);
                if self.outage_once.get() {
                    self.outage_after.set(None);
                }
                Err(PortError::Unavailable { retry_after: 1 })
            }
            Some(left) => {
                self.outage_after.set(Some(left - 1));
                Ok(())
            }
            None => Ok(()),
        }
    }

    fn race_credential_write(&self, user_id: &str, now_ms: u64) {
        if self.raise_epoch_before_next_write.replace(false)
            && let Some(user) = self.users.borrow_mut().iter_mut().find(|u| u.id == user_id)
        {
            self.raise_epoch(user, None, None, now_ms);
        }
    }

    fn race_session_write(&self, user_id: &str) {
        if self.race_next_session_delete.replace(false) {
            self.sessions.borrow_mut().retain(|s| s.user_id != user_id);
        }
    }

    fn race_restamp(&self, session: &SessionRecord, now_ms: u64) {
        if self.restamp_before_next_session_update.replace(false)
            && let Some(user) = self
                .users
                .borrow_mut()
                .iter_mut()
                .find(|u| u.id == session.user_id)
        {
            self.raise_epoch(user, Some(&session.id), Some(1), now_ms);
        }
    }

    fn race_code_use(&self, user_id: &str, code: &FactorCode, now_ms: u64) {
        if self.race_next_code_use.replace(false) {
            self.spend_code(user_id, code, now_ms);
        }
    }

    fn race_link_expiry(&self, hash: &[u8; 32], now_ms: u64) {
        if self.expire_link_before_next_write.replace(false)
            && let Some(t) = self
                .email_tokens
                .borrow_mut()
                .iter_mut()
                .find(|t| &t.token_hash == hash)
        {
            t.expires_at = now_ms;
        }
    }

    fn code_is_unspent(&self, user_id: &str, code: &FactorCode) -> bool {
        match code {
            FactorCode::Totp { step } => self
                .totp
                .borrow()
                .get(user_id)
                .is_some_and(|r| r.enabled && r.last_step < *step),
            FactorCode::Recovery { hash } => self
                .recovery
                .borrow()
                .iter()
                .any(|(u, h, used)| u == user_id && h == hash && used.is_none()),
        }
    }

    fn spend_code(&self, user_id: &str, code: &FactorCode, now_ms: u64) {
        match code {
            FactorCode::Totp { step } => {
                if let Some(r) = self.totp.borrow_mut().get_mut(user_id) {
                    r.last_step = *step;
                }
            }
            FactorCode::Recovery { hash } => {
                for (u, h, used) in self.recovery.borrow_mut().iter_mut() {
                    if u == user_id && h == hash {
                        *used = Some(now_ms);
                    }
                }
            }
        }
    }

    fn race_passkey_use(&self, used: &PasskeyUse) {
        if self.race_next_passkey_use.replace(false)
            && let Some(p) = self
                .passkeys
                .borrow_mut()
                .iter_mut()
                .find(|p| p.id == used.id)
        {
            p.sign_count = used.sign_count;
        }
    }

    /// Stores `receipt` and saves `to`, in place of `from` or as a new
    /// session. `false` writes nothing: `from` or its epoch is gone.
    fn save_step(
        &self,
        from: Option<&SessionRecord>,
        to: &SessionRecord,
        receipt: &ChallengeRecord,
    ) -> bool {
        let before = from.unwrap_or(to);
        let is_current = |u: &UserRecord| u.id == before.user_id && u.epoch == before.epoch;
        if !self.users.borrow().iter().any(is_current) {
            return false;
        }
        let mut sessions = self.sessions.borrow_mut();
        if let Some(from) = from {
            let Some(s) = sessions
                .iter_mut()
                .find(|s| s.id == from.id && s.user_id == from.user_id && s.epoch == from.epoch)
            else {
                return false;
            };
            let last_seen_at = s.last_seen_at.max(to.last_seen_at);
            *s = SessionRecord {
                last_seen_at,
                ..to.clone()
            };
        } else {
            sessions.push(to.clone());
        }
        self.challenges.borrow_mut().push(receipt.clone());
        true
    }

    /// Stores `event` and its pending notice.
    fn record(&self, event: &SecurityEvent, to: Option<&str>, detail: Option<&str>) {
        let detail = if event.kind == EventKind::RecoveryCodeUsed {
            Some(self.codes_left(&event.user_id).to_string())
        } else {
            detail.map(str::to_owned)
        };
        self.events.borrow_mut().push(event.clone());
        self.event_notices.borrow_mut().push(NoticeRow {
            event_id: event.id.clone(),
            what: (to.map(str::to_owned), detail),
            last_try_at: 0,
        });
    }

    fn codes_left(&self, user_id: &str) -> usize {
        self.recovery
            .borrow()
            .iter()
            .filter(|(u, _, used)| u == user_id && used.is_none())
            .count()
    }

    /// Claims the due notices of `rows`, with their event and user.
    fn claim<T: Clone>(
        &self,
        rows: &RefCell<Vec<NoticeRow<T>>>,
        only: Option<&str>,
        now_ms: u64,
        limit: usize,
    ) -> PortResult<Vec<(SecurityEvent, UserRecord, T)>> {
        self.check()?;
        let (events, users) = (self.events.borrow(), self.users.borrow());
        let mut notices = rows.borrow_mut();
        notices.sort_by_key(|n| n.last_try_at);
        let mut claimed = Vec::new();
        for n in notices.iter_mut() {
            let Some(event) = events.iter().find(|e| e.id == n.event_id) else {
                continue;
            };
            let wait = NOTICE_RETRY_MS
                .max(n.last_try_at.saturating_sub(event.at))
                .min(NOTICE_MAX_RETRY_MS);
            if claimed.len() == limit
                || only.is_some_and(|id| id != n.event_id)
                || n.last_try_at + wait > now_ms
                || event.at < now_ms.saturating_sub(EVENT_RETENTION_MS)
            {
                continue;
            }
            let Some(user) = users.iter().find(|u| u.id == event.user_id) else {
                continue;
            };
            n.last_try_at = now_ms;
            claimed.push((event.clone(), user.clone(), n.what.clone()));
        }
        // An outage here loses the answer of a claim that was saved.
        self.check()?;
        Ok(claimed)
    }

    fn save_first_codes(&self, hashes: &[[u8; 32]], created: &SecurityEvent) -> bool {
        let user_id = created.user_id.as_str();
        let mut codes = self.recovery.borrow_mut();
        if hashes.is_empty()
            || codes
                .iter()
                .any(|(u, _, used)| u == user_id && used.is_none())
        {
            return false;
        }
        codes.retain(|(u, _, _)| u != user_id);
        codes.extend(hashes.iter().map(|h| (user_id.to_owned(), *h, None)));
        self.events.borrow_mut().push(created.clone());
        true
    }

    fn keep_at_epoch(&self, keep: &str, user_id: &str, expected_epoch: u64) -> bool {
        self.sessions
            .borrow()
            .iter()
            .any(|s| s.id == keep && s.user_id == user_id && s.epoch == expected_epoch)
    }

    fn raise_epoch(
        &self,
        user: &mut UserRecord,
        keep: Option<&str>,
        level: Option<u8>,
        now_ms: u64,
    ) -> u64 {
        user.epoch += 1;
        user.updated_at = now_ms;
        if let Some(id) = keep
            && let Some(s) = self
                .sessions
                .borrow_mut()
                .iter_mut()
                .find(|s| s.id == id && s.user_id == user.id)
        {
            s.epoch = user.epoch;
            if let Some(level) = level {
                s.level = level;
            }
        }
        user.epoch
    }

    fn finish_removal(&self, keep: &str, removed: &SecurityEvent, last_factor: bool) {
        let user_id = removed.user_id.as_str();
        let mut tokens = self.email_tokens.borrow_mut();
        void_links(&mut tokens, user_id, &Purpose::ALL, removed.at);
        self.sessions
            .borrow_mut()
            .retain(|s| s.user_id != user_id || s.id == keep);
        self.events.borrow_mut().push(removed.clone());
        self.notices.borrow_mut().push(NoticeRow {
            event_id: removed.id.clone(),
            what: last_factor,
            last_try_at: 0,
        });
    }

    pub fn add_invite(&self, invite: InviteRecord) {
        self.invites.borrow_mut().push(invite);
    }

    pub fn all_sessions(&self) -> Vec<SessionRecord> {
        self.sessions.borrow().clone()
    }

    pub fn all_workspaces(&self) -> Vec<WorkspaceRecord> {
        self.workspaces.borrow().clone()
    }

    pub fn challenge_count(&self) -> usize {
        self.challenges.borrow().len()
    }

    pub fn set_totp_row(&self, record: TotpRecord) {
        self.totp
            .borrow_mut()
            .insert(record.user_id.clone(), record);
    }

    pub fn totp_row(&self, user_id: &str) -> Option<TotpRecord> {
        self.totp.borrow().get(user_id).cloned()
    }
}

fn link_is_live(tokens: &[EmailToken], link: &EmailToken, purpose: Purpose, now_ms: u64) -> bool {
    tokens.iter().any(|t| {
        t.token_hash == link.token_hash
            && t.user_id == link.user_id
            && t.epoch == link.epoch
            && t.purpose == purpose
            && t.used_at.is_none()
            && t.expires_at > now_ms
    })
}

fn void_links(tokens: &mut [EmailToken], user_id: &str, purposes: &[Purpose], now_ms: u64) {
    for t in tokens {
        if t.user_id == user_id && purposes.contains(&t.purpose) && t.used_at.is_none() {
            t.used_at = Some(now_ms);
        }
    }
}

impl Store for MemoryStore {
    async fn user(&self, id: &str) -> PortResult<Option<UserRecord>> {
        self.check()?;
        Ok(self.users.borrow().iter().find(|u| u.id == id).cloned())
    }

    async fn user_by_email(&self, email_key: &str) -> PortResult<Option<UserRecord>> {
        self.check()?;
        Ok(self
            .users
            .borrow()
            .iter()
            .find(|u| u.email_key == email_key)
            .cloned())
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
        let mut users = self.users.borrow_mut();
        if self.race_next_sign_up.replace(false) {
            users.push(UserRecord {
                id: format!("{}x", user.id),
                ..user.clone()
            });
        }
        if users.iter().any(|u| u.email_key == user.email_key) {
            return Ok(InsertUser::AddressTaken);
        }
        if let Some(hash) = invite {
            let mut invites = self.invites.borrow_mut();
            let Some(i) = invites
                .iter_mut()
                .find(|i| &i.token_hash == hash && i.used_at.is_none() && i.expires_at > now_ms)
            else {
                return Ok(InsertUser::InviteUnusable);
            };
            i.used_at = Some(now_ms);
        }
        for i in self
            .invites
            .borrow_mut()
            .iter_mut()
            .filter(|i| i.email_key == user.email_key && i.used_at.is_none())
        {
            i.used_at = Some(now_ms);
        }
        users.push(user.clone());
        if let Some(version) = legal_version {
            self.legal_versions
                .borrow_mut()
                .insert(user.id.clone(), version.to_owned());
        }
        self.email_tokens.borrow_mut().extend(link.cloned());
        // An outage here loses the answer of a sign-up that was saved.
        self.check()?;
        Ok(InsertUser::Created)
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
        if !self.keep_at_epoch(keep, user_id, expected_epoch) {
            return Ok(false);
        }
        let mut users = self.users.borrow_mut();
        let Some(u) = users
            .iter_mut()
            .find(|u| u.id == user_id && u.epoch == expected_epoch)
        else {
            return Ok(false);
        };
        name.clone_into(&mut u.name);
        u.updated_at = now_ms;
        Ok(true)
    }

    async fn change_password(
        &self,
        from: &SessionRecord,
        to: &SessionRecord,
        hash: &str,
        changed: &SecurityEvent,
    ) -> PortResult<bool> {
        let now_ms = changed.at;
        self.race_credential_write(&from.user_id, now_ms);
        self.race_session_write(&from.user_id);
        self.check()?;
        if !self.keep_at_epoch(&from.id, &from.user_id, from.epoch) {
            return Ok(false);
        }
        let mut users = self.users.borrow_mut();
        let Some(u) = users
            .iter_mut()
            .find(|u| u.id == from.user_id && u.epoch == from.epoch)
        else {
            return Ok(false);
        };
        hash.clone_into(&mut u.password_hash);
        u.epoch += 1;
        u.updated_at = now_ms;
        void_links(
            &mut self.email_tokens.borrow_mut(),
            &from.user_id,
            &Purpose::ALL,
            now_ms,
        );
        let mut sessions = self.sessions.borrow_mut();
        sessions.retain(|s| s.user_id != from.user_id);
        sessions.push(to.clone());
        self.record(changed, None, None);
        // An outage here loses the answer of a change that was saved.
        self.check()?;
        Ok(true)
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
        let mut users = self.users.borrow_mut();
        let mut tokens = self.email_tokens.borrow_mut();
        let Some(u) = users
            .iter_mut()
            .find(|u| u.id == link.user_id && u.epoch == link.epoch)
            .filter(|_| link_is_live(&tokens, link, Purpose::Reset, now_ms))
        else {
            return Ok(ResetPassword::LinkUnusable);
        };
        if code.is_some_and(|c| !self.code_is_unspent(&link.user_id, c)) {
            for t in tokens.iter_mut() {
                if t.token_hash == link.token_hash {
                    t.used_at = Some(now_ms);
                }
            }
            return Ok(ResetPassword::CodeRefused);
        }
        if let Some(code) = code {
            self.spend_code(&link.user_id, code, now_ms);
        }
        hash.clone_into(&mut u.password_hash);
        u.email_verified_at.get_or_insert(now_ms);
        u.epoch += 1;
        u.updated_at = now_ms;
        void_links(&mut tokens, &link.user_id, &Purpose::ALL, now_ms);
        self.sessions
            .borrow_mut()
            .retain(|s| s.user_id != link.user_id);
        for event in used.into_iter().chain([reset]) {
            self.record(event, None, None);
        }
        // An outage here loses the answer of a reset that was saved.
        self.check()?;
        Ok(ResetPassword::Saved)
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
        if keep.is_some_and(|id| !self.keep_at_epoch(id, user_id, expected_epoch)) {
            return Ok(None);
        }
        let mut users = self.users.borrow_mut();
        let Some(u) = users
            .iter_mut()
            .find(|u| u.id == user_id && u.epoch == expected_epoch)
        else {
            return Ok(None);
        };
        Ok(Some(self.raise_epoch(u, keep, None, now_ms)))
    }

    async fn confirm_email(&self, link: &EmailToken, now_ms: u64) -> PortResult<bool> {
        self.race_credential_write(&link.user_id, now_ms);
        self.check()?;
        let mut users = self.users.borrow_mut();
        let mut tokens = self.email_tokens.borrow_mut();
        let Some(u) = users.iter_mut().find(|u| {
            u.id == link.user_id && u.epoch == link.epoch && u.email_verified_at.is_none()
        }) else {
            return Ok(false);
        };
        if !link_is_live(&tokens, link, Purpose::Verify, now_ms) {
            return Ok(false);
        }
        u.email_verified_at = Some(now_ms);
        u.epoch += 1;
        u.updated_at = now_ms;
        void_links(&mut tokens, &link.user_id, &[Purpose::Verify], now_ms);
        self.sessions
            .borrow_mut()
            .retain(|s| s.user_id != link.user_id);
        Ok(true)
    }

    async fn change_email(
        &self,
        link: &EmailToken,
        old: &str,
        display: &str,
        key: &str,
        changed: &SecurityEvent,
    ) -> PortResult<bool> {
        let now_ms = changed.at;
        self.race_credential_write(&link.user_id, now_ms);
        self.check()?;
        let mut users = self.users.borrow_mut();
        let mut tokens = self.email_tokens.borrow_mut();
        if users
            .iter()
            .any(|u| u.id != link.user_id && u.email_key == key)
            || !link_is_live(&tokens, link, Purpose::EmailChange, now_ms)
        {
            return Ok(false);
        }
        let Some(u) = users
            .iter_mut()
            .find(|u| u.id == link.user_id && u.epoch == link.epoch)
        else {
            return Ok(false);
        };
        display.clone_into(&mut u.email);
        key.clone_into(&mut u.email_key);
        u.email_verified_at = Some(now_ms);
        u.updated_at = now_ms;
        void_links(&mut tokens, &link.user_id, &Purpose::ALL, now_ms);
        self.record(changed, Some(old), Some(display));
        // An outage here loses the answer of a change that was saved.
        self.check()?;
        Ok(true)
    }

    async fn insert_session(&self, session: &SessionRecord) -> PortResult<bool> {
        self.race_credential_write(&session.user_id, session.created_at);
        self.check()?;
        if !self
            .users
            .borrow()
            .iter()
            .any(|u| u.id == session.user_id && u.epoch == session.epoch)
        {
            return Ok(false);
        }
        self.sessions.borrow_mut().push(session.clone());
        Ok(true)
    }

    async fn session_by_hash(&self, hash: &[u8; 32]) -> PortResult<Option<SessionRecord>> {
        self.check()?;
        Ok(self
            .sessions
            .borrow()
            .iter()
            .find(|s| &s.token_hash == hash)
            .cloned())
    }

    async fn update_session(&self, session: &SessionRecord) -> PortResult<bool> {
        self.race_credential_write(&session.user_id, session.last_seen_at);
        self.race_restamp(session, session.last_seen_at);
        self.check()?;
        if !self
            .users
            .borrow()
            .iter()
            .any(|u| u.id == session.user_id && u.epoch == session.epoch)
        {
            return Ok(false);
        }
        let mut sessions = self.sessions.borrow_mut();
        let Some(s) = sessions
            .iter_mut()
            .find(|s| s.id == session.id && s.epoch == session.epoch)
        else {
            return Ok(false);
        };
        s.last_seen_at = s.last_seen_at.max(session.last_seen_at);
        s.step_at = session.step_at;
        s.level = session.level;
        Ok(true)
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
        if !self.code_is_unspent(&from.user_id, code) {
            return Ok(StepUp::CodeRefused);
        }
        if !self.save_step(Some(from), to, receipt) {
            return Ok(StepUp::SessionEnded);
        }
        self.spend_code(&from.user_id, code, now_ms);
        if let Some(used) = used {
            self.record(used, None, None);
        }
        // An outage here loses the answer of a step that was saved.
        self.check()?;
        Ok(StepUp::Done)
    }

    async fn step_up_with_passkey(
        &self,
        from: Option<&SessionRecord>,
        to: &SessionRecord,
        used: &PasskeyUse,
        receipt: &ChallengeRecord,
    ) -> PortResult<StepUp> {
        let now_ms = receipt.created_at;
        self.race_session_write(&used.user_id);
        if let Some(from) = from {
            self.race_restamp(from, now_ms);
        }
        self.race_passkey_use(used);
        self.check()?;
        let unused = |p: &PasskeyRecord| {
            p.id == used.id && p.user_id == used.user_id && p.sign_count == used.expected_count
        };
        if !self.passkeys.borrow().iter().any(unused) {
            return Ok(StepUp::CodeRefused);
        }
        if !self.save_step(from, to, receipt) {
            return Ok(StepUp::SessionEnded);
        }
        for p in self.passkeys.borrow_mut().iter_mut().filter(|p| unused(p)) {
            p.sign_count = used.sign_count;
            p.backed_up = used.backed_up;
            p.last_used_at = Some(now_ms);
        }
        // An outage here loses the answer of a step that was saved.
        self.check()?;
        Ok(StepUp::Done)
    }

    async fn touch_session(&self, id: &str, epoch: u64, last_seen_at: u64) -> PortResult<bool> {
        self.check()?;
        let users = self.users.borrow();
        let mut sessions = self.sessions.borrow_mut();
        let Some(s) = sessions.iter_mut().find(|s| {
            s.id == id
                && s.epoch == epoch
                && users.iter().any(|u| u.id == s.user_id && u.epoch == epoch)
        }) else {
            return Ok(false);
        };
        s.last_seen_at = s.last_seen_at.max(last_seen_at);
        Ok(true)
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
        Ok(self.keep_at_epoch(keep, user_id, expected_epoch)
            && self
                .users
                .borrow()
                .iter()
                .any(|u| u.id == user_id && u.epoch == expected_epoch))
    }

    async fn delete_session(
        &self,
        user_id: &str,
        id: &str,
        caller: Option<(&str, u64)>,
    ) -> PortResult<crate::ports::DeleteSession> {
        if let Some((keep, expected_epoch)) = caller {
            self.race_credential_write(user_id, 0);
            self.race_session_write(user_id);
            self.check()?;
            if !self.keep_at_epoch(keep, user_id, expected_epoch)
                || !self
                    .users
                    .borrow()
                    .iter()
                    .any(|u| u.id == user_id && u.epoch == expected_epoch)
            {
                return Ok(crate::ports::DeleteSession::Stale);
            }
        } else {
            self.check()?;
            self.race_session_write(user_id);
        }
        let mut sessions = self.sessions.borrow_mut();
        let before = sessions.len();
        sessions.retain(|s| !(s.user_id == user_id && s.id == id));
        Ok(if sessions.len() != before {
            crate::ports::DeleteSession::Deleted
        } else {
            crate::ports::DeleteSession::NotFound
        })
    }

    async fn delete_sessions(
        &self,
        user_id: &str,
        keep: Option<&str>,
        expected_epoch: Option<u64>,
    ) -> PortResult<Option<u32>> {
        if let (Some(keep_id), Some(epoch)) = (keep, expected_epoch) {
            self.race_credential_write(user_id, 0);
            self.race_session_write(user_id);
            self.check()?;
            if !self.keep_at_epoch(keep_id, user_id, epoch)
                || !self
                    .users
                    .borrow()
                    .iter()
                    .any(|u| u.id == user_id && u.epoch == epoch)
            {
                return Ok(None);
            }
        } else {
            self.check()?;
        }
        let mut sessions = self.sessions.borrow_mut();
        let before = sessions.len();
        sessions.retain(|s| s.user_id != user_id || Some(s.id.as_str()) == keep);
        Ok(Some(
            u32::try_from(before - sessions.len()).unwrap_or(u32::MAX),
        ))
    }

    async fn sessions(&self, user_id: &str, now_ms: u64) -> PortResult<Vec<SessionRecord>> {
        self.check()?;
        let mut v: Vec<SessionRecord> = self
            .sessions
            .borrow()
            .iter()
            .filter(|s| s.user_id == user_id && s.expires_at > now_ms)
            .cloned()
            .collect();
        v.sort_by_key(|s| std::cmp::Reverse(s.created_at));
        Ok(v)
    }

    async fn insert_email_token(
        &self,
        token: &EmailToken,
        session: Option<(&str, u64)>,
    ) -> PortResult<bool> {
        if let Some((keep, expected_epoch)) = session {
            self.race_credential_write(&token.user_id, token.created_at);
            self.race_session_write(&token.user_id);
            self.check()?;
            if !self.keep_at_epoch(keep, &token.user_id, expected_epoch)
                || !self
                    .users
                    .borrow()
                    .iter()
                    .any(|u| u.id == token.user_id && u.epoch == expected_epoch)
            {
                return Ok(false);
            }
        } else {
            self.check()?;
            if !self
                .users
                .borrow()
                .iter()
                .any(|u| u.id == token.user_id && u.epoch == token.epoch)
            {
                return Ok(false);
            }
        }
        self.email_tokens.borrow_mut().push(token.clone());
        Ok(true)
    }

    async fn email_token(
        &self,
        hash: &[u8; 32],
        purpose: Purpose,
        now_ms: u64,
    ) -> PortResult<Option<EmailToken>> {
        self.check()?;
        Ok(self
            .email_tokens
            .borrow()
            .iter()
            .find(|t| {
                &t.token_hash == hash
                    && t.purpose == purpose
                    && t.used_at.is_none()
                    && t.expires_at > now_ms
            })
            .cloned())
    }

    async fn take_email_token(
        &self,
        hash: &[u8; 32],
        purpose: Purpose,
        now_ms: u64,
    ) -> PortResult<Option<EmailToken>> {
        self.check()?;
        self.race_link_expiry(hash, now_ms);
        let users = self.users.borrow();
        let mut tokens = self.email_tokens.borrow_mut();
        let Some(t) = tokens.iter_mut().find(|t| {
            &t.token_hash == hash
                && t.purpose == purpose
                && t.used_at.is_none()
                && t.expires_at > now_ms
                && users
                    .iter()
                    .any(|u| u.id == t.user_id && u.epoch == t.epoch)
        }) else {
            return Ok(None);
        };
        t.used_at = Some(now_ms);
        Ok(Some(t.clone()))
    }

    async fn invite(&self, hash: &[u8; 32]) -> PortResult<Option<InviteRecord>> {
        self.check()?;
        Ok(self
            .invites
            .borrow()
            .iter()
            .find(|i| &i.token_hash == hash)
            .cloned())
    }

    async fn totp(&self, user_id: &str) -> PortResult<Option<TotpRecord>> {
        self.check()?;
        Ok(self.totp.borrow().get(user_id).cloned())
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
        if !self.keep_at_epoch(keep, &record.user_id, expected_epoch)
            || !self
                .users
                .borrow()
                .iter()
                .any(|u| u.id == record.user_id && u.epoch == expected_epoch)
        {
            return Ok(false);
        }
        let mut map = self.totp.borrow_mut();
        if map.get(&record.user_id).is_some_and(|r| r.enabled) {
            return Ok(false);
        }
        map.insert(record.user_id.clone(), record.clone());
        Ok(true)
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
        let (user_id, now_ms) = (pending.user_id.as_str(), added.factor.at);
        self.race_credential_write(user_id, now_ms);
        self.check()?;
        if !self.keep_at_epoch(keep, user_id, expected_epoch) {
            return Ok(None);
        }
        let mut users = self.users.borrow_mut();
        let Some(u) = users
            .iter_mut()
            .find(|u| u.id == user_id && u.epoch == expected_epoch)
        else {
            return Ok(None);
        };
        let mut map = self.totp.borrow_mut();
        let Some(record) = map
            .get_mut(user_id)
            .filter(|r| !r.enabled && r.sealed == pending.sealed)
        else {
            return Ok(None);
        };
        record.enabled = true;
        record.last_step = step;
        let codes_saved = self.save_first_codes(first_codes, &added.codes);
        let epoch = self.raise_epoch(u, Some(keep), Some(2), now_ms);
        self.record(&added.factor, None, None);
        // An outage here loses the answer of a setup that was saved.
        self.check()?;
        Ok(Some((epoch, codes_saved)))
    }

    async fn disable_totp(
        &self,
        expected_epoch: u64,
        keep: &str,
        removed: &SecurityEvent,
    ) -> PortResult<Option<(u64, bool)>> {
        let (user_id, now_ms) = (removed.user_id.as_str(), removed.at);
        self.race_credential_write(user_id, now_ms);
        self.check()?;
        if !self.keep_at_epoch(keep, user_id, expected_epoch) {
            return Ok(None);
        }
        let mut users = self.users.borrow_mut();
        let Some(u) = users
            .iter_mut()
            .find(|u| u.id == user_id && u.epoch == expected_epoch)
        else {
            return Ok(None);
        };
        if !self.totp.borrow().get(user_id).is_some_and(|r| r.enabled) {
            return Ok(None);
        }
        self.totp.borrow_mut().remove(user_id);
        let last_factor = !self.passkeys.borrow().iter().any(|p| p.user_id == user_id);
        if last_factor {
            self.recovery.borrow_mut().retain(|(u, _, _)| u != user_id);
        }
        let epoch = self.raise_epoch(u, Some(keep), last_factor.then_some(1), now_ms);
        self.finish_removal(keep, removed, last_factor);
        // An outage here loses the answer of a removal that was saved.
        self.check()?;
        Ok(Some((epoch, last_factor)))
    }

    async fn replace_recovery_codes(
        &self,
        hashes: &[[u8; 32]],
        expected_epoch: u64,
        keep: &str,
        created: &SecurityEvent,
    ) -> PortResult<bool> {
        let (user_id, now_ms) = (created.user_id.as_str(), created.at);
        self.race_credential_write(user_id, now_ms);
        self.race_session_write(user_id);
        self.check()?;
        if !self.keep_at_epoch(keep, user_id, expected_epoch)
            || !self
                .users
                .borrow()
                .iter()
                .any(|u| u.id == user_id && u.epoch == expected_epoch)
        {
            return Ok(false);
        }
        let mut codes = self.recovery.borrow_mut();
        codes.retain(|(u, _, _)| u != user_id);
        codes.extend(hashes.iter().map(|h| (user_id.to_owned(), *h, None)));
        self.record(created, None, None);
        // An outage here loses the answer of codes that were saved.
        self.check()?;
        Ok(true)
    }

    async fn recovery_codes_left(&self, user_id: &str) -> PortResult<u32> {
        self.check()?;
        Ok(u32::try_from(self.codes_left(user_id)).unwrap_or(u32::MAX))
    }

    async fn memberships(&self, user_id: &str) -> PortResult<Vec<(WorkspaceRecord, MemberRecord)>> {
        self.check()?;
        let ws = self.workspaces.borrow();
        Ok(self
            .members
            .borrow()
            .iter()
            .filter(|m| m.user_id == user_id && m.active)
            .filter_map(|m| {
                ws.iter()
                    .find(|w| w.id == m.workspace_id && w.state != WorkspaceState::Closed)
                    .map(|w| (w.clone(), m.clone()))
            })
            .collect())
    }

    async fn owned_workspaces(&self, user_id: &str) -> PortResult<u32> {
        let n = self
            .memberships(user_id)
            .await?
            .iter()
            .filter(|(_, m)| m.role == crate::model::Role::Owner)
            .count();
        Ok(u32::try_from(n).unwrap_or(u32::MAX))
    }

    async fn insert_workspace(
        &self,
        workspace: &WorkspaceRecord,
        owner: &MemberRecord,
        max_owned: u32,
        session: Option<(&str, u64)>,
    ) -> PortResult<crate::ports::InsertWorkspace> {
        if owner.workspace_id != workspace.id {
            return Err(PortError::Internal);
        }
        if let Some((keep, expected_epoch)) = session {
            self.race_credential_write(&owner.user_id, workspace.created_at);
            self.race_session_write(&owner.user_id);
            self.check()?;
            if !self.keep_at_epoch(keep, &owner.user_id, expected_epoch)
                || !self
                    .users
                    .borrow()
                    .iter()
                    .any(|u| u.id == owner.user_id && u.epoch == expected_epoch)
            {
                return Ok(crate::ports::InsertWorkspace::Stale);
            }
        } else {
            self.check()?;
            if !self.users.borrow().iter().any(|u| u.id == owner.user_id) {
                return Ok(crate::ports::InsertWorkspace::LimitReached);
            }
        }
        if self.race_next_workspace.replace(false) {
            self.workspaces.borrow_mut().push(workspace.clone());
            self.members.borrow_mut().push(owner.clone());
        }
        if self.owned_workspaces(&owner.user_id).await? >= max_owned {
            return Ok(crate::ports::InsertWorkspace::LimitReached);
        }
        if self
            .workspaces
            .borrow()
            .iter()
            .any(|w| w.id == workspace.id)
        {
            return Err(PortError::Internal);
        }
        self.workspaces.borrow_mut().push(workspace.clone());
        self.members.borrow_mut().push(owner.clone());
        // An outage here loses the answer of a workspace that was saved.
        self.check()?;
        Ok(crate::ports::InsertWorkspace::Created)
    }

    async fn claim_provisioning(&self, workspace_id: &str, now_ms: u64) -> PortResult<bool> {
        self.check()?;
        let mut ws = self.workspaces.borrow_mut();
        let Some(w) = ws.iter_mut().find(|w| w.id == workspace_id) else {
            return Ok(false);
        };
        if w.state != WorkspaceState::SettingUp || crate::service::provision_due_at(w) > now_ms {
            return Ok(false);
        }
        w.provision_tried_at = Some(now_ms);
        Ok(true)
    }

    async fn set_tenant(&self, workspace_id: &str, tenant_id: &str) -> PortResult<()> {
        self.check()?;
        if let Some(w) = self
            .workspaces
            .borrow_mut()
            .iter_mut()
            .find(|w| w.id == workspace_id && w.state == WorkspaceState::SettingUp)
        {
            w.tenant_id = Some(tenant_id.to_owned());
            w.state = WorkspaceState::Active;
        }
        Ok(())
    }

    async fn close_workspace(&self, workspace_id: &str) -> PortResult<()> {
        self.check()?;
        if let Some(w) = self
            .workspaces
            .borrow_mut()
            .iter_mut()
            .find(|w| w.id == workspace_id && w.state == WorkspaceState::SettingUp)
        {
            w.state = WorkspaceState::Closed;
        }
        Ok(())
    }

    async fn workspaces_setting_up(
        &self,
        now_ms: u64,
        limit: usize,
    ) -> PortResult<Vec<WorkspaceRecord>> {
        use crate::service::{provision_due_at, retry_batch};
        self.check()?;
        let due: Vec<WorkspaceRecord> = self
            .workspaces
            .borrow()
            .iter()
            .filter(|w| w.state == WorkspaceState::SettingUp && provision_due_at(w) <= now_ms)
            .cloned()
            .collect();
        let mut newest = due.clone();
        newest.sort_by(|a, b| {
            b.created_at
                .cmp(&a.created_at)
                .then_with(|| a.id.cmp(&b.id))
        });
        let mut overdue = due;
        overdue.sort_by(|a, b| {
            provision_due_at(a)
                .cmp(&provision_due_at(b))
                .then_with(|| a.id.cmp(&b.id))
        });
        Ok(retry_batch(newest, overdue, limit))
    }

    async fn owners(&self, workspace_id: &str) -> PortResult<Vec<String>> {
        self.check()?;
        Ok(self
            .members
            .borrow()
            .iter()
            .filter(|m| {
                m.workspace_id == workspace_id && m.active && m.role == crate::model::Role::Owner
            })
            .map(|m| m.user_id.clone())
            .collect())
    }

    async fn equalise(&self) -> PortResult<()> {
        self.check()?;
        self.equalised.set(self.equalised.get() + 1);
        Ok(())
    }

    async fn insert_event(&self, event: &SecurityEvent) -> PortResult<()> {
        self.check()?;
        self.events.borrow_mut().push(event.clone());
        Ok(())
    }

    async fn has_event(&self, id: &str) -> PortResult<bool> {
        self.check()?;
        Ok(self.events.borrow().iter().any(|e| e.id == id))
    }

    async fn events(&self, user_id: &str, limit: usize) -> PortResult<Vec<SecurityEvent>> {
        self.check()?;
        let mut v: Vec<SecurityEvent> = self
            .events
            .borrow()
            .iter()
            .filter(|e| e.user_id == user_id)
            .cloned()
            .collect();
        v.sort_by(|a, b| b.at.cmp(&a.at).then(b.id.cmp(&a.id)));
        v.truncate(limit);
        Ok(v)
    }

    async fn claim_notices(
        &self,
        only: Option<&str>,
        now_ms: u64,
        limit: usize,
    ) -> PortResult<Vec<RemovalNotice>> {
        let claimed = self.claim(&self.notices, only, now_ms, limit)?;
        Ok(claimed
            .into_iter()
            .map(|(event, user, last_factor)| RemovalNotice {
                event_id: event.id,
                kind: event.kind,
                at: event.at,
                last_factor,
                email: user.email,
                name: user.name,
            })
            .collect())
    }

    async fn claim_event_notices(
        &self,
        only: Option<&str>,
        now_ms: u64,
        limit: usize,
    ) -> PortResult<Vec<EventNotice>> {
        let claimed = self.claim(&self.event_notices, only, now_ms, limit)?;
        Ok(claimed
            .into_iter()
            .map(|(event, user, (to, detail))| EventNotice {
                event_id: event.id,
                kind: event.kind,
                at: event.at,
                to: to.unwrap_or(user.email),
                name: user.name,
                detail,
            })
            .collect())
    }

    async fn finish_notice(&self, event_id: &str) -> PortResult<()> {
        self.check()?;
        self.notices.borrow_mut().retain(|n| n.event_id != event_id);
        self.event_notices
            .borrow_mut()
            .retain(|n| n.event_id != event_id);
        Ok(())
    }

    async fn insert_passkey(
        &self,
        passkey: &PasskeyRecord,
        first_codes: &[[u8; 32]],
        expected_epoch: u64,
        keep: &str,
        added: &FactorAdded,
    ) -> PortResult<InsertPasskey> {
        let now_ms = added.factor.at;
        self.check()?;
        if self.bump_epoch_before_passkey_insert.replace(false) {
            for u in self.users.borrow_mut().iter_mut() {
                if u.id == passkey.user_id {
                    u.epoch += 1;
                }
            }
        }
        self.race_credential_write(&passkey.user_id, now_ms);
        if !self.keep_at_epoch(keep, &passkey.user_id, expected_epoch) {
            return Ok(InsertPasskey::Stale);
        }
        let mut users = self.users.borrow_mut();
        let Some(user) = users
            .iter_mut()
            .find(|u| u.id == passkey.user_id && u.epoch == expected_epoch)
        else {
            return Ok(InsertPasskey::Stale);
        };
        let mut all = self.passkeys.borrow_mut();
        if all.iter().any(|p| p.credential_id == passkey.credential_id) {
            return Ok(InsertPasskey::Duplicate);
        }
        all.push(passkey.clone());
        let codes_saved = self.save_first_codes(first_codes, &added.codes);
        let epoch = self.raise_epoch(user, Some(keep), Some(2), now_ms);
        self.record(&added.factor, None, Some(&passkey.name));
        // An outage here loses the answer of a passkey that was saved.
        self.check()?;
        Ok(InsertPasskey::Created { epoch, codes_saved })
    }

    async fn passkey_by_credential(
        &self,
        credential_id: &[u8],
    ) -> PortResult<Option<PasskeyRecord>> {
        self.check()?;
        Ok(self
            .passkeys
            .borrow()
            .iter()
            .find(|p| p.credential_id == credential_id)
            .cloned())
    }

    async fn passkeys(&self, user_id: &str) -> PortResult<Vec<PasskeyRecord>> {
        self.check()?;
        Ok(self
            .passkeys
            .borrow()
            .iter()
            .filter(|p| p.user_id == user_id)
            .cloned()
            .collect())
    }

    async fn rename_passkey(
        &self,
        user_id: &str,
        id: &str,
        name: &str,
        expected_epoch: u64,
        keep: &str,
    ) -> PortResult<crate::ports::RenamePasskey> {
        self.race_credential_write(user_id, 0);
        self.race_session_write(user_id);
        self.check()?;
        if !self.keep_at_epoch(keep, user_id, expected_epoch)
            || !self
                .users
                .borrow()
                .iter()
                .any(|u| u.id == user_id && u.epoch == expected_epoch)
        {
            return Ok(crate::ports::RenamePasskey::Stale);
        }
        let mut all = self.passkeys.borrow_mut();
        let Some(p) = all.iter_mut().find(|p| p.user_id == user_id && p.id == id) else {
            return Ok(crate::ports::RenamePasskey::NotFound);
        };
        name.clone_into(&mut p.name);
        Ok(crate::ports::RenamePasskey::Renamed)
    }

    async fn delete_passkey(
        &self,
        id: &str,
        expected_epoch: u64,
        keep: &str,
        removed: &SecurityEvent,
    ) -> PortResult<DeletePasskey> {
        let (user_id, now_ms) = (removed.user_id.as_str(), removed.at);
        self.race_credential_write(user_id, now_ms);
        self.check()?;
        if !self.keep_at_epoch(keep, user_id, expected_epoch) {
            return Ok(DeletePasskey::Stale);
        }
        let mut users = self.users.borrow_mut();
        let Some(user) = users
            .iter_mut()
            .find(|u| u.id == user_id && u.epoch == expected_epoch)
        else {
            return Ok(DeletePasskey::Stale);
        };
        let mut all = self.passkeys.borrow_mut();
        let Some(index) = all.iter().position(|p| p.user_id == user_id && p.id == id) else {
            return Ok(DeletePasskey::NotFound);
        };
        all.remove(index);
        let last_factor = !all.iter().any(|p| p.user_id == user_id)
            && !self.totp.borrow().get(user_id).is_some_and(|r| r.enabled);
        if last_factor {
            self.recovery.borrow_mut().retain(|(u, _, _)| u != user_id);
        }
        let epoch = self.raise_epoch(user, Some(keep), last_factor.then_some(1), now_ms);
        self.finish_removal(keep, removed, last_factor);
        // An outage here loses the answer of a removal that was saved.
        self.check()?;
        Ok(DeletePasskey::Deleted { epoch, last_factor })
    }

    async fn insert_challenge(
        &self,
        challenge: &ChallengeRecord,
        session: Option<(&str, u64)>,
    ) -> PortResult<bool> {
        if let Some((keep, expected_epoch)) = session {
            let Some(user_id) = challenge.user_id.as_deref() else {
                return Ok(false);
            };
            self.race_credential_write(user_id, challenge.created_at);
            self.race_session_write(user_id);
            self.check()?;
            if !self.keep_at_epoch(keep, user_id, expected_epoch)
                || !self
                    .users
                    .borrow()
                    .iter()
                    .any(|u| u.id == user_id && u.epoch == expected_epoch)
            {
                return Ok(false);
            }
        } else {
            self.check()?;
        }
        self.challenges.borrow_mut().push(challenge.clone());
        Ok(true)
    }

    async fn delete_expired_challenges(&self, now_ms: u64) -> PortResult<()> {
        self.check()?;
        self.challenges
            .borrow_mut()
            .retain(|c| c.expires_at > now_ms);
        Ok(())
    }

    async fn take_challenge(
        &self,
        id: &str,
        purpose: ChallengePurpose,
        now_ms: u64,
    ) -> PortResult<Option<ChallengeRecord>> {
        self.check()?;
        let mut all = self.challenges.borrow_mut();
        let Some(i) = all.iter().position(|c| c.id == id) else {
            return Ok(None);
        };
        let c = all.remove(i);
        Ok((c.purpose == purpose && c.expires_at > now_ms).then_some(c))
    }
}

#[derive(Default)]
pub struct MemoryMailer {
    pub sent: RefCell<Vec<Mail>>,
    /// The notices whose mail was accepted and that are not finished yet.
    pub accepted: RefCell<Vec<String>>,
    pub fail: Cell<bool>,
}

impl MemoryMailer {
    pub fn last_to(&self, to: &str) -> Option<Mail> {
        self.sent
            .borrow()
            .iter()
            .rev()
            .find(|m| m.to == to)
            .cloned()
    }
}

impl Mailer for MemoryMailer {
    fn send(&self, mail: &Mail) {
        if !self.fail.get() {
            self.sent.borrow_mut().push(mail.clone());
        }
    }

    fn send_notice(&self, mail: &Mail, event_id: &str) {
        self.send(mail);
        if !self.fail.get() {
            self.accepted.borrow_mut().push(event_id.to_owned());
        }
    }
}

#[derive(Default)]
pub struct StubTenancy {
    pub tenants: RefCell<HashMap<String, String>>,
    pub fail_next: Cell<u32>,
    pub gone: Cell<bool>,
    pub rejected: Cell<u32>,
}

impl StubTenancy {
    pub fn tenant_id_for(external_ref: &str) -> String {
        let h = Sha256::digest(external_ref.as_bytes());
        format!("t_{}", crate::codec::hex(&h[..8]))
    }
}

impl Tenancy for StubTenancy {
    async fn create_tenant(&self, req: &CreateTenant) -> Result<String, TenancyError> {
        if self.gone.get() {
            self.rejected.set(self.rejected.get() + 1);
            return Err(TenancyError::Gone);
        }
        if self.fail_next.get() > 0 {
            self.fail_next.set(self.fail_next.get() - 1);
            return Err(TenancyError::Retry);
        }
        let id = Self::tenant_id_for(&req.external_ref);
        self.tenants
            .borrow_mut()
            .entry(req.external_ref.clone())
            .or_insert_with(|| id.clone());
        Ok(id)
    }
}

#[derive(Default)]
pub struct MemoryThrottle {
    windows: RefCell<HashMap<String, (u64, u32)>>,
}

impl Throttle for MemoryThrottle {
    async fn check(
        &self,
        key: &str,
        limit: u32,
        window_ms: u64,
        now_ms: u64,
    ) -> PortResult<Option<u32>> {
        let window = window_ms.max(1);
        let start = now_ms - now_ms % window;
        let full_since = self
            .windows
            .borrow()
            .get(key)
            .filter(|(stored_start, hits)| *stored_start >= start && *hits >= limit)
            .map(|(stored_start, _)| *stored_start)
            .or((limit == 0).then_some(start));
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
        let mut w = self.windows.borrow_mut();
        let window_ms = window_ms.max(1);
        let start = now_ms - now_ms % window_ms;
        let e = w.entry(key.to_owned()).or_insert((start, 0));
        if start > e.0 {
            *e = (start, 0);
        }
        e.1 += 1;
        if e.1 > limit {
            let left_ms = (e.0 + window_ms).saturating_sub(now_ms).max(1);
            return Ok(Some(
                u32::try_from(left_ms.div_ceil(1000)).unwrap_or(u32::MAX),
            ));
        }
        Ok(None)
    }
}

#[derive(Default)]
pub struct MemoryBreach {
    pub list: RefCell<Vec<String>>,
    pub fail: Cell<bool>,
}

impl BreachCheck for MemoryBreach {
    async fn breached(&self, password: &str) -> PortResult<bool> {
        if self.fail.get() {
            return Err(PortError::Unavailable { retry_after: 1 });
        }
        Ok(self.list.borrow().iter().any(|p| p == password))
    }
}

#[derive(Default)]
pub struct MemoryCaptcha {
    pub seen: RefCell<Vec<(String, Option<String>)>>,
    pub fail: Cell<bool>,
    /// When set, a used token passes again, as Turnstile's eventually
    /// consistent replay check can let it.
    pub replay: Cell<bool>,
    /// While set, checks wait for an answer, so that requests can overlap.
    pub hold: Cell<bool>,
}

impl Captcha for MemoryCaptcha {
    async fn passed(&self, token: &str, ip: Option<&str>) -> PortResult<bool> {
        std::future::poll_fn(|_| {
            if self.hold.get() {
                Poll::Pending
            } else {
                Poll::Ready(())
            }
        })
        .await;
        if self.fail.get() {
            return Err(PortError::Unavailable { retry_after: 1 });
        }
        let mut seen = self.seen.borrow_mut();
        let fresh = self.replay.get() || !seen.iter().any(|(t, _)| t == token);
        seen.push((token.to_owned(), ip.map(str::to_owned)));
        Ok(fresh && token.starts_with("pass-"))
    }
}

pub struct TestEnv {
    pub now: Cell<u64>,
    counter: Cell<u64>,
}

impl TestEnv {
    pub fn new(now_ms: u64) -> Self {
        Self {
            now: Cell::new(now_ms),
            counter: Cell::new(0),
        }
    }

    pub fn advance(&self, ms: u64) {
        self.now.set(self.now.get() + ms);
    }
}

impl Env for TestEnv {
    fn now_ms(&self) -> u64 {
        self.now.get()
    }

    fn fill(&self, buf: &mut [u8]) {
        for chunk in buf.chunks_mut(32) {
            let n = self.counter.get();
            self.counter.set(n + 1);
            let block = Sha256::digest(n.to_be_bytes());
            chunk.copy_from_slice(&block[..chunk.len()]);
        }
    }
}

pub struct MemoryPorts {
    pub store: MemoryStore,
    pub mailer: MemoryMailer,
    pub tenancy: StubTenancy,
    pub throttle: MemoryThrottle,
    pub breach: MemoryBreach,
    pub captcha: MemoryCaptcha,
    pub env: TestEnv,
}

impl MemoryPorts {
    pub fn new(now_ms: u64) -> Self {
        Self {
            store: MemoryStore::default(),
            mailer: MemoryMailer::default(),
            tenancy: StubTenancy::default(),
            throttle: MemoryThrottle::default(),
            breach: MemoryBreach::default(),
            captcha: MemoryCaptcha::default(),
            env: TestEnv::new(now_ms),
        }
    }

    pub fn reset_throttles(&self) {
        self.throttle.windows.borrow_mut().clear();
    }
}

impl Ports for MemoryPorts {
    type Store = MemoryStore;
    type Mailer = MemoryMailer;
    type Tenancy = StubTenancy;
    type Throttle = MemoryThrottle;
    type Breach = MemoryBreach;
    type Captcha = MemoryCaptcha;
    type Env = TestEnv;

    fn store(&self) -> &MemoryStore {
        &self.store
    }
    fn mailer(&self) -> &MemoryMailer {
        &self.mailer
    }
    fn tenancy(&self) -> &StubTenancy {
        &self.tenancy
    }
    fn throttle(&self) -> &MemoryThrottle {
        &self.throttle
    }
    fn breach(&self) -> &MemoryBreach {
        &self.breach
    }
    fn captcha(&self) -> &MemoryCaptcha {
        &self.captcha
    }
    fn env(&self) -> &TestEnv {
        &self.env
    }
}
