#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UserRecord {
    pub id: String,
    pub email: String,
    pub email_key: String,
    pub name: String,
    pub password_hash: String,
    pub email_verified_at: Option<u64>,
    pub epoch: u64,
    pub created_at: u64,
    pub updated_at: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stage {
    Full,
    SecondStep,
}

impl Stage {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Full => "full",
            Self::SecondStep => "second_step",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionRecord {
    pub id: String,
    pub user_id: String,
    pub epoch: u64,
    pub token_hash: [u8; 32],
    pub stage: Stage,
    pub level: u8,
    pub step_at: u64,
    pub created_at: u64,
    pub last_seen_at: u64,
    pub expires_at: u64,
    pub ip: Option<String>,
    pub country: Option<String>,
    pub user_agent: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Purpose {
    Verify,
    Reset,
    EmailChange,
}

impl Purpose {
    pub const ALL: [Self; 3] = [Self::Verify, Self::Reset, Self::EmailChange];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Verify => "verify",
            Self::Reset => "reset",
            Self::EmailChange => "email_change",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EmailToken {
    pub token_hash: [u8; 32],
    pub purpose: Purpose,
    pub user_id: String,
    pub email: String,
    pub epoch: u64,
    pub created_at: u64,
    pub expires_at: u64,
    pub used_at: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InviteRecord {
    pub id: String,
    pub token_hash: [u8; 32],
    pub email_key: String,
    pub created_at: u64,
    pub expires_at: u64,
    pub used_at: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TotpRecord {
    pub user_id: String,
    pub sealed: Vec<u8>,
    pub enabled: bool,
    pub last_step: u64,
    pub created_at: u64,
}

/// A second-factor code that was read but not spent. The store spends it in
/// the transaction that saves what the code allows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FactorCode {
    Totp { step: u64 },
    Recovery { hash: [u8; 32] },
}

/// A passkey assertion that was verified but not recorded. The store records
/// it in the transaction that saves what the assertion allows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PasskeyUse {
    pub id: String,
    pub user_id: String,
    /// The passkey's count when the assertion was verified: another use in
    /// between moves it, and this one is then refused.
    pub expected_count: u32,
    pub sign_count: u32,
    pub backed_up: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorkspaceState {
    SettingUp,
    Active,
    Closed,
}

impl WorkspaceState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::SettingUp => "setting_up",
            Self::Active => "active",
            Self::Closed => "closed",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspaceRecord {
    pub id: String,
    pub name: String,
    pub tenant_id: Option<String>,
    pub state: WorkspaceState,
    pub provision_tried_at: Option<u64>,
    pub created_at: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    Owner,
    Admin,
    Billing,
    Member,
    Viewer,
}

impl Role {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Owner => "owner",
            Self::Admin => "admin",
            Self::Billing => "billing",
            Self::Member => "member",
            Self::Viewer => "viewer",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemberRecord {
    pub workspace_id: String,
    pub user_id: String,
    pub role: Role,
    pub active: bool,
    pub created_at: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EventKind {
    SignIn,
    SignInFailed,
    SecondStepFailed,
    Throttled,
    PasswordChanged,
    PasswordReset,
    EmailChangeRequested,
    EmailChanged,
    EmailVerified,
    TotpEnabled,
    TotpDisabled,
    RecoveryCodesCreated,
    RecoveryCodeUsed,
    SessionsRevoked,
    SignedOut,
    PasskeyAdded,
    PasskeyRemoved,
    PasskeyCounterRefused,
}

impl EventKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::SignIn => "sign_in",
            Self::SignInFailed => "sign_in_failed",
            Self::SecondStepFailed => "second_step_failed",
            Self::Throttled => "throttled",
            Self::PasswordChanged => "password_changed",
            Self::PasswordReset => "password_reset",
            Self::EmailChangeRequested => "email_change_requested",
            Self::EmailChanged => "email_changed",
            Self::EmailVerified => "email_verified",
            Self::TotpEnabled => "totp_enabled",
            Self::TotpDisabled => "totp_disabled",
            Self::RecoveryCodesCreated => "recovery_codes_created",
            Self::RecoveryCodeUsed => "recovery_code_used",
            Self::SessionsRevoked => "sessions_revoked",
            Self::SignedOut => "signed_out",
            Self::PasskeyAdded => "passkey_added",
            Self::PasskeyRemoved => "passkey_removed",
            Self::PasskeyCounterRefused => "passkey_counter_refused",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SecurityEvent {
    pub id: String,
    pub user_id: String,
    pub kind: EventKind,
    pub at: u64,
    pub ip: Option<String>,
    pub country: Option<String>,
    pub user_agent: String,
}

/// The notice of an event other than a removal, claimed for one try. `to` is the
/// user's current address, except after a change of address. `detail` is what the
/// change was about: the new address, the passkey's name or the recovery codes
/// left.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EventNotice {
    pub event_id: String,
    pub kind: EventKind,
    pub at: u64,
    pub to: String,
    pub name: String,
    pub detail: Option<String>,
}

/// What the security log gets when a second factor is added: `factor`, and
/// `codes` when first recovery codes are saved with it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FactorAdded {
    pub factor: SecurityEvent,
    pub codes: SecurityEvent,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PasskeyRecord {
    pub id: String,
    pub user_id: String,
    pub credential_id: Vec<u8>,
    pub public_key: Vec<u8>,
    pub alg: i64,
    pub sign_count: u32,
    pub backup_eligible: bool,
    pub backed_up: bool,
    pub name: String,
    pub created_at: u64,
    pub last_used_at: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChallengePurpose {
    Register,
    Login,
    Reauth,
}

impl ChallengePurpose {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Register => "register",
            Self::Login => "login",
            Self::Reauth => "reauth",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChallengeRecord {
    pub id: String,
    pub purpose: ChallengePurpose,
    pub user_id: Option<String>,
    pub challenge: [u8; 32],
    pub created_at: u64,
    pub expires_at: u64,
}
