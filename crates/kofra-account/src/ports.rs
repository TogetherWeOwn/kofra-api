//! The traits use `async fn` without a `Send` bound: the Workers runtime runs
//! one request on one thread, and its bindings are not `Send`.

#![allow(async_fn_in_trait)]

use crate::model::{
    ChallengePurpose, ChallengeRecord, EmailToken, EventKind, EventNotice, FactorAdded, FactorCode,
    InviteRecord, MemberRecord, PasskeyRecord, PasskeyUse, Purpose, SecurityEvent, SessionRecord,
    TotpRecord, UserRecord, WorkspaceRecord,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PortError {
    Unavailable { retry_after: u32 },
    Internal,
}

pub type PortResult<T> = Result<T, PortError>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UserSecuritySummary {
    pub totp: bool,
    pub recovery_codes_left: u32,
    pub passkeys: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InsertWorkspace {
    Created,
    LimitReached,
    Stale,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RenamePasskey {
    Renamed,
    NotFound,
    Stale,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeleteSession {
    Deleted,
    NotFound,
    Stale,
}

pub trait Store {
    async fn user(&self, id: &str) -> PortResult<Option<UserRecord>>;
    async fn user_by_email(&self, email_key: &str) -> PortResult<Option<UserRecord>>;
    /// Adds `user`, spends `invite` and saves the confirmation `link` in one
    /// transaction. Any answer but `Created` writes nothing.
    async fn insert_user(
        &self,
        user: &UserRecord,
        invite: Option<&[u8; 32]>,
        link: Option<&EmailToken>,
        now_ms: u64,
        legal_version: Option<&str>,
    ) -> PortResult<InsertUser>;
    async fn set_name(
        &self,
        user_id: &str,
        name: &str,
        expected_epoch: u64,
        keep: &str,
        now_ms: u64,
    ) -> PortResult<bool>;
    /// Sets the password and replaces session `from` with `to`, which is of the
    /// next epoch, in one transaction, which also ends the user's other
    /// sessions and voids their links. `false` writes nothing: `from` ended or
    /// is from an older epoch.
    async fn change_password(
        &self,
        from: &SessionRecord,
        to: &SessionRecord,
        hash: &str,
        changed: &SecurityEvent,
    ) -> PortResult<bool>;
    /// Spends `link` and `code` and sets the password in one transaction, which
    /// also confirms the address, ends the user's sessions and voids their
    /// other links. A code that was spent before still spends the link. `used`
    /// records the use of a recovery code.
    async fn reset_password(
        &self,
        link: &EmailToken,
        code: Option<&FactorCode>,
        used: Option<&SecurityEvent>,
        hash: &str,
        reset: &SecurityEvent,
    ) -> PortResult<ResetPassword>;
    async fn bump_epoch(
        &self,
        user_id: &str,
        expected_epoch: u64,
        keep: Option<&str>,
        now_ms: u64,
    ) -> PortResult<Option<u64>>;
    /// Spends `link` and confirms its user's address in one transaction, which
    /// also ends the user's sessions and voids the other confirmation links.
    /// `false` writes nothing: the link is spent, expired or from an older
    /// epoch, or the address is already confirmed.
    async fn confirm_email(&self, link: &EmailToken, now_ms: u64) -> PortResult<bool>;
    /// Spends `link` and moves its user to the new address in one transaction,
    /// which also voids the user's other links. The notice goes to `old`, the
    /// address until then. `false` writes nothing: the link is spent, expired or
    /// from an older epoch, or the address is taken.
    async fn change_email(
        &self,
        link: &EmailToken,
        old: &str,
        display: &str,
        key: &str,
        changed: &SecurityEvent,
    ) -> PortResult<bool>;

    async fn insert_session(&self, session: &SessionRecord) -> PortResult<bool>;
    async fn session_by_hash(&self, hash: &[u8; 32]) -> PortResult<Option<SessionRecord>>;
    async fn update_session(&self, session: &SessionRecord) -> PortResult<bool>;
    /// Spends `code` and replaces session `from` with `to` at
    /// `receipt.created_at`, in one transaction, which also stores `receipt`
    /// for `take_challenge`. `used` records the use of a recovery code. Any
    /// answer but `Done` writes nothing.
    async fn step_up(
        &self,
        from: &SessionRecord,
        to: &SessionRecord,
        code: &FactorCode,
        used: Option<&SecurityEvent>,
        receipt: &ChallengeRecord,
    ) -> PortResult<StepUp>;
    /// Records the passkey use `used` and saves `to`, in place of session
    /// `from` or as a new one, the way `step_up` does for a code.
    async fn step_up_with_passkey(
        &self,
        from: Option<&SessionRecord>,
        to: &SessionRecord,
        used: &PasskeyUse,
        receipt: &ChallengeRecord,
    ) -> PortResult<StepUp>;
    async fn touch_session(&self, id: &str, epoch: u64, last_seen_at: u64) -> PortResult<bool>;
    async fn check_session(
        &self,
        user_id: &str,
        keep: &str,
        expected_epoch: u64,
    ) -> PortResult<bool>;
    async fn delete_session(
        &self,
        user_id: &str,
        id: &str,
        caller: Option<(&str, u64)>,
    ) -> PortResult<DeleteSession>;
    async fn delete_sessions(
        &self,
        user_id: &str,
        keep: Option<&str>,
        expected_epoch: Option<u64>,
    ) -> PortResult<Option<u32>>;
    async fn sessions(&self, user_id: &str, now_ms: u64) -> PortResult<Vec<SessionRecord>>;

    async fn insert_email_token(
        &self,
        token: &EmailToken,
        session: Option<(&str, u64)>,
    ) -> PortResult<bool>;
    async fn email_token(
        &self,
        hash: &[u8; 32],
        purpose: Purpose,
        now_ms: u64,
    ) -> PortResult<Option<EmailToken>>;
    async fn take_email_token(
        &self,
        hash: &[u8; 32],
        purpose: Purpose,
        now_ms: u64,
    ) -> PortResult<Option<EmailToken>>;

    async fn invite(&self, hash: &[u8; 32]) -> PortResult<Option<InviteRecord>>;

    async fn totp(&self, user_id: &str) -> PortResult<Option<TotpRecord>>;
    async fn begin_totp(
        &self,
        record: &TotpRecord,
        expected_epoch: u64,
        keep: &str,
    ) -> PortResult<bool>;
    /// Turns on the `pending` setup and, when the user has no unused recovery
    /// code, saves `first_codes`, in one transaction. Answers the new epoch and
    /// whether the codes were saved. `None` writes nothing.
    async fn enable_totp(
        &self,
        pending: &TotpRecord,
        step: u64,
        first_codes: &[[u8; 32]],
        expected_epoch: u64,
        keep: &str,
        added: &FactorAdded,
    ) -> PortResult<Option<(u64, bool)>>;
    /// Removes the authenticator app of `removed`'s user and stores `removed`
    /// and its pending notice in one transaction, which also ends the user's
    /// other sessions and voids their links. Answers the new epoch and whether
    /// it was the last second factor. `None` writes nothing.
    async fn disable_totp(
        &self,
        expected_epoch: u64,
        keep: &str,
        removed: &SecurityEvent,
    ) -> PortResult<Option<(u64, bool)>>;

    async fn replace_recovery_codes(
        &self,
        hashes: &[[u8; 32]],
        expected_epoch: u64,
        keep: &str,
        created: &SecurityEvent,
    ) -> PortResult<bool>;
    async fn recovery_codes_left(&self, user_id: &str) -> PortResult<u32>;

    async fn user_security_summary(&self, user_id: &str) -> PortResult<UserSecuritySummary> {
        let totp = self
            .totp(user_id)
            .await?
            .is_some_and(|record| record.enabled);
        let recovery_codes_left = self.recovery_codes_left(user_id).await?;
        let passkeys = u32::try_from(self.passkeys(user_id).await?.len()).unwrap_or(u32::MAX);
        Ok(UserSecuritySummary {
            totp,
            recovery_codes_left,
            passkeys,
        })
    }

    async fn memberships(&self, user_id: &str) -> PortResult<Vec<(WorkspaceRecord, MemberRecord)>>;
    async fn owned_workspaces(&self, user_id: &str) -> PortResult<u32>;
    async fn insert_workspace(
        &self,
        workspace: &WorkspaceRecord,
        owner: &MemberRecord,
        max_owned: u32,
        session: Option<(&str, u64)>,
    ) -> PortResult<InsertWorkspace>;
    async fn claim_provisioning(&self, workspace_id: &str, now_ms: u64) -> PortResult<bool>;
    async fn set_tenant(&self, workspace_id: &str, tenant_id: &str) -> PortResult<()>;
    async fn close_workspace(&self, workspace_id: &str) -> PortResult<()>;
    async fn workspaces_setting_up(
        &self,
        now_ms: u64,
        limit: usize,
    ) -> PortResult<Vec<WorkspaceRecord>>;
    async fn owners(&self, workspace_id: &str) -> PortResult<Vec<String>>;

    async fn equalise(&self) -> PortResult<()>;

    async fn insert_event(&self, event: &SecurityEvent) -> PortResult<()>;
    /// Whether event `id` is stored. A write that takes a `SecurityEvent` stores
    /// it and its pending notice in the transaction of the change, so this tells
    /// whether a write whose answer was lost was saved.
    async fn has_event(&self, id: &str) -> PortResult<bool>;
    async fn events(&self, user_id: &str, limit: usize) -> PortResult<Vec<SecurityEvent>>;
    /// Claims up to `limit` removal notices that are due, or only the one of
    /// event `only`, for one try each: no other caller gets them before
    /// `NOTICE_RETRY_MS`, and later tries come at growing intervals capped at
    /// `NOTICE_MAX_RETRY_MS`. Skips the notices of events older than
    /// `EVENT_RETENTION_MS`.
    async fn claim_notices(
        &self,
        only: Option<&str>,
        now_ms: u64,
        limit: usize,
    ) -> PortResult<Vec<RemovalNotice>>;
    /// Claims the notices of other events as `claim_notices` does.
    async fn claim_event_notices(
        &self,
        only: Option<&str>,
        now_ms: u64,
        limit: usize,
    ) -> PortResult<Vec<EventNotice>>;
    /// Forgets the notice of `event_id`: its mail was accepted.
    async fn finish_notice(&self, event_id: &str) -> PortResult<()>;

    /// Adds `passkey` and, when the user has no unused recovery code, saves
    /// `first_codes`, in one transaction. Any answer but `Created` writes nothing.
    async fn insert_passkey(
        &self,
        passkey: &PasskeyRecord,
        first_codes: &[[u8; 32]],
        expected_epoch: u64,
        keep: &str,
        added: &FactorAdded,
    ) -> PortResult<InsertPasskey>;
    async fn passkey_by_credential(
        &self,
        credential_id: &[u8],
    ) -> PortResult<Option<PasskeyRecord>>;
    async fn passkeys(&self, user_id: &str) -> PortResult<Vec<PasskeyRecord>>;
    async fn rename_passkey(
        &self,
        user_id: &str,
        id: &str,
        name: &str,
        expected_epoch: u64,
        keep: &str,
    ) -> PortResult<RenamePasskey>;
    /// Removes passkey `id` of `removed`'s user as `disable_totp` removes an
    /// authenticator app. Any answer but `Deleted` writes nothing.
    async fn delete_passkey(
        &self,
        id: &str,
        expected_epoch: u64,
        keep: &str,
        removed: &SecurityEvent,
    ) -> PortResult<DeletePasskey>;

    async fn insert_challenge(
        &self,
        challenge: &ChallengeRecord,
        session: Option<(&str, u64)>,
    ) -> PortResult<bool>;
    async fn delete_expired_challenges(&self, now_ms: u64) -> PortResult<()>;
    async fn take_challenge(
        &self,
        id: &str,
        purpose: ChallengePurpose,
        now_ms: u64,
    ) -> PortResult<Option<ChallengeRecord>>;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StepUp {
    Done,
    CodeRefused,
    SessionEnded,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResetPassword {
    Saved,
    CodeRefused,
    LinkUnusable,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InsertPasskey {
    Created { epoch: u64, codes_saved: bool },
    Duplicate,
    Stale,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeletePasskey {
    NotFound,
    Stale,
    Deleted { epoch: u64, last_factor: bool },
}

/// How long a claimed notice waits before its next try. Far longer than a send
/// takes, so two tries never overlap. A mail that was accepted without the
/// notice being finished goes out again: twice is better than never.
pub const NOTICE_RETRY_MS: u64 = 15 * 60_000;

/// Longest wait between tries for a pending security notice, so recovery after
/// a multi-day mail outage stays bounded.
pub const NOTICE_MAX_RETRY_MS: u64 = 6 * 60 * 60_000;

/// How long a security event is kept. An older one is not mailed about any
/// more, even while it still waits for the purge.
pub const EVENT_RETENTION_MS: u64 = 400 * 24 * 60 * 60_000;

/// A removal notice claimed for one try, with the user's current address.
/// `at` and `last_factor` are of the removal: the account may have changed
/// since.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemovalNotice {
    pub event_id: String,
    pub kind: EventKind,
    pub at: u64,
    pub last_factor: bool,
    pub email: String,
    pub name: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InsertUser {
    Created,
    AddressTaken,
    InviteUnusable,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Mail {
    pub to: String,
    pub subject: &'static str,
    pub text: String,
    pub html: String,
}

pub trait Mailer {
    fn send(&self, mail: &Mail);
    /// Sends the mail of a claimed notice, and calls `Store::finish_notice`
    /// for `event_id` only once the mail is accepted.
    fn send_notice(&self, mail: &Mail, event_id: &str);
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TenancyError {
    Retry,
    Gone,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CreateTenant {
    pub external_ref: String,
    pub idempotency_key: String,
    pub smoke_fixture: bool,
    pub plan: String,
    pub jurisdiction: String,
}

pub trait Tenancy {
    async fn create_tenant(&self, req: &CreateTenant) -> Result<String, TenancyError>;
}

pub trait Throttle {
    async fn check(
        &self,
        key: &str,
        limit: u32,
        window_ms: u64,
        now_ms: u64,
    ) -> PortResult<Option<u32>>;

    async fn hit(
        &self,
        key: &str,
        limit: u32,
        window_ms: u64,
        now_ms: u64,
    ) -> PortResult<Option<u32>>;
}

pub trait BreachCheck {
    async fn breached(&self, password: &str) -> PortResult<bool>;
}

pub trait Captcha {
    /// Whether `token`, from the browser's challenge, passes (once) for a
    /// sign-up from `ip`. An error means the check could not run; the
    /// service then refuses the sign-up.
    async fn passed(&self, token: &str, ip: Option<&str>) -> PortResult<bool>;
}

pub struct NoCaptcha;

impl Captcha for NoCaptcha {
    async fn passed(&self, _token: &str, _ip: Option<&str>) -> PortResult<bool> {
        Ok(false)
    }
}

/// The clock and the random source. The random source must be
/// cryptographically secure (`crypto.getRandomValues` in the shell).
pub trait Env {
    fn now_ms(&self) -> u64;
    fn fill(&self, buf: &mut [u8]);
}

pub trait Ports {
    type Store: Store;
    type Mailer: Mailer;
    type Tenancy: Tenancy;
    type Throttle: Throttle;
    type Breach: BreachCheck;
    type Captcha: Captcha;
    type Env: Env;
    fn store(&self) -> &Self::Store;
    fn mailer(&self) -> &Self::Mailer;
    fn tenancy(&self) -> &Self::Tenancy;
    fn throttle(&self) -> &Self::Throttle;
    fn breach(&self) -> &Self::Breach;
    fn captcha(&self) -> &Self::Captcha;
    fn env(&self) -> &Self::Env;
}
