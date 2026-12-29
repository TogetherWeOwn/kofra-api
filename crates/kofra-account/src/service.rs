use crate::{
    codec,
    crypto::{self, Keys},
    email,
    error::{AccountError, Code, Result},
    mail,
    model::{
        ChallengePurpose, ChallengeRecord, EmailToken, EventKind, EventNotice, FactorAdded,
        FactorCode, MemberRecord, Purpose, Role, SecurityEvent, SessionRecord, Stage, TotpRecord,
        UserRecord, WorkspaceRecord, WorkspaceState,
    },
    password,
    ports::{
        BreachCheck, Captcha, CreateTenant, Env, InsertUser, InsertWorkspace, Mail, Mailer,
        PortResult, Ports, ResetPassword, StepUp, Store, Tenancy, TenancyError, Throttle,
    },
    recovery, totp,
};

const SECOND: u64 = 1_000;
const MINUTE: u64 = 60 * SECOND;
const HOUR: u64 = 60 * MINUTE;
const DAY: u64 = 24 * HOUR;
/// The longest sign-up challenge token passed on (Turnstile's are shorter).
const MAX_CAPTCHA_TOKEN: usize = 2048;

pub const SESSION_ABSOLUTE_MS: u64 = 30 * DAY;
pub const SESSION_IDLE_MS: u64 = 7 * DAY;
pub const SECOND_STEP_MS: u64 = 10 * MINUTE;
pub const FRESH_STEP_MS: u64 = 10 * MINUTE;
pub const TOUCH_MS: u64 = HOUR;
pub const VERIFY_TTL_MS: u64 = DAY;
pub const RESET_TTL_MS: u64 = 30 * MINUTE;
pub const EMAIL_CHANGE_TTL_MS: u64 = DAY;
const NOTICE_BATCH: usize = 10;

pub const PROVISION_RETRY_MS: u64 = 10 * SECOND;
pub const PROVISION_RETRY_MAX_MS: u64 = HOUR;

pub fn provision_backoff_ms(age_ms: u64) -> u64 {
    (age_ms / 2).clamp(PROVISION_RETRY_MS, PROVISION_RETRY_MAX_MS)
}

pub fn provision_due_at(w: &WorkspaceRecord) -> u64 {
    w.provision_tried_at.map_or(w.created_at, |t| {
        t.saturating_add(provision_backoff_ms(t.saturating_sub(w.created_at)))
    })
}

pub fn retry_batch(
    newest: Vec<WorkspaceRecord>,
    overdue: Vec<WorkspaceRecord>,
    limit: usize,
) -> Vec<WorkspaceRecord> {
    let mut out: Vec<WorkspaceRecord> = Vec::with_capacity(limit);
    let mut newest = newest.into_iter();
    out.extend(newest.by_ref().take(limit.div_ceil(2)));
    for w in overdue.into_iter().chain(newest) {
        if out.len() >= limit {
            break;
        }
        if !out.iter().any(|o| o.id == w.id) {
            out.push(w);
        }
    }
    out
}
pub const MAX_NAME_CHARS: usize = 100;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SignupMode {
    Closed,
    Invite,
    Open,
}

#[derive(Debug, Clone)]
pub struct Config {
    pub signup: SignupMode,
    pub console_origin: String,
    pub issuer: String,
    pub rp_id: String,
    pub max_owned_workspaces: u32,
    pub signup_plan: String,
    pub jurisdiction: String,
    pub open_signup_daily_cap: u32,
}

impl Config {
    pub fn new(console_origin: &str) -> Self {
        let origin = console_origin.trim_end_matches('/');
        let host = origin.split_once("://").map_or(origin, |(_, h)| h);
        let rp_id = host.split(':').next().unwrap_or(host).to_owned();
        Self {
            signup: SignupMode::Invite,
            console_origin: origin.to_owned(),
            issuer: "Kofra".to_owned(),
            rp_id,
            max_owned_workspaces: 2,
            signup_plan: "free".to_owned(),
            jurisdiction: "us".to_owned(),
            open_signup_daily_cap: 0,
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct Signup<'a> {
    pub invite: Option<&'a str>,
    pub email: &'a str,
    pub name: &'a str,
    pub password: &'a str,
    pub legal_version: Option<&'a str>,
    pub captcha: Option<&'a str>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Client {
    pub ip: Option<String>,
    pub country: Option<String>,
    pub user_agent: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Issued {
    pub token: String,
    pub stage: Stage,
    pub expires_at: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Needs {
    SecondStep,
    VerifyEmail,
    Workspace,
}

impl Needs {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::SecondStep => "second_step",
            Self::VerifyEmail => "verify_email",
            Self::Workspace => "workspace",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UserView {
    pub user: UserRecord,
    pub totp: bool,
    pub recovery_codes_left: u32,
    pub passkeys: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Resolved {
    pub user: UserView,
    pub session: SessionRecord,
    pub workspaces: Vec<(WorkspaceRecord, MemberRecord)>,
    pub csrf: String,
    pub needs: Option<Needs>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verified {
    Address,
    EmailChanged,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Provisioned {
    Active,
    Pending,
    Closed,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct ProvisioningRetries {
    pub active: usize,
    pub pending: usize,
    pub closed: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TotpSetup {
    pub secret: String,
    pub uri: String,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Want {
    Any,
    SecondStep,
    Full,
}

pub struct Accounts<P: Ports> {
    pub(crate) ports: P,
    pub(crate) keys: Keys,
    pub(crate) config: Config,
}

pub(crate) fn clean_name(name: &str) -> Result<String> {
    let n = name.trim();
    let count = n.chars().count();
    if count == 0 || count > MAX_NAME_CHARS || n.chars().any(char::is_control) {
        return Err(
            AccountError::new(Code::InvalidRequest).detail("Use a name of 1 to 100 characters.")
        );
    }
    Ok(n.to_owned())
}

fn notice_time(at: u64) -> String {
    codec::rfc3339(at).replace('T', " at ").replace('Z', " UTC")
}

/// The mail may arrive late, so it only tells what happened and when. `None` is
/// an event this version has no text for: its notice waits for one that does.
fn event_text(n: &EventNotice) -> Option<String> {
    let at = notice_time(n.at);
    Some(match (n.kind, n.detail.as_deref()) {
        (EventKind::EmailChanged, Some(new)) => {
            format!("The sign-in address of your Kofra account was changed to {new} on {at}.")
        }
        (EventKind::PasswordChanged, _) => {
            format!("Your password was changed on {at}, and your other devices were signed out.")
        }
        (EventKind::PasswordReset, _) => {
            format!("Your password was reset on {at}, and every device was signed out.")
        }
        (EventKind::TotpEnabled, _) => format!(
            "Two-step verification with an authenticator app was turned on for your account on {at}."
        ),
        (EventKind::PasskeyAdded, Some(name)) => {
            format!("A passkey named \"{name}\" was added to your account on {at}.")
        }
        (EventKind::RecoveryCodesCreated, _) => format!(
            "New recovery codes were created for your account on {at}, and the old ones stopped \
             working."
        ),
        (EventKind::RecoveryCodeUsed, Some(left)) => format!(
            "A recovery code was used to sign in to your account on {at}. You had {left} left."
        ),
        _ => return None,
    })
}

fn invalid_credentials() -> AccountError {
    AccountError::new(Code::InvalidCredentials)
}

impl<P: Ports> Accounts<P> {
    pub fn new(ports: P, root_secret: &[u8; 32], config: Config) -> Self {
        Self {
            ports,
            keys: Keys::derive(root_secret),
            config,
        }
    }

    pub fn ports(&self) -> &P {
        &self.ports
    }

    pub fn config(&self) -> &Config {
        &self.config
    }

    pub(crate) fn now(&self) -> u64 {
        self.ports.env().now_ms()
    }

    pub(crate) fn random<const N: usize>(&self) -> [u8; N] {
        let mut b = [0u8; N];
        self.ports.env().fill(&mut b);
        b
    }

    pub(crate) fn id(&self, prefix: &str) -> String {
        codec::time_id(prefix, self.now(), self.random())
    }

    pub(crate) async fn limit(&self, key: &str, limit: u32, window_ms: u64) -> Result<()> {
        match self
            .ports
            .throttle()
            .hit(key, limit, window_ms, self.now())
            .await?
        {
            None => Ok(()),
            Some(wait) => Err(AccountError::rate_limited(wait)),
        }
    }

    pub(crate) async fn within(&self, key: &str, limit: u32, window_ms: u64) -> Result<bool> {
        Ok(self
            .ports
            .throttle()
            .hit(key, limit, window_ms, self.now())
            .await?
            .is_none())
    }

    pub(crate) async fn send(&self, m: Mail) {
        if email::is_fixture(&m.to) {
            return;
        }
        self.ports.mailer().send(&m);
    }

    pub(crate) fn event(&self, user_id: &str, kind: EventKind, client: &Client) -> SecurityEvent {
        SecurityEvent {
            id: self.id("sev"),
            user_id: user_id.to_owned(),
            kind,
            at: self.now(),
            ip: client.ip.clone(),
            country: client.country.clone(),
            user_agent: client.user_agent.clone(),
        }
    }

    pub(crate) async fn log_event_best_effort(
        &self,
        user_id: &str,
        kind: EventKind,
        client: &Client,
    ) {
        let e = self.event(user_id, kind, client);
        let _ = self.ports.store().insert_event(&e).await;
    }

    /// Mails the notice of a factor removal that the store `answered`. One that
    /// failed counts as done if its notice is there, because only the answer was
    /// lost then. A notice that cannot be claimed here is left to the cron.
    pub(crate) async fn finish_removal(
        &self,
        removed: &SecurityEvent,
        answered: PortResult<()>,
    ) -> Result<()> {
        let claimed = self.send_removal_notices(Some(&removed.id)).await;
        match answered {
            Err(e) if !matches!(claimed, Ok(1..)) => Err(e.into()),
            _ => Ok(()),
        }
    }

    /// Mails the removal notices that are due, or only the one of event `only`,
    /// and answers how many it claimed.
    pub async fn send_removal_notices(&self, only: Option<&str>) -> Result<usize> {
        let store = self.ports.store();
        let due = store.claim_notices(only, self.now(), NOTICE_BATCH).await?;
        for n in &due {
            if email::is_fixture(&n.email) {
                let _ = store.finish_notice(&n.event_id).await;
                continue;
            }
            let at = notice_time(n.at);
            let what = if n.kind == EventKind::PasskeyRemoved {
                format!("A passkey was removed from your account on {at}.")
            } else if n.last_factor {
                format!(
                    "Two-step verification was turned off for your account on {at}, and your other devices were signed out."
                )
            } else {
                format!(
                    "The authenticator app was removed from your account on {at}, and your other devices were signed out."
                )
            };
            let mail = mail::notice(&n.email, &n.name, &what);
            self.ports.mailer().send_notice(&mail, &n.event_id);
        }
        Ok(due.len())
    }

    /// Mails the notices of other security events that are due, or only the one
    /// of event `only`, and answers how many it claimed.
    pub async fn send_event_notices(&self, only: Option<&str>) -> Result<usize> {
        let store = self.ports.store();
        let due = store
            .claim_event_notices(only, self.now(), NOTICE_BATCH)
            .await?;
        for n in &due {
            if email::is_fixture(&n.to) {
                let _ = store.finish_notice(&n.event_id).await;
            } else if let Some(what) = event_text(n) {
                let mail = mail::notice(&n.to, &n.name, &what);
                self.ports.mailer().send_notice(&mail, &n.event_id);
            }
        }
        Ok(due.len())
    }

    /// Mails the notice of `event`, which is saved. One that cannot be claimed
    /// here is left to the cron.
    pub(crate) async fn mail_notice(&self, event: &SecurityEvent) {
        let _ = self.send_event_notices(Some(&event.id)).await;
    }

    /// Whether the change that records `event` was saved although the store
    /// failed to answer.
    async fn was_saved(&self, event: &SecurityEvent) -> bool {
        matches!(self.ports.store().has_event(&event.id).await, Ok(true))
    }

    pub(crate) fn factor_added(
        &self,
        user_id: &str,
        kind: EventKind,
        client: &Client,
    ) -> FactorAdded {
        FactorAdded {
            factor: self.event(user_id, kind, client),
            codes: self.event(user_id, EventKind::RecoveryCodesCreated, client),
        }
    }

    /// Whether first codes were saved with a second factor, when only the
    /// store's answer was lost. `None`: the factor is not known to be saved.
    pub(crate) async fn factor_was_saved(&self, added: &FactorAdded) -> Option<bool> {
        match self.ports.store().has_event(&added.codes.id).await {
            Ok(false) => self.was_saved(&added.factor).await.then_some(false),
            Ok(true) => Some(true),
            Err(_) => None,
        }
    }

    pub(crate) fn link(&self, path: &str, token: &str) -> String {
        format!("{}{path}?token={token}", self.config.console_origin)
    }

    async fn check_new_password(&self, pw: &str, email_key: &str, name: &str) -> Result<()> {
        password::check(pw, email_key, name)
            .map_err(|w| AccountError::new(Code::WeakPassword).detail(w.sentence()))?;
        if self
            .ports
            .breach()
            .breached(&password::normal(pw))
            .await
            .unwrap_or(false)
        {
            return Err(AccountError::new(Code::BreachedPassword)
                .detail("This password appears in a known data breach. Choose another one."));
        }
        Ok(())
    }

    pub(crate) fn hash_password(&self, pw: &str) -> Result<String> {
        password::hash(pw, self.random()).ok_or_else(|| AccountError::new(Code::Internal))
    }

    async fn same_work_as_a_failed_sign_in(&self, pw: &str) -> Result<()> {
        let _ = password::verify(pw, password::DUMMY_HASH);
        Ok(self.ports.store().equalise().await?)
    }

    pub(crate) fn new_session(
        &self,
        user: &UserRecord,
        stage: Stage,
        level: u8,
        step_at: Option<u64>,
        client: &Client,
    ) -> (Issued, SessionRecord) {
        let now = self.now();
        let (token, hash) = crypto::new_token(self.random());
        let expires_at = match stage {
            Stage::Full => now + SESSION_ABSOLUTE_MS,
            Stage::SecondStep => now + SECOND_STEP_MS,
        };
        let s = SessionRecord {
            id: self.id("ses"),
            user_id: user.id.clone(),
            epoch: user.epoch,
            token_hash: hash,
            stage,
            level,
            step_at: step_at.unwrap_or(now),
            created_at: now,
            last_seen_at: now,
            expires_at,
            ip: client.ip.clone(),
            country: client.country.clone(),
            user_agent: client.user_agent.clone(),
        };
        let issued = Issued {
            token,
            stage,
            expires_at,
        };
        (issued, s)
    }

    pub(crate) async fn issue(
        &self,
        user: &UserRecord,
        stage: Stage,
        level: u8,
        step_at: Option<u64>,
        client: &Client,
    ) -> Result<Issued> {
        let (issued, s) = self.new_session(user, stage, level, step_at, client);
        if !self.ports.store().insert_session(&s).await? {
            return Err(invalid_credentials());
        }
        Ok(issued)
    }

    pub(crate) async fn session(
        &self,
        token: Option<&str>,
        want: Want,
    ) -> Result<(SessionRecord, UserRecord)> {
        let invalid = || AccountError::new(Code::SessionInvalid);
        let token = token
            .filter(|t| crypto::token_shape_ok(t))
            .ok_or_else(invalid)?;
        let store = self.ports.store();
        let mut s = store
            .session_by_hash(&crypto::token_hash(token))
            .await?
            .ok_or_else(invalid)?;
        let now = self.now();
        let idle = s.stage == Stage::Full && now.saturating_sub(s.last_seen_at) >= SESSION_IDLE_MS;
        if now >= s.expires_at || idle {
            store.delete_session(&s.user_id, &s.id, None).await?;
            return Err(invalid());
        }
        let ok = match want {
            Want::Any => true,
            Want::SecondStep => s.stage == Stage::SecondStep,
            Want::Full => s.stage == Stage::Full,
        };
        if !ok {
            return Err(invalid());
        }
        let user = store.user(&s.user_id).await?.ok_or_else(invalid)?;
        if s.epoch != user.epoch {
            return Err(invalid());
        }
        if now.saturating_sub(s.last_seen_at) >= TOUCH_MS {
            s.last_seen_at = now;
            if !store.touch_session(&s.id, s.epoch, now).await? {
                return Err(invalid());
            }
        }
        Ok((s, user))
    }

    pub(crate) async fn full_verified(
        &self,
        token: Option<&str>,
    ) -> Result<(SessionRecord, UserRecord)> {
        let (s, u) = self.session(token, Want::Full).await?;
        if u.email_verified_at.is_none() {
            return Err(Code::EmailUnverified.into());
        }
        Ok((s, u))
    }

    pub(crate) async fn fresh(&self, token: Option<&str>) -> Result<(SessionRecord, UserRecord)> {
        let (s, u) = self.full_verified(token).await?;
        if self.now().saturating_sub(s.step_at) > FRESH_STEP_MS {
            return Err(Code::StepRequired.into());
        }
        if s.level < 2 && self.has_second_factor(&u.id).await? {
            return Err(Code::StepRequired.into());
        }
        Ok((s, u))
    }

    pub(crate) async fn totp_enabled(&self, user_id: &str) -> Result<Option<TotpRecord>> {
        Ok(self
            .ports
            .store()
            .totp(user_id)
            .await?
            .filter(|t| t.enabled))
    }

    pub(crate) async fn check_first_factor_password(
        &self,
        session: &SessionRecord,
        user: &UserRecord,
        password: Option<&str>,
        client: &Client,
    ) -> Result<()> {
        if session.level >= 2 {
            return Ok(());
        }
        self.limit(&format!("reauth:{}", user.id), 10, 15 * MINUTE)
            .await?;
        if password.is_some_and(|p| password::verify(p, &user.password_hash)) {
            return Ok(());
        }
        self.log_event_best_effort(&user.id, EventKind::SignInFailed, client)
            .await;
        Err(invalid_credentials())
    }

    pub(crate) async fn has_second_factor(&self, user_id: &str) -> Result<bool> {
        Ok(self.totp_enabled(user_id).await?.is_some()
            || !self.ports.store().passkeys(user_id).await?.is_empty())
    }

    async fn charge_second(&self, user_id: &str) -> Result<()> {
        self.limit(&format!("second:{user_id}"), 10, 15 * MINUTE)
            .await
    }

    /// `None` is a wrong code. Only the store knows whether a recovery code is
    /// the user's and unspent, so it refuses the others when it spends one.
    async fn read_code(&self, user: &UserRecord, code: &str) -> Result<Option<FactorCode>> {
        if let Some(c) = totp::parse_code(code) {
            let Some(t) = self.totp_enabled(&user.id).await? else {
                return Ok(None);
            };
            let Some(secret) = self.keys.open("totp", &user.id, &t.sealed) else {
                return Err(Code::Internal.into());
            };
            return Ok(totp::verify(&secret, c, self.now(), t.last_step)
                .map(|step| FactorCode::Totp { step }));
        }
        Ok(recovery::normalise(code).map(|n| FactorCode::Recovery {
            hash: self.keys.recovery_hash(&user.id, &n),
        }))
    }

    /// Spends `code` to turn session `from` into `to`. `false` is a wrong or
    /// spent code.
    async fn step_up(
        &self,
        user: &UserRecord,
        from: &SessionRecord,
        to: &SessionRecord,
        code: &str,
        client: &Client,
    ) -> Result<bool> {
        self.charge_second(&user.id).await?;
        let Some(code) = self.read_code(user, code).await? else {
            return Ok(false);
        };
        let used = self.recovery_use(user, &code, client);
        let receipt = self.step_receipt(&user.id);
        let store = self.ports.store();
        let answer = store
            .step_up(from, to, &code, used.as_ref(), &receipt)
            .await;
        if !self.step_was_saved(answer, &receipt).await? {
            return Ok(false);
        }
        if let Some(used) = &used {
            self.mail_notice(used).await;
        }
        Ok(true)
    }

    /// Proves which request saved a step when its answer is lost: another
    /// request can leave the same session and code behind. Its ID never leaves
    /// the service, and it expires and is purged like a challenge.
    pub(crate) fn step_receipt(&self, user_id: &str) -> ChallengeRecord {
        self.challenge(ChallengePurpose::Reauth, Some(user_id))
    }

    /// Whether the step the store `answered` is saved. `false` is a code or
    /// passkey use that it refused.
    pub(crate) async fn step_was_saved(
        &self,
        answered: PortResult<StepUp>,
        receipt: &ChallengeRecord,
    ) -> Result<bool> {
        match answered {
            Ok(StepUp::Done) => Ok(true),
            Ok(StepUp::CodeRefused) => Ok(false),
            Ok(StepUp::SessionEnded) => Err(Code::SessionInvalid.into()),
            Err(e) => match self
                .ports
                .store()
                .take_challenge(&receipt.id, receipt.purpose, self.now())
                .await
            {
                Ok(Some(_)) => Ok(true),
                _ => Err(e.into()),
            },
        }
    }

    /// The event of using `code`, if it is a recovery code.
    fn recovery_use(
        &self,
        user: &UserRecord,
        code: &FactorCode,
        client: &Client,
    ) -> Option<SecurityEvent> {
        matches!(code, FactorCode::Recovery { .. })
            .then(|| self.event(&user.id, EventKind::RecoveryCodeUsed, client))
    }

    /// Whether a password write that failed was saved and only its answer was
    /// lost. The salt makes `hash` unique to one request.
    async fn password_was_saved(&self, user_id: &str, hash: &str) -> bool {
        let user = self.ports.store().user(user_id).await;
        matches!(user, Ok(Some(u)) if u.password_hash == hash)
    }

    pub(crate) fn make_recovery_codes(&self, user_id: &str) -> (Vec<String>, Vec<[u8; 32]>) {
        let codes: Vec<String> = (0..recovery::COUNT)
            .map(|_| recovery::make(self.random()))
            .collect();
        let hashes: Vec<[u8; 32]> = codes
            .iter()
            .filter_map(|c| recovery::normalise(c))
            .map(|n| self.keys.recovery_hash(user_id, &n))
            .collect();
        (codes, hashes)
    }

    async fn send_link(
        &self,
        user: &UserRecord,
        purpose: Purpose,
        to: &str,
        session: Option<&SessionRecord>,
    ) -> Result<()> {
        let (token, link) = self.new_link(user, purpose, to);
        if !self
            .ports
            .store()
            .insert_email_token(&link, session.map(|s| (s.id.as_str(), s.epoch)))
            .await?
        {
            if session.is_some() {
                return Err(Code::SessionInvalid.into());
            }
            return Ok(());
        }
        self.mail_link(user, &link, &token).await;
        Ok(())
    }

    /// A link that is not saved yet, and the token its mail carries.
    fn new_link(&self, user: &UserRecord, purpose: Purpose, to: &str) -> (String, EmailToken) {
        let now = self.now();
        let (token, hash) = crypto::new_token(self.random());
        let ttl = match purpose {
            Purpose::Verify => VERIFY_TTL_MS,
            Purpose::Reset => RESET_TTL_MS,
            Purpose::EmailChange => EMAIL_CHANGE_TTL_MS,
        };
        let link = EmailToken {
            token_hash: hash,
            purpose,
            user_id: user.id.clone(),
            email: to.to_owned(),
            epoch: user.epoch,
            created_at: now,
            expires_at: now + ttl,
            used_at: None,
        };
        (token, link)
    }

    async fn mail_link(&self, user: &UserRecord, link: &EmailToken, token: &str) {
        let to = &link.email;
        let m = match link.purpose {
            Purpose::Verify => mail::verify(to, &user.name, &self.link("/verify", token)),
            Purpose::Reset => mail::reset(to, &user.name, &self.link("/reset/new", token)),
            Purpose::EmailChange => {
                mail::email_change(to, &user.name, &self.link("/verify", token))
            }
        };
        self.send(m).await;
    }

    /// The throttle key of a client address: the address itself for IPv4,
    /// its /64 for IPv6 (one host usually holds a whole /64).
    pub(crate) fn ip_key(prefix: &str, client: &Client) -> String {
        let ip = match client.ip.as_deref().map(str::parse::<std::net::IpAddr>) {
            Some(Ok(std::net::IpAddr::V6(v6))) => {
                let s = v6.segments();
                format!("{:x}:{:x}:{:x}:{:x}::/64", s[0], s[1], s[2], s[3])
            }
            Some(Ok(v4)) => v4.to_string(),
            _ => "none".to_owned(),
        };
        format!("{prefix}:ip:{ip}")
    }

    pub async fn signup(&self, form: &Signup<'_>, client: &Client) -> Result<()> {
        let Signup {
            invite,
            email: email_in,
            name,
            password: pw,
            legal_version,
            captcha,
        } = *form;
        if self.config.signup == SignupMode::Closed {
            return Err(Code::SignupClosed.into());
        }
        let date_format = time::macros::format_description!("[year]-[month]-[day]");
        if legal_version.is_some_and(|version| {
            version.len() != 10 || time::Date::parse(version, date_format).is_err()
        }) {
            return Err(AccountError::new(Code::InvalidRequest)
                .detail("The legal document version is not valid."));
        }
        self.limit(&Self::ip_key("signup", client), 10, HOUR)
            .await?;
        let email = email::parse(email_in).ok_or(Code::InvalidEmail)?;
        let name = clean_name(name)?;
        let store = self.ports.store();
        let now = self.now();
        let fixture = email::is_fixture(&email.key);
        let needs_invite = self.config.signup == SignupMode::Invite || fixture || invite.is_some();
        let mut invite_confirms = false;
        let mut legacy_retry = false;
        let invite_hash = match (needs_invite, invite) {
            (true, None) => return Err(Code::InviteInvalid.into()),
            (true, Some(t)) => {
                if !crypto::token_shape_ok(t) {
                    return Err(Code::InviteInvalid.into());
                }
                let h = crypto::token_hash(t);
                let Some(found) = store.invite(&h).await?.filter(|i| {
                    i.expires_at > now
                        && i.email_key == email.key
                        && (!fixture
                            || i.used_at.is_none() && i.id.starts_with(email::SMOKE_INVITE_PREFIX))
                }) else {
                    return Err(Code::InviteInvalid.into());
                };
                if found.used_at.is_some() && store.user_by_email(&email.key).await?.is_none() {
                    return Err(Code::InviteInvalid.into());
                }
                invite_confirms = fixture || found.id.starts_with(email::CONFIRMING_INVITE_PREFIX);
                legacy_retry = found.used_at.is_some() && !invite_confirms;
                Some(h)
            }
            _ => None,
        };
        let open_enrollment = self.config.signup == SignupMode::Open && invite_hash.is_none();
        const OPEN_SIGNUP_COUNTER: &str = "signup:open:day";
        if open_enrollment {
            let token = captcha
                .map(str::trim)
                .filter(|t| !t.is_empty() && t.len() <= MAX_CAPTCHA_TOKEN)
                .ok_or(Code::CaptchaFailed)?;
            if let Some(wait) = self
                .ports
                .throttle()
                .check(
                    OPEN_SIGNUP_COUNTER,
                    self.config.open_signup_daily_cap,
                    DAY,
                    self.now(),
                )
                .await?
            {
                return Err(AccountError::rate_limited(wait));
            }
            if !self
                .ports
                .captcha()
                .passed(token, client.ip.as_deref())
                .await?
            {
                return Err(Code::CaptchaFailed.into());
            }
            // Turnstile's own single-use check converges eventually: a token
            // is claimed here, once, before it can admit a sign-up. Two fixed
            // windows half an hour apart: two uses within a token's lifetime
            // (5 minutes) always fall in the same window of one of them.
            let claim = codec::b64url(&crypto::sha256(token.as_bytes()));
            let now = self.now();
            for (n, offset) in [(0, 0), (1, 30 * MINUTE)] {
                let taken = self
                    .ports
                    .throttle()
                    .hit(
                        &format!("signup:captcha:{n}:{claim}"),
                        1,
                        HOUR,
                        now + offset,
                    )
                    .await?;
                if taken.is_some() {
                    return Err(Code::CaptchaFailed.into());
                }
            }
        }
        self.check_new_password(pw, &email.key, &name).await?;
        if open_enrollment {
            self.limit(OPEN_SIGNUP_COUNTER, self.config.open_signup_daily_cap, DAY)
                .await?;
        }
        let existing = store.user_by_email(&email.key).await?;
        // A new address makes the same write, so the work does not reveal it.
        let mail_counter = if self.config.signup == SignupMode::Invite && existing.is_none() {
            "signup:new"
        } else {
            "signup:mail"
        };
        let mail_allowed = self
            .within(&format!("{mail_counter}:{}", email.key), 3, HOUR)
            .await?;
        if let Some(existing) = existing {
            let _ = self.hash_password(pw)?;
            if legacy_retry && existing.email_verified_at.is_none() && mail_allowed {
                return self
                    .send_link(&existing, Purpose::Verify, &existing.email, None)
                    .await;
            }
            store.equalise().await?;
            if invite_confirms {
                // A confirmed address is also logged.
                store.equalise().await?;
            }
            if mail_allowed {
                let url = format!("{}/sign-in", self.config.console_origin);
                self.send(mail::already_registered(
                    &existing.email,
                    &existing.name,
                    &url,
                ))
                .await;
            }
            return Ok(());
        }
        let user = UserRecord {
            id: self.id("usr"),
            email: email.display.clone(),
            email_key: email.key.clone(),
            name,
            password_hash: self.hash_password(pw)?,
            email_verified_at: invite_confirms.then_some(now),
            epoch: 0,
            created_at: now,
            updated_at: now,
        };
        let link = (!invite_confirms).then(|| self.new_link(&user, Purpose::Verify, &user.email));
        let saved = store
            .insert_user(
                &user,
                invite_hash.as_ref(),
                link.as_ref().map(|(_, link)| link),
                self.now(),
                legal_version,
            )
            .await;
        // Only the answer may be lost: the user's ID is new to this request.
        let created = match saved {
            Ok(created) => created,
            Err(e) => match store.user(&user.id).await {
                Ok(Some(_)) => InsertUser::Created,
                _ => return Err(e.into()),
            },
        };
        match created {
            InsertUser::Created => {}
            InsertUser::AddressTaken => return Ok(()),
            InsertUser::InviteUnusable => return Err(Code::InviteInvalid.into()),
        }
        if fixture {
            return Ok(());
        }
        match link {
            Some((token, link)) => self.mail_link(&user, &link, &token).await,
            None => {
                self.log_event_best_effort(&user.id, EventKind::EmailVerified, client)
                    .await;
            }
        }
        Ok(())
    }

    pub async fn resend_verification(&self, email_in: &str, client: &Client) -> Result<()> {
        self.limit(&Self::ip_key("resend", client), 20, HOUR)
            .await?;
        let email = email::parse(email_in).ok_or(Code::InvalidEmail)?;
        if !self
            .within(&format!("resend:mail:{}", email.key), 5, HOUR)
            .await?
        {
            return Ok(());
        }
        match self.ports.store().user_by_email(&email.key).await? {
            Some(u) if u.email_verified_at.is_none() => {
                self.send_link(&u, Purpose::Verify, &u.email, None).await?;
            }
            _ => self.ports.store().equalise().await?,
        }
        Ok(())
    }

    pub async fn verify_email(
        &self,
        token: &str,
        password: Option<&str>,
        client: &Client,
    ) -> Result<Verified> {
        if !crypto::token_shape_ok(token) {
            return Err(Code::TokenInvalid.into());
        }
        self.limit(&Self::ip_key("verify", client), 30, HOUR)
            .await?;
        let store = self.ports.store();
        let now = self.now();
        let hash = crypto::token_hash(token);
        if let Some(t) = store.email_token(&hash, Purpose::Verify, now).await? {
            let user = store.user(&t.user_id).await?.ok_or(Code::TokenInvalid)?;
            if user.email != t.email {
                return Err(Code::TokenInvalid.into());
            }
            self.limit(&format!("verify:{}", user.id), 10, 15 * MINUTE)
                .await?;
            if !password.is_some_and(|p| password::verify(p, &user.password_hash)) {
                return Err(invalid_credentials());
            }
            if !store.confirm_email(&t, self.now()).await? {
                return Err(Code::TokenInvalid.into());
            }
            self.log_event_best_effort(&user.id, EventKind::EmailVerified, client)
                .await;
            return Ok(Verified::Address);
        }
        if let Some(t) = store.email_token(&hash, Purpose::EmailChange, now).await? {
            let user = store.user(&t.user_id).await?.ok_or(Code::TokenInvalid)?;
            let new = email::parse(&t.email).ok_or(Code::TokenInvalid)?;
            if email::is_fixture(&new.key) || email::is_fixture(&user.email_key) {
                return Err(Code::TokenInvalid.into());
            }
            let changed = self.event(&user.id, EventKind::EmailChanged, client);
            let answer = store
                .change_email(&t, &user.email, &new.display, &new.key, &changed)
                .await;
            let saved = match answer {
                Err(_) if self.was_saved(&changed).await => true,
                saved => saved?,
            };
            if !saved {
                return Err(Code::TokenInvalid.into());
            }
            self.mail_notice(&changed).await;
            return Ok(Verified::EmailChanged);
        }
        Err(Code::TokenInvalid.into())
    }

    pub async fn login_password(
        &self,
        email_in: &str,
        pw: &str,
        client: &Client,
    ) -> Result<Issued> {
        self.limit(&Self::ip_key("login", client), 50, 15 * MINUTE)
            .await?;
        let key: String = email_in
            .trim()
            .to_ascii_lowercase()
            .chars()
            .take(email::MAX_LEN)
            .collect();
        self.limit(
            &format!("login:mail:{key}:{}", Self::ip_key("", client)),
            10,
            15 * MINUTE,
        )
        .await?;
        self.limit(&format!("login:mail:{key}"), 100, 15 * MINUTE)
            .await?;
        let user = match email::parse(email_in) {
            Some(e) => self.ports.store().user_by_email(&e.key).await?,
            None => None,
        };
        let Some(user) = user else {
            self.same_work_as_a_failed_sign_in(pw).await?;
            return Err(invalid_credentials());
        };
        if !password::verify(pw, &user.password_hash) {
            self.log_event_best_effort(&user.id, EventKind::SignInFailed, client)
                .await;
            return Err(invalid_credentials());
        }
        if user.email_verified_at.is_none() {
            self.log_event_best_effort(&user.id, EventKind::SignInFailed, client)
                .await;
            return Err(invalid_credentials());
        }
        if self.has_second_factor(&user.id).await? {
            return self.issue(&user, Stage::SecondStep, 1, None, client).await;
        }
        let issued = self.issue(&user, Stage::Full, 1, None, client).await?;
        self.log_event_best_effort(&user.id, EventKind::SignIn, client)
            .await;
        Ok(issued)
    }

    async fn finish_second_step(
        &self,
        token: Option<&str>,
        code: &str,
        recovery_only: bool,
        client: &Client,
    ) -> Result<Issued> {
        let (half, user) = self.session(token, Want::SecondStep).await?;
        let (issued, full) = self.new_session(&user, Stage::Full, 2, None, client);
        let shape_ok = if recovery_only {
            recovery::normalise(code).is_some()
        } else {
            totp::parse_code(code).is_some()
        };
        if !shape_ok || !self.step_up(&user, &half, &full, code, client).await? {
            self.log_event_best_effort(&user.id, EventKind::SecondStepFailed, client)
                .await;
            return Err(Code::CodeInvalid.into());
        }
        self.log_event_best_effort(&user.id, EventKind::SignIn, client)
            .await;
        Ok(issued)
    }

    pub async fn login_totp(
        &self,
        token: Option<&str>,
        code: &str,
        client: &Client,
    ) -> Result<Issued> {
        self.finish_second_step(token, code, false, client).await
    }

    pub async fn login_recovery(
        &self,
        token: Option<&str>,
        code: &str,
        client: &Client,
    ) -> Result<Issued> {
        self.finish_second_step(token, code, true, client).await
    }

    pub async fn resolve(&self, token: Option<&str>) -> Result<Resolved> {
        let (session, user) = self.session(token, Want::Any).await?;
        let store = self.ports.store();
        let mut workspaces = if session.stage == Stage::Full {
            store.memberships(&user.id).await?
        } else {
            Vec::new()
        };
        let now = self.now();
        let mut retried = false;
        for (w, _) in &workspaces {
            if w.state == WorkspaceState::SettingUp && provision_due_at(w) <= now {
                self.provision(&w.id).await?;
                retried = true;
            }
        }
        if retried {
            workspaces = store.memberships(&user.id).await?;
        }
        let needs = if session.stage == Stage::SecondStep {
            Some(Needs::SecondStep)
        } else if user.email_verified_at.is_none() {
            Some(Needs::VerifyEmail)
        } else if workspaces.is_empty() {
            Some(Needs::Workspace)
        } else {
            None
        };
        Ok(Resolved {
            csrf: self.keys.csrf(&session.id),
            user: self.user_view(user).await?,
            session,
            workspaces,
            needs,
        })
    }

    pub async fn logout(&self, token: Option<&str>, client: &Client) -> Result<()> {
        let (s, user) = self.session(token, Want::Any).await?;
        self.ports
            .store()
            .delete_session(&user.id, &s.id, None)
            .await?;
        self.log_event_best_effort(&user.id, EventKind::SignedOut, client)
            .await;
        Ok(())
    }

    pub async fn sessions(&self, token: Option<&str>) -> Result<(String, Vec<SessionRecord>)> {
        let (s, user) = self.session(token, Want::Full).await?;
        let now = self.now();
        let all = self
            .ports
            .store()
            .sessions(&user.id, now)
            .await?
            .into_iter()
            .filter(|x| {
                x.epoch == user.epoch
                    && !(x.stage == Stage::Full
                        && now.saturating_sub(x.last_seen_at) >= SESSION_IDLE_MS)
            })
            .collect();
        Ok((s.id, all))
    }

    pub async fn revoke_session(
        &self,
        token: Option<&str>,
        id: &str,
        client: &Client,
    ) -> Result<()> {
        let (s, user) = self.session(token, Want::Full).await?;
        match self
            .ports
            .store()
            .delete_session(&user.id, id, Some((&s.id, s.epoch)))
            .await?
        {
            crate::ports::DeleteSession::Deleted => {}
            crate::ports::DeleteSession::NotFound => return Err(Code::NotFound.into()),
            crate::ports::DeleteSession::Stale => return Err(Code::SessionInvalid.into()),
        }
        self.log_event_best_effort(&user.id, EventKind::SessionsRevoked, client)
            .await;
        Ok(())
    }

    pub async fn revoke_other_sessions(&self, token: Option<&str>, client: &Client) -> Result<()> {
        let (s, user) = self.session(token, Want::Full).await?;
        if self
            .ports
            .store()
            .delete_sessions(&user.id, Some(&s.id), Some(s.epoch))
            .await?
            .is_none()
        {
            return Err(Code::SessionInvalid.into());
        }
        self.log_event_best_effort(&user.id, EventKind::SessionsRevoked, client)
            .await;
        Ok(())
    }

    pub async fn reauth(
        &self,
        token: Option<&str>,
        pw: &str,
        code: Option<&str>,
        client: &Client,
    ) -> Result<u64> {
        let (s, user) = self.session(token, Want::Full).await?;
        self.limit(&format!("reauth:{}", user.id), 10, 15 * MINUTE)
            .await?;
        if !password::verify(pw, &user.password_hash) {
            self.log_event_best_effort(&user.id, EventKind::SignInFailed, client)
                .await;
            return Err(invalid_credentials());
        }
        let now = self.now();
        let mut stepped = SessionRecord {
            step_at: now,
            last_seen_at: now,
            ..s.clone()
        };
        if self.has_second_factor(&user.id).await? {
            stepped.level = 2;
            let ok = match code {
                Some(c) => self.step_up(&user, &s, &stepped, c, client).await?,
                None => false,
            };
            if !ok {
                self.log_event_best_effort(&user.id, EventKind::SecondStepFailed, client)
                    .await;
                return Err(Code::CodeInvalid.into());
            }
        } else if !self.ports.store().update_session(&stepped).await? {
            return Err(Code::SessionInvalid.into());
        }
        Ok(stepped.step_at)
    }

    pub async fn forgot_password(&self, email_in: &str, client: &Client) -> Result<()> {
        self.limit(&Self::ip_key("forgot", client), 20, HOUR)
            .await?;
        let email = email::parse(email_in).ok_or(Code::InvalidEmail)?;
        if !self
            .within(&format!("forgot:mail:{}", email.key), 3, HOUR)
            .await?
        {
            return Ok(());
        }
        match self.ports.store().user_by_email(&email.key).await? {
            Some(u) => self.send_link(&u, Purpose::Reset, &u.email, None).await?,
            None => self.ports.store().equalise().await?,
        }
        Ok(())
    }

    async fn reset_user(&self, token: &str) -> Result<(EmailToken, UserRecord)> {
        if !crypto::token_shape_ok(token) {
            return Err(Code::TokenInvalid.into());
        }
        let store = self.ports.store();
        let t = store
            .email_token(&crypto::token_hash(token), Purpose::Reset, self.now())
            .await?
            .ok_or(Code::TokenInvalid)?;
        let user = store.user(&t.user_id).await?.ok_or(Code::TokenInvalid)?;
        if user.email != t.email || user.epoch != t.epoch {
            return Err(Code::TokenInvalid.into());
        }
        Ok((t, user))
    }

    pub async fn reset_check(&self, token: &str) -> Result<bool> {
        let (_, user) = self.reset_user(token).await?;
        self.has_second_factor(&user.id).await
    }

    pub async fn reset_password(
        &self,
        token: &str,
        pw: &str,
        code: Option<&str>,
        client: &Client,
    ) -> Result<()> {
        let (t, user) = self.reset_user(token).await?;
        self.limit(&format!("reset:{}", user.id), 10, 15 * MINUTE)
            .await?;
        self.check_new_password(pw, &user.email_key, &user.name)
            .await?;
        let needs_factor = self.has_second_factor(&user.id).await?;
        if needs_factor && code.is_none() {
            return Err(Code::CodeInvalid.into());
        }
        if needs_factor {
            self.charge_second(&user.id).await?;
        }
        let code = match code {
            Some(c) if needs_factor => self.read_code(&user, c).await?,
            _ => None,
        };
        let used = code
            .as_ref()
            .and_then(|c| self.recovery_use(&user, c, client));
        let done = self.event(&user.id, EventKind::PasswordReset, client);
        let store = self.ports.store();
        let outcome = if needs_factor && code.is_none() {
            let link = store
                .take_email_token(&t.token_hash, Purpose::Reset, self.now())
                .await?;
            link.map_or(ResetPassword::LinkUnusable, |_| ResetPassword::CodeRefused)
        } else {
            let hash = self.hash_password(pw)?;
            match store
                .reset_password(&t, code.as_ref(), used.as_ref(), &hash, &done)
                .await
            {
                Err(_) if self.password_was_saved(&user.id, &hash).await => ResetPassword::Saved,
                outcome => outcome?,
            }
        };
        match outcome {
            ResetPassword::Saved => {}
            ResetPassword::LinkUnusable => return Err(Code::TokenInvalid.into()),
            ResetPassword::CodeRefused => {
                self.log_event_best_effort(&user.id, EventKind::SecondStepFailed, client)
                    .await;
                return Err(AccountError::new(Code::CodeInvalid)
                    .detail("The code was wrong, and the link is now used. Ask for a new one."));
            }
        }
        for event in used.iter().chain([&done]) {
            self.mail_notice(event).await;
        }
        Ok(())
    }

    pub async fn change_password(
        &self,
        token: Option<&str>,
        current: Option<&str>,
        new: &str,
        client: &Client,
    ) -> Result<Issued> {
        let (s, user) = self.fresh(token).await?;
        self.limit(&format!("reauth:{}", user.id), 10, 15 * MINUTE)
            .await?;
        let current_ok = match current {
            Some(c) => password::verify(c, &user.password_hash),
            None => s.level == 2,
        };
        if !current_ok {
            self.log_event_best_effort(&user.id, EventKind::SignInFailed, client)
                .await;
            return Err(invalid_credentials());
        }
        self.check_new_password(new, &user.email_key, &user.name)
            .await?;
        let hash = self.hash_password(new)?;
        let user = UserRecord {
            epoch: s.epoch + 1,
            ..user
        };
        let (issued, next) = self.new_session(&user, Stage::Full, s.level, Some(s.step_at), client);
        let changed = self.event(&user.id, EventKind::PasswordChanged, client);
        let store = self.ports.store();
        let saved = match store.change_password(&s, &next, &hash, &changed).await {
            Err(_) if self.password_was_saved(&user.id, &hash).await => true,
            saved => saved?,
        };
        if !saved {
            return Err(Code::SessionInvalid.into());
        }
        self.mail_notice(&changed).await;
        Ok(issued)
    }

    pub async fn change_email(
        &self,
        token: Option<&str>,
        new_in: &str,
        client: &Client,
    ) -> Result<()> {
        let (s, user) = self.fresh(token).await?;
        let new = email::parse(new_in).ok_or(Code::InvalidEmail)?;
        if email::is_fixture(&new.key) || email::is_fixture(&user.email_key) {
            return Err(Code::InvalidEmail.into());
        }
        if new.key == user.email_key {
            return Err(
                AccountError::new(Code::InvalidRequest).detail("That is already your address.")
            );
        }
        self.limit(&format!("email-change:{}", user.id), 5, HOUR)
            .await?;
        if self.ports.store().user_by_email(&new.key).await?.is_some() {
            if !self
                .ports
                .store()
                .check_session(&user.id, &s.id, s.epoch)
                .await?
            {
                return Err(Code::SessionInvalid.into());
            }
            self.send(mail::email_taken(&new.display)).await;
        } else {
            self.send_link(&user, Purpose::EmailChange, &new.display, Some(&s))
                .await?;
        }
        self.log_event_best_effort(&user.id, EventKind::EmailChangeRequested, client)
            .await;
        self.send(mail::notice(
            &user.email,
            &user.name,
            "Someone asked to change the sign-in address of your Kofra account. It changes only when the link sent to the new address is opened.",
        ))
        .await;
        Ok(())
    }

    pub async fn update_profile(&self, token: Option<&str>, name: &str) -> Result<UserView> {
        let (s, mut user) = self.full_verified(token).await?;
        user.name = clean_name(name)?;
        user.updated_at = self.now();
        if !self
            .ports
            .store()
            .set_name(&user.id, &user.name, s.epoch, &s.id, user.updated_at)
            .await?
        {
            return Err(Code::SessionInvalid.into());
        }
        self.user_view(user).await
    }

    async fn user_view(&self, user: UserRecord) -> Result<UserView> {
        let security = self.ports.store().user_security_summary(&user.id).await?;
        Ok(UserView {
            user,
            totp: security.totp,
            recovery_codes_left: security.recovery_codes_left,
            passkeys: security.passkeys,
        })
    }

    pub async fn totp_begin(&self, token: Option<&str>) -> Result<TotpSetup> {
        let (s, user) = self.fresh(token).await?;
        if self.totp_enabled(&user.id).await?.is_some() {
            return Err(Code::AlreadyEnabled.into());
        }
        let secret: [u8; totp::SECRET_LEN] = self.random();
        let sealed = self.keys.seal("totp", &user.id, &secret, self.random());
        if !self
            .ports
            .store()
            .begin_totp(
                &TotpRecord {
                    user_id: user.id.clone(),
                    sealed,
                    enabled: false,
                    last_step: 0,
                    created_at: self.now(),
                },
                s.epoch,
                &s.id,
            )
            .await?
        {
            return Err(if self.totp_enabled(&user.id).await?.is_some() {
                Code::AlreadyEnabled
            } else {
                Code::SessionInvalid
            }
            .into());
        }
        Ok(TotpSetup {
            secret: codec::base32(&secret),
            uri: totp::uri(&self.config.issuer, &user.email, &secret),
        })
    }

    pub async fn totp_confirm(
        &self,
        token: Option<&str>,
        code: &str,
        password: Option<&str>,
        client: &Client,
    ) -> Result<Option<Vec<String>>> {
        let (s, user) = self.fresh(token).await?;
        self.limit(&format!("second:{}", user.id), 10, 15 * MINUTE)
            .await?;
        self.check_first_factor_password(&s, &user, password, client)
            .await?;
        let store = self.ports.store();
        let rec = store
            .totp(&user.id)
            .await?
            .filter(|t| !t.enabled)
            .ok_or(Code::NotFound)?;
        let secret = self
            .keys
            .open("totp", &user.id, &rec.sealed)
            .ok_or(Code::Internal)?;
        let step = totp::parse_code(code)
            .and_then(|c| totp::verify(&secret, c, self.now(), 0))
            .ok_or(Code::CodeInvalid)?;
        let (codes, hashes) = self.make_recovery_codes(&user.id);
        let added = self.factor_added(&user.id, EventKind::TotpEnabled, client);
        let answer = store
            .enable_totp(&rec, step, &hashes, s.epoch, &s.id, &added)
            .await;
        let codes_saved = match answer {
            Ok(saved) => saved.ok_or(Code::SessionInvalid)?.1,
            Err(e) => self.factor_was_saved(&added).await.ok_or(e)?,
        };
        self.mail_notice(&added.factor).await;
        Ok(codes_saved.then_some(codes))
    }

    pub async fn totp_disable(&self, token: Option<&str>, client: &Client) -> Result<()> {
        let (s, user) = self.fresh(token).await?;
        let store = self.ports.store();
        if self.totp_enabled(&user.id).await?.is_none() {
            return Err(Code::NotFound.into());
        }
        let removed = self.event(&user.id, EventKind::TotpDisabled, client);
        let answered = match store.disable_totp(s.epoch, &s.id, &removed).await {
            Ok(None) => return Err(Code::SessionInvalid.into()),
            answered => answered.map(drop),
        };
        self.finish_removal(&removed, answered).await
    }

    pub async fn regenerate_recovery_codes(
        &self,
        token: Option<&str>,
        client: &Client,
    ) -> Result<Vec<String>> {
        let (s, user) = self.fresh(token).await?;
        if !self.has_second_factor(&user.id).await? {
            return Err(AccountError::new(Code::InvalidRequest)
                .detail("Turn on two-step verification first."));
        }
        let (codes, hashes) = self.make_recovery_codes(&user.id);
        let created = self.event(&user.id, EventKind::RecoveryCodesCreated, client);
        let store = self.ports.store();
        let answer = store
            .replace_recovery_codes(&hashes, s.epoch, &s.id, &created)
            .await;
        let saved = match answer {
            Err(_) if self.was_saved(&created).await => true,
            saved => saved?,
        };
        if !saved {
            return Err(Code::SessionInvalid.into());
        }
        self.mail_notice(&created).await;
        Ok(codes)
    }

    /// Creates a workspace. A request with the `key` of an earlier one of the
    /// same person gets the workspace that request made, whatever its name.
    pub async fn create_workspace(
        &self,
        token: Option<&str>,
        name: &str,
        key: Option<&str>,
    ) -> Result<(WorkspaceRecord, MemberRecord)> {
        let (s, user) = self.full_verified(token).await?;
        let name = clean_name(name)?;
        if name.chars().count() > 64 {
            return Err(AccountError::new(Code::InvalidRequest)
                .detail("Use a workspace name of 1 to 64 characters."));
        }
        let id = match key {
            None => codec::random_id("ws", self.random()),
            Some(key) => match self.workspace_of_key(&user.id, key).await? {
                (_, Some(made)) => return self.set_up(made).await,
                (id, None) => id,
            },
        };
        self.limit(&format!("workspace:{}", user.id), 10, DAY)
            .await?;
        let store = self.ports.store();
        let max_owned = self.config.max_owned_workspaces;
        let now = self.now();
        let ws = WorkspaceRecord {
            id,
            name,
            tenant_id: None,
            state: WorkspaceState::SettingUp,
            provision_tried_at: None,
            created_at: now,
        };
        let member = MemberRecord {
            workspace_id: ws.id.clone(),
            user_id: user.id.clone(),
            role: Role::Owner,
            active: true,
            created_at: now,
        };
        let saved = if store.owned_workspaces(&user.id).await? >= max_owned {
            Ok(InsertWorkspace::LimitReached)
        } else {
            store
                .insert_workspace(&ws, &member, max_owned, Some((&s.id, s.epoch)))
                .await
        };
        let refused: AccountError = match saved {
            Ok(InsertWorkspace::Created) => return self.set_up((ws, member)).await,
            Ok(InsertWorkspace::Stale) => return Err(Code::SessionInvalid.into()),
            Ok(InsertWorkspace::LimitReached) => Code::WorkspaceLimitReached.into(),
            Err(e) => e.into(),
        };
        // The workspace may be there all the same: this request saved it and
        // only the answer was lost, or another request with this key was faster.
        match store.memberships(&user.id).await {
            Ok(all) => match all.into_iter().find(|(w, _)| w.id == ws.id) {
                Some(found) => self.set_up(found).await,
                None => Err(refused),
            },
            Err(_) => Err(refused),
        }
    }

    /// The ID of the workspace that `key` stands for, and that workspace once it
    /// is there. The ID follows from the user and the key, so the store cannot
    /// save it twice. A closed workspace gives way to the next ID: the person was
    /// told to try again.
    async fn workspace_of_key(
        &self,
        user_id: &str,
        key: &str,
    ) -> Result<(String, Option<(WorkspaceRecord, MemberRecord)>)> {
        let store = self.ports.store();
        let mut closed = 0u32;
        loop {
            let hash = crypto::sha256(format!("workspace\n{user_id}\n{closed}\n{key}").as_bytes());
            let mut seed = [0u8; codec::ID_LEN];
            seed.copy_from_slice(&hash[..codec::ID_LEN]);
            let id = codec::random_id("ws", seed);
            // In this order: a workspace that another request saves in between
            // must not pass for a closed one.
            if store.owners(&id).await?.is_empty() {
                return Ok((id, None));
            }
            let all = store.memberships(user_id).await?;
            if let Some(made) = all.into_iter().find(|(w, _)| w.id == id) {
                return Ok((id, Some(made)));
            }
            closed += 1;
        }
    }

    /// Gives a saved workspace its storage tenant, unless it has one or a try is
    /// under way, and answers its current state.
    async fn set_up(
        &self,
        (ws, member): (WorkspaceRecord, MemberRecord),
    ) -> Result<(WorkspaceRecord, MemberRecord)> {
        let rejected = matches!(
            self.provision_attempt(&ws.id).await,
            Ok(Provisioned::Closed) | Err(ProvisionFailure::CloseFailed(_))
        );
        if rejected {
            let mut e = AccountError::new(Code::ServiceUnavailable)
                .detail("The workspace could not be set up. Try again.");
            e.retry_after = Some(5);
            return Err(e);
        }
        let found = match self.ports.store().memberships(&member.user_id).await {
            Ok(all) => match all.into_iter().find(|(w, _)| w.id == ws.id) {
                Some(found) => found,
                None => {
                    let mut e = AccountError::new(Code::ServiceUnavailable)
                        .detail("The workspace could not be set up. Try again.");
                    e.retry_after = Some(5);
                    return Err(e);
                }
            },
            Err(_) => (ws, member),
        };
        Ok(found)
    }

    async fn provision_attempt(
        &self,
        workspace_id: &str,
    ) -> std::result::Result<Provisioned, ProvisionFailure> {
        let store = self.ports.store();
        if !store
            .claim_provisioning(workspace_id, self.now())
            .await
            .map_err(|e| ProvisionFailure::Transient(e.into()))?
        {
            return Ok(Provisioned::Pending);
        }
        let owners = store
            .owners(workspace_id)
            .await
            .map_err(|e| ProvisionFailure::Transient(e.into()))?;
        if owners.is_empty() {
            return Ok(Provisioned::Pending);
        }
        let mut smoke_fixture = false;
        for owner in owners {
            let Some(user) = store
                .user(&owner)
                .await
                .map_err(|e| ProvisionFailure::Transient(e.into()))?
            else {
                return Ok(Provisioned::Pending);
            };
            smoke_fixture |= email::is_fixture(&user.email_key);
        }

        let tenancy = self.ports.tenancy();
        let tenant_id = match tenancy
            .create_tenant(&CreateTenant {
                external_ref: workspace_id.to_owned(),
                idempotency_key: workspace_id.to_owned(),
                smoke_fixture,
                plan: self.config.signup_plan.clone(),
                jurisdiction: self.config.jurisdiction.clone(),
            })
            .await
        {
            Ok(t) => t,
            Err(TenancyError::Retry) => return Ok(Provisioned::Pending),
            Err(TenancyError::Gone) => {
                store
                    .close_workspace(workspace_id)
                    .await
                    .map_err(|e| ProvisionFailure::CloseFailed(e.into()))?;
                return Ok(Provisioned::Closed);
            }
        };
        store
            .set_tenant(workspace_id, &tenant_id)
            .await
            .map_err(|e| ProvisionFailure::Transient(e.into()))?;
        Ok(Provisioned::Active)
    }

    pub async fn provision(&self, workspace_id: &str) -> Result<Provisioned> {
        self.provision_attempt(workspace_id)
            .await
            .map_err(|e| match e {
                ProvisionFailure::Transient(e) | ProvisionFailure::CloseFailed(e) => e,
            })
    }

    pub async fn retry_provisioning(&self, limit: usize) -> Result<ProvisioningRetries> {
        let due = self
            .ports
            .store()
            .workspaces_setting_up(self.now(), limit)
            .await?;
        let mut outcomes = ProvisioningRetries::default();
        for w in due {
            match self.provision(&w.id).await? {
                Provisioned::Active => outcomes.active += 1,
                Provisioned::Pending => outcomes.pending += 1,
                Provisioned::Closed => outcomes.closed += 1,
            }
        }
        Ok(outcomes)
    }

    pub async fn security_log(&self, token: Option<&str>) -> Result<Vec<SecurityEvent>> {
        let (_, user) = self.session(token, Want::Full).await?;
        Ok(self.ports.store().events(&user.id, 50).await?)
    }
}

enum ProvisionFailure {
    Transient(AccountError),
    CloseFailed(AccountError),
}
