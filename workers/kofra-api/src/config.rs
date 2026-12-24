use kofra_account::SignupMode;
use kofra_storage_mgmt::{BadToken, Tokens};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Deployment {
    Production,
    Staging,
    Local,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MailMode {
    Send,
    Log,
    Outbox,
    Capture(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MailSettings {
    pub mode: MailMode,
    pub allow: Option<Vec<String>>,
    pub others: MailMode,
    pub from: String,
    pub from_name: String,
    pub reply_to: Option<String>,
    pub operator_footer: Option<String>,
}

pub(crate) fn valid_support_email(value: &str) -> bool {
    let Some((local, domain)) = value.split_once('@') else {
        return false;
    };
    let Some((_, top)) = domain.rsplit_once('.') else {
        return false;
    };
    value.len() <= 254
        && local.len() <= 64
        && local.split('.').all(|part| {
            !part.is_empty()
                && part
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'+' | b'-'))
        })
        && (2..=63).contains(&top.len())
        && top.bytes().all(|byte| byte.is_ascii_alphabetic())
        && domain.split('.').all(|label| {
            label.len() <= 63
                && label
                    .as_bytes()
                    .first()
                    .is_some_and(u8::is_ascii_alphanumeric)
                && label
                    .as_bytes()
                    .last()
                    .is_some_and(u8::is_ascii_alphanumeric)
                && label
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
        })
}

impl MailSettings {
    pub fn sends(&self) -> bool {
        self.mode == MailMode::Send || self.others == MailMode::Send
    }

    pub fn mode_for(&self, to: &str) -> &MailMode {
        let Some(list) = &self.allow else {
            return &self.mode;
        };
        let to = to.trim().to_ascii_lowercase();
        let domain = to.rsplit_once('@').map(|(_, d)| format!("@{d}"));
        if list
            .iter()
            .any(|a| *a == to || Some(a.as_str()) == domain.as_deref())
        {
            &self.mode
        } else {
            &self.others
        }
    }
}

#[derive(Clone)]
pub enum StorageSetting {
    Stub,
    Mgmt { tokens: Tokens },
}

impl std::fmt::Debug for StorageSetting {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Stub => "Stub",
            Self::Mgmt { .. } => "Mgmt",
        })
    }
}

#[derive(Clone)]
pub struct Settings {
    pub deployment: Deployment,
    pub console_origin: String,
    pub s3_endpoint: String,
    pub signup: SignupMode,
    pub open_signup: Option<OpenSignup>,
    pub account_secret: [u8; 32],
    pub console_key: [u8; 32],
    pub cursor_key: [u8; 32],
    pub mail: MailSettings,
    pub breach_check: bool,
    pub smoke_workspace: Option<String>,
    pub storage: StorageSetting,
}

impl std::fmt::Debug for Settings {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Settings")
            .field("deployment", &self.deployment)
            .field("console_origin", &self.console_origin)
            .field("signup", &self.signup)
            .field("mail", &self.mail.mode)
            .field("storage", &self.storage)
            .finish_non_exhaustive()
    }
}

#[derive(Clone)]
pub struct OpenSignup {
    pub turnstile_secret: String,
    pub daily_cap: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BadSetting(pub &'static str);

fn key(get: &impl Fn(&str) -> Option<String>, name: &'static str) -> Result<[u8; 32], BadSetting> {
    let v = get(name).ok_or(BadSetting(name))?;
    let v = v.trim();
    if v.len() != 64 || !v.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(BadSetting(name));
    }
    let mut out = [0_u8; 32];
    for (i, o) in out.iter_mut().enumerate() {
        *o = u8::from_str_radix(&v[2 * i..2 * i + 2], 16).map_err(|_| BadSetting(name))?;
    }
    if out == [0; 32] {
        return Err(BadSetting(name));
    }
    Ok(out)
}

/// An origin in the form browsers send it (WebAuthn compares it exactly):
/// `https://host`, or `http://` locally; a port only when it is not the
/// default one; nothing else.
fn origin(v: &str, local: bool) -> Option<String> {
    // As written, before parsing: scheme, host, optional port, an optional
    // final "/", nothing else (parsing would fold `/app/..` into `/`).
    let rest = v.split_once("://")?.1;
    let rest = rest.strip_suffix('/').unwrap_or(rest);
    if rest.is_empty() || rest.contains(['/', '?', '#', '@', '\\']) {
        return None;
    }
    let u = worker::Url::parse(v).ok()?;
    let scheme_ok = u.scheme() == "https" || (local && u.scheme() == "http");
    let bare = !v.trim_end_matches('/').contains(['?', '#'])
        && u.username().is_empty()
        && u.password().is_none()
        && u.path() == "/"
        && u.query().is_none()
        && u.fragment().is_none();
    if !scheme_ok || !bare {
        return None;
    }
    let host = u.host_str()?;
    // `port()` is `None` for the scheme's default port: `:443` is dropped.
    Some(match u.port() {
        Some(p) => format!("{}://{host}:{p}", u.scheme()),
        None => format!("{}://{host}", u.scheme()),
    })
}

fn loopback_url(v: &str) -> bool {
    let Ok(u) = worker::Url::parse(v) else {
        return false;
    };
    u.scheme() == "http"
        && u.username().is_empty()
        && u.password().is_none()
        && matches!(u.host_str(), Some("127.0.0.1" | "localhost" | "[::1]"))
}

fn mail_mode(
    get: &impl Fn(&str) -> Option<String>,
    name: &'static str,
    deployment: Deployment,
) -> Result<MailMode, BadSetting> {
    let mode = match get(name).as_deref().map(str::trim) {
        Some("send") => MailMode::Send,
        Some("log") => MailMode::Log,
        Some("outbox") => MailMode::Outbox,
        Some("capture") => {
            let url = get("MAIL_CAPTURE_URL").ok_or(BadSetting("MAIL_CAPTURE_URL"))?;
            if !loopback_url(&url) {
                return Err(BadSetting("MAIL_CAPTURE_URL"));
            }
            MailMode::Capture(url)
        }
        _ => return Err(BadSetting(name)),
    };
    let test_only = matches!(mode, MailMode::Outbox | MailMode::Capture(_));
    if test_only && deployment == Deployment::Production
        || matches!(mode, MailMode::Capture(_)) && deployment != Deployment::Local
    {
        return Err(BadSetting(name));
    }
    Ok(mode)
}

impl Settings {
    pub fn parse(get: impl Fn(&str) -> Option<String>) -> Result<Self, BadSetting> {
        let deployment = match get("KOFRA_ENV").as_deref() {
            Some("production") => Deployment::Production,
            Some("staging") => Deployment::Staging,
            Some("local") => Deployment::Local,
            _ => return Err(BadSetting("KOFRA_ENV")),
        };
        let local = deployment == Deployment::Local;
        let console_origin = get("CONSOLE_ORIGIN")
            .and_then(|v| origin(&v, local))
            .ok_or(BadSetting("CONSOLE_ORIGIN"))?;
        let s3_endpoint = get("S3_ENDPOINT")
            .and_then(|v| origin(&v, local))
            .ok_or(BadSetting("S3_ENDPOINT"))?;
        let signup = match get("SIGNUP_MODE").as_deref() {
            Some("closed") => SignupMode::Closed,
            Some("invite") => SignupMode::Invite,
            Some("open") => SignupMode::Open,
            _ => return Err(BadSetting("SIGNUP_MODE")),
        };
        // Open sign-up only with its abuse controls: a Turnstile secret and
        // a daily cap. In any other mode they are unused (a Worker secret
        // outlives the release that set it, so it must not stop the API).
        let open_signup = match (signup, get("TURNSTILE_SECRET"), get("SIGNUP_DAILY_CAP")) {
            (SignupMode::Open, Some(secret), Some(cap)) => {
                let secret = secret.trim();
                let shaped = secret.len() <= 128
                    && secret.len() >= 22
                    && secret.as_bytes()[0].is_ascii_digit()
                    && secret.as_bytes()[1] == b'x'
                    && secret[2..]
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-');
                if !shaped {
                    return Err(BadSetting("TURNSTILE_SECRET"));
                }
                let daily_cap = cap
                    .trim()
                    .parse::<u32>()
                    .ok()
                    .filter(|n| (1..=10_000).contains(n))
                    .ok_or(BadSetting("SIGNUP_DAILY_CAP"))?;
                Some(OpenSignup {
                    turnstile_secret: secret.to_owned(),
                    daily_cap,
                })
            }
            (SignupMode::Open, None, _) => return Err(BadSetting("TURNSTILE_SECRET")),
            (SignupMode::Open, _, None) => return Err(BadSetting("SIGNUP_DAILY_CAP")),
            _ => None,
        };
        let mode = mail_mode(&get, "MAIL_MODE", deployment)?;
        let allow = match get("MAIL_ALLOW") {
            None => None,
            Some(v) => {
                let list: Vec<String> = v
                    .split(',')
                    .map(|a| a.trim().to_ascii_lowercase())
                    .filter(|a| !a.is_empty())
                    .collect();
                if list.is_empty() || list.iter().any(|a| !a.contains('@')) {
                    return Err(BadSetting("MAIL_ALLOW"));
                }
                Some(list)
            }
        };
        let others = if allow.is_some() {
            mail_mode(&get, "MAIL_OTHERS", deployment)?
        } else {
            MailMode::Log
        };
        if open_signup.is_some() && deployment == Deployment::Production {
            if mode != MailMode::Send {
                return Err(BadSetting("MAIL_MODE"));
            }
            if allow.is_some() && others != MailMode::Send {
                return Err(BadSetting("MAIL_OTHERS"));
            }
        }
        let from = get("MAIL_FROM")
            .filter(|v| {
                v.contains('@')
                    && !v.contains(['<', '>', ',', ' '])
                    && !v.chars().any(char::is_control)
            })
            .ok_or(BadSetting("MAIL_FROM"))?;
        let from_name = get("MAIL_FROM_NAME").unwrap_or_else(|| "Kofra".to_owned());
        if from_name.trim().is_empty()
            || from_name.len() > 100
            || from_name.chars().any(char::is_control)
        {
            return Err(BadSetting("MAIL_FROM_NAME"));
        }
        let seller_name = get("SELLER_LEGAL_NAME");
        let support_email = get("SUPPORT_EMAIL");
        let operator_footer = match (&seller_name, &support_email) {
            (None, None) if local => None,
            (name, email) => {
                let name = name
                    .as_deref()
                    .filter(|value| {
                        !value.trim().is_empty()
                            && value.len() <= 200
                            && !value.chars().any(char::is_control)
                    })
                    .ok_or(BadSetting("SELLER_LEGAL_NAME"))?;
                let email = email
                    .as_deref()
                    .filter(|value| valid_support_email(value))
                    .ok_or(BadSetting("SUPPORT_EMAIL"))?;
                Some(format!("Kofra is operated by {name} · {email}"))
            }
        };
        let reply_to = get("MAIL_REPLY_TO");
        if reply_to.as_deref().is_some_and(|value| {
            kofra_account::email::parse(value).is_none_or(|mailbox| mailbox.display != value)
        }) {
            return Err(BadSetting("MAIL_REPLY_TO"));
        }
        let reply_to = reply_to.or(support_email);
        let breach_check = match get("BREACH_CHECK").as_deref() {
            None | Some("on") => true,
            Some("off") if local => false,
            _ => return Err(BadSetting("BREACH_CHECK")),
        };
        let storage = match get("STORAGE_PLANE").as_deref() {
            None | Some("stub") if deployment != Deployment::Production => StorageSetting::Stub,
            Some("mgmt") => {
                const STANDARD: &str = "STORAGE_MGMT_TOKEN";
                const CONFIRMED: &str = "STORAGE_MGMT_TOKEN_CONFIRMED";
                let standard = get(STANDARD)
                    .filter(|t| kofra_storage_mgmt::tokens::well_formed(t))
                    .ok_or(BadSetting(STANDARD))?;
                let confirmed = get(CONFIRMED).ok_or(BadSetting(CONFIRMED))?;
                let tokens = Tokens::new(standard, confirmed).map_err(|e| match e {
                    BadToken::Standard => BadSetting(STANDARD),
                    BadToken::Confirmed => BadSetting(CONFIRMED),
                })?;
                StorageSetting::Mgmt { tokens }
            }
            _ => return Err(BadSetting("STORAGE_PLANE")),
        };
        let account_secret = key(&get, "ACCOUNT_SECRET_KEY")?;
        let console_key = key(&get, "ASSERTION_KEY")?;
        let cursor_key = key(&get, "CURSOR_KEY")?;
        if account_secret == console_key {
            return Err(BadSetting("ASSERTION_KEY"));
        }
        if account_secret == cursor_key || console_key == cursor_key {
            return Err(BadSetting("CURSOR_KEY"));
        }
        let smoke_workspace = get("CONSOLE_SMOKE_WORKSPACE");
        if smoke_workspace
            .as_deref()
            .is_some_and(|id| !kofra_api_core::ids::is_id(id, "ws"))
        {
            return Err(BadSetting("CONSOLE_SMOKE_WORKSPACE"));
        }
        Ok(Self {
            deployment,
            console_origin,
            s3_endpoint,
            signup,
            open_signup,
            account_secret,
            console_key,
            cursor_key,
            mail: MailSettings {
                mode,
                allow,
                others,
                from,
                from_name,
                reply_to,
                operator_footer,
            },
            breach_check,
            smoke_workspace,
            storage,
        })
    }

    pub fn subkey(&self, purpose: &[u8]) -> [u8; 32] {
        let hk =
            hkdf::Hkdf::<sha2::Sha256>::new(Some(b"kofra-api-worker-v1"), &self.account_secret);
        let mut out = [0_u8; 32];
        hk.expand(purpose, &mut out)
            .expect("32 bytes is a valid HKDF-SHA256 length");
        out
    }

    pub fn accounts(&self) -> kofra_account::Config {
        let mut c = kofra_account::Config::new(&self.console_origin);
        c.signup = self.signup;
        c.open_signup_daily_cap = self.open_signup.as_ref().map_or(0, |open| open.daily_cap);
        c
    }

    pub fn api(&self) -> kofra_api_core::Config {
        kofra_api_core::Config {
            s3_endpoint: self.s3_endpoint.clone(),
            console_url: self.console_origin.clone(),
            cursor_key: self.cursor_key,
            console_key: Some(self.console_key),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::*;

    fn at(local: &str, domain: &str) -> String {
        format!("{local}{}{domain}", '@')
    }

    fn base() -> HashMap<&'static str, String> {
        HashMap::from([
            ("KOFRA_ENV", "staging".to_owned()),
            ("CONSOLE_ORIGIN", "https://console.example.com".to_owned()),
            ("S3_ENDPOINT", "https://s3.example.com".to_owned()),
            ("SIGNUP_MODE", "invite".to_owned()),
            ("MAIL_MODE", "send".to_owned()),
            ("MAIL_FROM", at("noreply", "mail.example.com")),
            ("SELLER_LEGAL_NAME", "Fixture Seller".to_owned()),
            ("SUPPORT_EMAIL", at("support", "example.test")),
            ("ACCOUNT_SECRET_KEY", "11".repeat(32)),
            ("ASSERTION_KEY", "22".repeat(32)),
            ("CURSOR_KEY", "33".repeat(32)),
        ])
    }

    fn parse(m: &HashMap<&'static str, String>) -> Result<Settings, BadSetting> {
        Settings::parse(|k| m.get(k).cloned())
    }

    #[test]
    fn a_complete_configuration_parses() {
        let s = parse(&base()).unwrap();
        assert_eq!(s.deployment, Deployment::Staging);
        assert_eq!(s.account_secret, [0x11; 32]);
        assert_eq!(s.mail.mode, MailMode::Send);
        assert_eq!(s.mail.from_name, "Kofra");
        assert!(s.breach_check);
        assert_eq!(s.accounts().rp_id, "console.example.com");
        assert_eq!(s.api().console_key, Some([0x22; 32]));
        let shown = format!("{s:?}");
        for key in [s.account_secret, s.console_key, s.cursor_key] {
            let hex: String = key.iter().map(|b| format!("{b:02x}")).collect();
            assert!(
                !shown.contains(&format!("{key:?}")) && !shown.contains(&hex),
                "{shown}"
            );
        }
    }

    #[test]
    fn reply_to_requires_one_bounded_mailbox() {
        let mut settings = base();
        assert_eq!(
            parse(&settings).unwrap().mail.reply_to,
            settings.get("SUPPORT_EMAIL").cloned()
        );
        for invalid in [
            "user@@example.com",
            "user\n@example.com",
            "user@example.com\r\n",
            "user@example.com,other@example.com",
        ] {
            settings.insert("MAIL_REPLY_TO", invalid.to_owned());
            assert_eq!(parse(&settings).err(), Some(BadSetting("MAIL_REPLY_TO")));
        }
        settings.insert("MAIL_REPLY_TO", at("o'brien+reply", "example.com"));
        assert_eq!(
            parse(&settings).unwrap().mail.reply_to,
            settings.get("MAIL_REPLY_TO").cloned()
        );
    }

    #[test]
    fn smoke_workspace_is_optional_validated_and_hidden_from_debug() {
        let mut m = base();
        let fixture = kofra_api_core::ids::make("ws", 1, [1; 10]);
        assert!(parse(&m).unwrap().smoke_workspace.is_none());
        m.insert("CONSOLE_SMOKE_WORKSPACE", fixture.clone());
        let settings = parse(&m).unwrap();
        assert_eq!(settings.smoke_workspace.as_deref(), Some(fixture.as_str()));
        assert!(!format!("{settings:?}").contains(&fixture));
        m.insert("CONSOLE_SMOKE_WORKSPACE", "invalid".to_owned());
        assert_eq!(parse(&m).err(), Some(BadSetting("CONSOLE_SMOKE_WORKSPACE")));
    }

    #[test]
    fn the_storage_plane_is_the_stub_unless_set_to_mgmt_with_both_tokens() {
        assert!(matches!(
            parse(&base()).unwrap().storage,
            StorageSetting::Stub
        ));
        let mut m = base();
        m.insert("STORAGE_PLANE", "stub".to_owned());
        assert!(matches!(parse(&m).unwrap().storage, StorageSetting::Stub));
        m.insert("STORAGE_PLANE", "mgmt".to_owned());
        assert_eq!(parse(&m).err(), Some(BadSetting("STORAGE_MGMT_TOKEN")));
        for bad in ["short", "has a space in it ok", "tab\tseparated-token-x"] {
            m.insert("STORAGE_MGMT_TOKEN", bad.to_owned());
            assert_eq!(
                parse(&m).err(),
                Some(BadSetting("STORAGE_MGMT_TOKEN")),
                "{bad}"
            );
        }
        let token = "storage-token-for-tests-0123456789";
        m.insert("STORAGE_MGMT_TOKEN", token.to_owned());
        assert_eq!(
            parse(&m).err(),
            Some(BadSetting("STORAGE_MGMT_TOKEN_CONFIRMED"))
        );
        for bad in ["short", "has a space in it ok", token] {
            m.insert("STORAGE_MGMT_TOKEN_CONFIRMED", bad.to_owned());
            assert_eq!(
                parse(&m).err(),
                Some(BadSetting("STORAGE_MGMT_TOKEN_CONFIRMED")),
                "{bad}"
            );
        }
        let confirmed = "confirmed-token-for-tests-9876543210";
        m.insert("STORAGE_MGMT_TOKEN_CONFIRMED", confirmed.to_owned());
        let s = parse(&m).unwrap();
        assert!(matches!(s.storage, StorageSetting::Mgmt { .. }));
        let shown = format!("{s:?}");
        assert!(
            !shown.contains(token) && !shown.contains(confirmed),
            "{shown}"
        );
        assert!(shown.contains("Mgmt"));
        m.insert("STORAGE_PLANE", "real".to_owned());
        assert_eq!(parse(&m).err(), Some(BadSetting("STORAGE_PLANE")));
    }

    #[test]
    fn open_sign_up_needs_a_turnstile_secret_and_a_daily_cap() {
        let secret = format!("0x{}", "A".repeat(22));
        let mut m = base();
        assert!(parse(&m).unwrap().open_signup.is_none());
        assert_eq!(parse(&m).unwrap().accounts().open_signup_daily_cap, 0);
        m.insert("SIGNUP_MODE", "open".to_owned());
        assert_eq!(parse(&m).err(), Some(BadSetting("TURNSTILE_SECRET")));
        m.insert("TURNSTILE_SECRET", secret.clone());
        assert_eq!(parse(&m).err(), Some(BadSetting("SIGNUP_DAILY_CAP")));
        for bad in ["0", "10001", "-1", "ten", ""] {
            m.insert("SIGNUP_DAILY_CAP", bad.to_owned());
            assert_eq!(
                parse(&m).err(),
                Some(BadSetting("SIGNUP_DAILY_CAP")),
                "{bad}"
            );
        }
        m.insert("SIGNUP_DAILY_CAP", "200".to_owned());
        let s = parse(&m).unwrap();
        assert_eq!(s.signup, SignupMode::Open);
        assert_eq!(s.accounts().open_signup_daily_cap, 200);
        assert_eq!(s.open_signup.as_ref().unwrap().turnstile_secret, secret);
        assert!(!format!("{s:?}").contains(&secret));
        for bad in [
            "0xshort",
            "xx0000000000000000000000000",
            "0x has spaces in the secret",
        ] {
            m.insert("TURNSTILE_SECRET", bad.to_owned());
            assert_eq!(
                parse(&m).err(),
                Some(BadSetting("TURNSTILE_SECRET")),
                "{bad}"
            );
        }
        let mut prod = m.clone();
        prod.insert("TURNSTILE_SECRET", secret.clone());
        prod.insert("KOFRA_ENV", "production".to_owned());
        prod.insert("STORAGE_PLANE", "mgmt".to_owned());
        prod.insert(
            "STORAGE_MGMT_TOKEN",
            "storage-token-for-tests-0123456789".to_owned(),
        );
        prod.insert(
            "STORAGE_MGMT_TOKEN_CONFIRMED",
            "confirmed-token-for-tests-9876543210".to_owned(),
        );
        prod.insert("MAIL_ALLOW", at("owner", "example.com"));
        prod.insert("MAIL_OTHERS", "log".to_owned());
        assert_eq!(parse(&prod).err(), Some(BadSetting("MAIL_OTHERS")));
        prod.insert("MAIL_OTHERS", "send".to_owned());
        assert!(parse(&prod).unwrap().open_signup.is_some());
        prod.insert("MAIL_MODE", "log".to_owned());
        assert_eq!(parse(&prod).err(), Some(BadSetting("MAIL_MODE")));
        let mut invite = base();
        invite.insert("TURNSTILE_SECRET", secret);
        invite.insert("SIGNUP_DAILY_CAP", "200".to_owned());
        let s = parse(&invite).unwrap();
        assert!(s.open_signup.is_none());
        assert_eq!(s.accounts().open_signup_daily_cap, 0);
    }

    #[test]
    fn every_missing_or_malformed_setting_is_named() {
        for (name, bad) in [
            ("KOFRA_ENV", Some("prod")),
            ("CONSOLE_ORIGIN", Some("http://console.example.com")),
            ("CONSOLE_ORIGIN", Some("https://console.example.com/path")),
            ("CONSOLE_ORIGIN", Some("https://console.example.com/?x")),
            ("CONSOLE_ORIGIN", Some("not a url")),
            ("CONSOLE_ORIGIN", Some("https://console.example.com/app/..")),
            (
                "CONSOLE_ORIGIN",
                Some(&format!("https://{}", at("user", "console.example.com"))),
            ),
            (
                "CONSOLE_ORIGIN",
                Some(&format!("https://{}", at("user:pw", "console.example.com"))),
            ),
            ("CONSOLE_ORIGIN", Some("https://console.example.com?x")),
            ("CONSOLE_ORIGIN", Some("https://console.example.com#x")),
            ("CONSOLE_ORIGIN", Some("https://console.example.com\\x")),
            (
                "S3_ENDPOINT",
                Some(&format!("https://{}", at("user", "s3.example.com"))),
            ),
            ("S3_ENDPOINT", Some("https://s3.example.com/bucket")),
            ("S3_ENDPOINT", None),
            ("SIGNUP_MODE", Some("public")),
            ("SIGNUP_MODE", None),
            ("MAIL_MODE", Some("smtp")),
            ("MAIL_FROM", Some("Kofra <noreply>")),
            ("MAIL_FROM", Some("noreply@example.com\r\n")),
            ("MAIL_FROM_NAME", Some("Kofra\r\nBcc: x")),
            ("ACCOUNT_SECRET_KEY", Some("abc")),
            ("ASSERTION_KEY", Some(&"00".repeat(32))),
            ("CURSOR_KEY", Some(&"zz".repeat(32))),
            ("CURSOR_KEY", Some(&"22".repeat(32))),
            ("CURSOR_KEY", Some(&"11".repeat(32))),
            ("ASSERTION_KEY", Some(&"11".repeat(32))),
            ("BREACH_CHECK", Some("off")),
        ] {
            let mut m = base();
            match bad {
                Some(v) => m.insert(name, v.to_owned()),
                None => m.remove(name),
            };
            assert_eq!(parse(&m).err(), Some(BadSetting(name)), "{name} = {bad:?}");
        }
    }

    #[test]
    fn test_only_mail_modes_never_reach_production() {
        for (env, mode, ok) in [
            ("production", "outbox", false),
            ("production", "log", true),
            ("staging", "outbox", true),
            ("staging", "capture", false),
            ("local", "capture", true),
        ] {
            let mut m = base();
            m.insert("KOFRA_ENV", env.into());
            if env == "production" {
                m.insert("STORAGE_PLANE", "mgmt".into());
                m.insert(
                    "STORAGE_MGMT_TOKEN",
                    "storage-token-for-tests-0123456789".into(),
                );
                m.insert(
                    "STORAGE_MGMT_TOKEN_CONFIRMED",
                    "confirmed-token-for-tests-9876543210".into(),
                );
            }
            m.insert("MAIL_MODE", mode.into());
            m.insert("MAIL_CAPTURE_URL", "http://127.0.0.1:4180/mail".into());
            assert_eq!(parse(&m).is_ok(), ok, "{env} {mode}");
        }
        let mut prod_stub = base();
        prod_stub.insert("KOFRA_ENV", "production".into());
        assert_eq!(
            parse(&prod_stub).err(),
            Some(BadSetting("STORAGE_PLANE")),
            "production must not default to stub storage"
        );
        prod_stub.insert("STORAGE_PLANE", "stub".into());
        assert_eq!(
            parse(&prod_stub).err(),
            Some(BadSetting("STORAGE_PLANE")),
            "production must refuse explicit stub storage"
        );
        for url in [
            "https://mail.example.net/in",
            &format!("http://127.0.0.1:4180{}collector.example/mail", '@'),
            "http://user:pw@127.0.0.1:4180/mail",
            "http://127.0.0.1.example/mail",
            "http://10.0.0.1:4180/mail",
        ] {
            let mut m = base();
            m.insert("KOFRA_ENV", "local".into());
            m.insert("MAIL_MODE", "capture".into());
            m.insert("MAIL_CAPTURE_URL", url.into());
            assert_eq!(
                parse(&m).err(),
                Some(BadSetting("MAIL_CAPTURE_URL")),
                "{url}"
            );
        }
        for url in [
            "http://127.0.0.1:4180/mail",
            "http://localhost:9/x",
            "http://[::1]:8080/",
            "http://127.0.0.1/mail",
            "http://127.0.0.1:80/mail",
        ] {
            let mut m = base();
            m.insert("KOFRA_ENV", "local".into());
            m.insert("MAIL_MODE", "capture".into());
            m.insert("MAIL_CAPTURE_URL", url.into());
            assert!(parse(&m).is_ok(), "{url}");
        }
        let mut m = base();
        m.insert("KOFRA_ENV", "production".into());
        m.insert("MAIL_ALLOW", "owner@example.com".into());
        m.insert("MAIL_OTHERS", "outbox".into());
        assert_eq!(parse(&m).err(), Some(BadSetting("MAIL_OTHERS")));
    }

    #[test]
    fn origins_are_kept_in_the_form_browsers_send() {
        for (given, kept) in [
            ("https://console.example.com", "https://console.example.com"),
            (
                "https://console.example.com/",
                "https://console.example.com",
            ),
            (
                "https://console.example.com:443",
                "https://console.example.com",
            ),
            (
                "https://Console.Example.com:8443",
                "https://console.example.com:8443",
            ),
        ] {
            let mut m = base();
            m.insert("CONSOLE_ORIGIN", given.into());
            let s = parse(&m).unwrap();
            assert_eq!(s.console_origin, kept, "{given}");
        }
        let mut m = base();
        m.insert("CONSOLE_ORIGIN", "https://console.example.com:443".into());
        assert_eq!(parse(&m).unwrap().accounts().rp_id, "console.example.com");
    }

    #[test]
    fn subkeys_differ_by_purpose_and_by_secret() {
        let s = parse(&base()).unwrap();
        assert_ne!(s.subkey(b"a"), s.subkey(b"b"));
        let mut m = base();
        m.insert("ACCOUNT_SECRET_KEY", "44".repeat(32));
        assert_ne!(parse(&m).unwrap().subkey(b"a"), s.subkey(b"a"));
        assert_ne!(s.subkey(b"a"), s.account_secret);
        assert_ne!(s.subkey(crate::THROTTLE_KEY), s.subkey(crate::MAIL_TAG_KEY));
        let throttle: String = s
            .subkey(crate::THROTTLE_KEY)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        assert_eq!(
            throttle,
            "d01420fb35b709f49a53536dbd3f08603d2251cfd178f1c06a59ff57a3663518"
        );
    }

    #[test]
    fn the_allow_list_picks_the_mode_per_recipient() {
        let mut m = base();
        m.insert(
            "MAIL_ALLOW",
            format!("{}, @team.example.org", at("Owner", "Example.com")),
        );
        m.insert("MAIL_OTHERS", "outbox".into());
        let s = parse(&m).unwrap();
        assert_eq!(s.mail.mode_for("owner@example.com"), &MailMode::Send);
        assert_eq!(s.mail.mode_for(" OWNER@example.com"), &MailMode::Send);
        assert_eq!(
            s.mail.mode_for(&at("a", "team.example.org")),
            &MailMode::Send
        );
        assert_eq!(
            s.mail.mode_for(&at("a", "sub.team.example.org")),
            &MailMode::Outbox
        );
        assert_eq!(s.mail.mode_for("someone@example.com"), &MailMode::Outbox);
        let s = parse(&base()).unwrap();
        assert_eq!(s.mail.mode_for("anyone@example.net"), &MailMode::Send);
        assert!(s.mail.sends());
        for (mode, others, sends) in [
            ("log", "send", true),
            ("send", "log", true),
            ("log", "outbox", false),
        ] {
            let mut m = base();
            m.insert("MAIL_MODE", mode.into());
            m.insert("MAIL_ALLOW", "@example.org".into());
            m.insert("MAIL_OTHERS", others.into());
            assert_eq!(parse(&m).unwrap().mail.sends(), sends, "{mode} {others}");
        }
    }
}
