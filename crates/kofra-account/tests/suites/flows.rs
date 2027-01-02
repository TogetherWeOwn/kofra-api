use kofra_account::{
    Accounts, Config, SignupMode, crypto,
    handler::Request,
    memory::StubTenancy,
    model::{
        ChallengePurpose, ChallengeRecord, EventKind, FactorAdded, FactorCode, InviteRecord,
        PasskeyRecord, Purpose, SecurityEvent, SessionRecord, WorkspaceState,
    },
    ports::{InsertPasskey, NOTICE_MAX_RETRY_MS, NOTICE_RETRY_MS, StepUp, Store, Throttle},
    recovery,
    service::ProvisioningRetries,
    totp,
};
use serde_json::{Value, json};

const T0: u64 = 1_763_546_400_000;
const PW: &str = "correct horse battery staple";
const MINUTE: u64 = 60_000;
const DAY_MS: u64 = 24 * 60 * MINUTE;

struct Harness {
    acc: Accounts<TestPorts>,
    open: bool,
}

struct Answer {
    status: u16,
    body: Value,
    headers: Vec<(String, String)>,
}

impl Answer {
    fn code(&self) -> &str {
        self.body["code"].as_str().unwrap_or_default()
    }
    fn token(&self) -> String {
        self.body["session"]["token"].as_str().unwrap().to_owned()
    }
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(n, _)| n.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }
}

fn with_challenge(open: bool, path: &str, mut body: Value) -> Value {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(0);
    if open
        && path == "signup"
        && let Some(map) = body.as_object_mut()
        && map.get("invite").is_none_or(Value::is_null)
    {
        match map.get("turnstile") {
            None => {
                let n = NEXT.fetch_add(1, Ordering::Relaxed);
                map.insert("turnstile".to_owned(), json!(format!("pass-{n}")));
            }
            Some(Value::Null) => {
                map.remove("turnstile");
            }
            Some(_) => {}
        }
    }
    body
}

fn addr(local: &str) -> String {
    format!("{local}{}example.com", '@')
}

impl Harness {
    fn new(mode: SignupMode) -> Self {
        Self::with_cap(mode, 1_000)
    }

    fn with_cap(mode: SignupMode, open_signup_daily_cap: u32) -> Self {
        let mut config = Config::new("https://console.example.com");
        config.signup = mode;
        config.open_signup_daily_cap = open_signup_daily_cap;
        Self {
            acc: Accounts::new(TestPorts::new(T0), &[42; 32], config),
            open: mode == SignupMode::Open,
        }
    }

    fn ports(&self) -> &TestPorts {
        self.acc.ports()
    }

    fn stored_session(&self, token: &str) -> SessionRecord {
        pollster::block_on(
            self.ports()
                .store
                .session_by_hash(&crypto::token_hash(token)),
        )
        .unwrap()
        .unwrap()
    }

    fn advance(&self, ms: u64) {
        self.ports().env.advance(ms);
    }

    fn send(
        &self,
        method: &str,
        path: &str,
        session: Option<&str>,
        body: Option<Value>,
        console: bool,
    ) -> Answer {
        self.send_with(&[], method, path, session, body, console)
    }

    fn send_with(
        &self,
        extra: &[(&str, &str)],
        method: &str,
        path: &str,
        session: Option<&str>,
        body: Option<Value>,
        console: bool,
    ) -> Answer {
        let mut headers = vec![
            ("Kofra-Client-IP".to_owned(), "203.0.113.9".to_owned()),
            ("Kofra-Client-Country".to_owned(), "us".to_owned()),
            (
                "Kofra-User-Agent".to_owned(),
                "Mozilla/5.0 Firefox/140.0".to_owned(),
            ),
        ];
        if let Some(s) = session {
            headers.push(("Kofra-Session".to_owned(), s.to_owned()));
        }
        headers.extend(
            extra
                .iter()
                .map(|(n, v)| ((*n).to_owned(), (*v).to_owned())),
        );
        let req = Request {
            method: method.to_owned(),
            path: format!("/account/v1/{path}"),
            headers,
            body: body
                .map(|b| with_challenge(self.open, path, b))
                .map(|b| serde_json::to_vec(&b).unwrap())
                .unwrap_or_default(),
            from_console: console,
        };
        let res = pollster::block_on(handle(&self.acc, &req));
        self.finish_notices();
        let body = if res.body.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&res.body).unwrap()
        };
        Answer {
            status: res.status,
            body,
            headers: res.headers,
        }
    }

    fn send_from(&self, ip: &str, method: &str, path: &str, body: Option<Value>) -> Answer {
        let req = Request {
            method: method.to_owned(),
            path: format!("/account/v1/{path}"),
            headers: vec![("Kofra-Client-IP".to_owned(), ip.to_owned())],
            body: body
                .map(|b| with_challenge(self.open, path, b))
                .map(|b| serde_json::to_vec(&b).unwrap())
                .unwrap_or_default(),
            from_console: true,
        };
        let res = pollster::block_on(handle(&self.acc, &req));
        Answer {
            status: res.status,
            body: serde_json::from_slice(&res.body).unwrap_or(Value::Null),
            headers: res.headers,
        }
    }

    fn call(&self, method: &str, path: &str, session: Option<&str>, body: Option<Value>) -> Answer {
        self.send(method, path, session, body, true)
    }

    /// Sends a workspace creation form. `keys` are its `Idempotency-Key` headers.
    fn create_workspace(&self, session: &str, keys: &[&str], name: &str) -> Answer {
        let extra: Vec<_> = keys.iter().map(|k| ("Idempotency-Key", *k)).collect();
        let body = json!({"name": name});
        self.send_with(
            &extra,
            "POST",
            "workspaces",
            Some(session),
            Some(body),
            true,
        )
    }

    /// The work after a response: accepted mails finish their notices. Answers
    /// whether the store took it.
    fn finish_notices(&self) -> bool {
        let accepted = self.ports().mailer.accepted.take();
        let store = &self.ports().store;
        let finish = |id: &String| pollster::block_on(store.finish_notice(id)).is_ok();
        accepted.iter().all(finish)
    }

    /// The cron, which answers how many notices it claimed.
    fn cron(&self) -> usize {
        let claimed = pollster::block_on(async {
            self.acc.send_removal_notices(None).await.unwrap()
                + self.acc.send_event_notices(None).await.unwrap()
        });
        assert!(self.finish_notices());
        claimed
    }

    fn invite(&self, email: &str) -> String {
        let prefix = if kofra_account::email::is_fixture(email) {
            kofra_account::email::SMOKE_INVITE_PREFIX
        } else {
            kofra_account::email::CONFIRMING_INVITE_PREFIX
        };
        self.invite_with_id(email, &format!("{prefix}{email}"))
    }

    fn invite_with_id(&self, email: &str, id: &str) -> String {
        let seed = id
            .bytes()
            .fold(7u8, |a, b| a.wrapping_mul(31).wrapping_add(b));
        let (token, hash) = crypto::new_token([seed; 32]);
        self.ports().store.add_invite(InviteRecord {
            id: id.to_owned(),
            token_hash: hash,
            email_key: email.to_ascii_lowercase(),
            created_at: T0,
            expires_at: T0 + 7 * 24 * 60 * MINUTE,
            used_at: None,
        });
        token
    }

    fn mailed_token(&self, to: &str) -> String {
        let m = self.ports().mailer.last_to(to).expect("a message");
        let i = m.text.find("token=").expect("a link") + 6;
        m.text[i..].split_whitespace().next().unwrap().to_owned()
    }

    fn signed_up(&self, local: &str) -> String {
        let email = addr(local);
        let inv = self.invite(&email);
        let a = self.call(
            "POST",
            "signup",
            None,
            Some(json!({"invite": inv, "email": email, "name": "Ada Example", "password": PW})),
        );
        assert_eq!(a.status, 202, "{}", a.body);
        self.login(&email)
    }

    fn signed_up_by_link(&self, local: &str) -> String {
        let email = addr(local);
        let a = self.call(
            "POST",
            "signup",
            None,
            Some(json!({"email": email, "name": "Ada Example", "password": PW})),
        );
        assert_eq!(a.status, 202, "{}", a.body);
        let t = self.mailed_token(&email);
        let v = self.call(
            "POST",
            "email/verify",
            None,
            Some(json!({"token": t, "password": PW})),
        );
        assert_eq!(v.status, 200, "{}", v.body);
        assert_eq!(v.body, json!({"state": "verified", "what": "address"}));
        self.login(&email)
    }

    fn login_second(&self, code: &str) -> String {
        let p = self.call(
            "POST",
            "login/password",
            None,
            Some(json!({"email": addr("ada"), "password": PW})),
        );
        let r = self.call(
            "POST",
            "login/recovery",
            Some(&p.token()),
            Some(json!({"code": code})),
        );
        assert_eq!(r.status, 200, "{}", r.body);
        r.token()
    }

    fn login(&self, email: &str) -> String {
        let l = self.call(
            "POST",
            "login/password",
            None,
            Some(json!({"email": email, "password": PW})),
        );
        assert_eq!(l.status, 200, "{}", l.body);
        l.token()
    }

    fn totp_code(&self, secret_b32: &str, offset_steps: i64) -> String {
        let secret = base32_decode(secret_b32);
        let s = totp::step(self.ports().env.now.get());
        let s = (s as i64 + offset_steps) as u64;
        format!("{:06}", totp::hotp(&secret, s, 6))
    }

    fn enable_totp(&self, session: &str) -> (String, Vec<String>) {
        let b = self.call("POST", "totp/begin", Some(session), None);
        assert_eq!(b.status, 200, "{}", b.body);
        let secret = b.body["secret"].as_str().unwrap().to_owned();
        let code = self.totp_code(&secret, 0);
        let c = self.call(
            "POST",
            "totp/confirm",
            Some(session),
            Some(json!({"code": code, "password": PW})),
        );
        assert_eq!(c.status, 200, "{}", c.body);
        let codes = c.body["recovery_codes"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap().to_owned())
            .collect();
        (secret, codes)
    }
}

fn base32_decode(s: &str) -> Vec<u8> {
    const A: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";
    let mut out = Vec::new();
    let (mut buf, mut bits) = (0u32, 0u32);
    for c in s.bytes() {
        let v = A.iter().position(|&x| x == c).unwrap() as u32;
        buf = (buf << 5) | v;
        bits += 5;
        if bits >= 8 {
            bits -= 8;
            out.push((buf >> bits) as u8);
        }
    }
    out
}

#[test]
fn only_the_console_binding_reaches_the_interface() {
    let h = Harness::new(SignupMode::Open);
    let a = h.send(
        "POST",
        "login/password",
        None,
        Some(json!({"email": addr("x"), "password": PW})),
        false,
    );
    assert_eq!(a.status, 404);
    assert_eq!(a.code(), "not_found");
}

#[test]
fn closed_sign_up_refuses() {
    let h = Harness::new(SignupMode::Closed);
    let a = h.call(
        "POST",
        "signup",
        None,
        Some(json!({"email": addr("a"), "name": "A", "password": PW})),
    );
    assert_eq!((a.status, a.code()), (403, "signup_closed"));
}

#[test]
fn invite_sign_up_needs_a_matching_unused_invite() {
    let h = Harness::new(SignupMode::Invite);
    let email = addr("ada");
    let none = h.call(
        "POST",
        "signup",
        None,
        Some(json!({"email": email, "name": "Ada", "password": PW})),
    );
    assert_eq!(none.code(), "invite_invalid");
    let inv = h.invite(&email);
    let other = h.call(
        "POST",
        "signup",
        None,
        Some(json!({"invite": inv, "email": addr("eve"), "name": "Eve", "password": PW})),
    );
    assert_eq!(other.code(), "invite_invalid");
    let ok = h.call(
        "POST",
        "signup",
        None,
        Some(json!({"invite": inv, "email": email, "name": "Ada", "password": PW})),
    );
    assert_eq!(ok.status, 202);
    assert_eq!(ok.body, json!({"state": "verify_email"}));
    assert!(h.ports().mailer.last_to(&email).is_none());
    let session = h.login(&email);
    let me = h.call("POST", "session/resolve", Some(&session), None);
    assert_eq!(me.status, 200, "{}", me.body);
    assert_eq!(me.body["needs"], json!("workspace"), "{}", me.body);
}

fn signup_interrupted_after_save(
    email: &str,
    make_invite: impl Fn(&Harness) -> String,
) -> (Harness, String) {
    (0..)
        .find_map(|step| {
            let h = Harness::new(SignupMode::Invite);
            let invite = make_invite(&h);
            let form = json!({"invite": invite, "email": email, "name": "Ada", "password": PW});
            h.ports().store.set_outage_after(Some(step));
            let first = h.call("POST", "signup", None, Some(form));
            h.ports().store.set_outage_after(None);
            assert_eq!(first.status, 503, "step {step}");
            assert_eq!(first.code(), "service_unavailable", "step {step}");
            let user = pollster::block_on(h.ports().store.user_by_email(email)).unwrap();
            user.is_some().then_some((h, invite))
        })
        .unwrap()
}

#[test]
fn legacy_invite_retry_recovers_after_save() {
    let email = addr("ada");
    let (h, invite) =
        signup_interrupted_after_save(&email, |h| h.invite_with_id(&email, "inv_legacy"));
    let store = &h.ports().store;
    let user = || {
        pollster::block_on(store.user_by_email(&email))
            .unwrap()
            .unwrap()
    };
    let saved = user();
    assert!(saved.email_verified_at.is_none());
    assert!(h.ports().mailer.last_to(&email).is_none());
    let repeat = |name: &str, password: &str| {
        let form = json!({"invite": invite, "email": email, "name": name, "password": password});
        let answer = h.call("POST", "signup", None, Some(form));
        assert_eq!(
            (answer.status, answer.body),
            (202, json!({"state": "verify_email"}))
        );
        h.ports().mailer.last_to(&email).unwrap()
    };
    let mail = repeat("Ada", PW);
    let login = h.call(
        "POST",
        "login/password",
        None,
        Some(json!({"email": email, "password": PW})),
    );
    assert_eq!((login.status, login.code()), (401, "invalid_credentials"));
    assert_eq!(mail.subject, "Confirm your email address");
    let token = h.mailed_token(&email);
    let other = "another long pass phrase";
    assert_eq!(repeat("Eve", other).subject, "Confirm your email address");
    let second = h.mailed_token(&email);
    assert_ne!(token, second);
    assert_eq!(user(), saved);
    let verify = |token: &str, password: &str| {
        let body = json!({"token": token, "password": password});
        h.call("POST", "email/verify", None, Some(body))
    };
    assert_eq!(verify(&token, other).code(), "invalid_credentials");
    assert_eq!(verify(&token, PW).status, 200);
    assert_eq!(verify(&token, PW).code(), "token_invalid");
    assert_eq!(verify(&second, PW).code(), "token_invalid");
    h.login(&email);
    assert_eq!(
        repeat("Ada", PW).subject,
        "You already have a Kofra account"
    );
}

#[test]
fn legacy_invite_retries_share_the_duplicate_mail_limit() {
    let h = Harness::new(SignupMode::Invite);
    let email = addr("ada");
    let invite = h.invite_with_id(&email, "inv_legacy");
    let signup = |token: &str| {
        let body = json!({"invite": token, "email": email, "name": "Ada", "password": PW});
        let a = h.call("POST", "signup", None, Some(body));
        assert_eq!((a.status, a.body), (202, json!({"state": "verify_email"})));
        h.ports().mailer.sent.borrow().len()
    };
    assert_eq!(signup(&invite), 1);
    assert_eq!(signup(&h.invite_with_id(&email, "inv_unused")), 2);
    let notice = h.ports().mailer.last_to(&email).unwrap();
    assert_eq!(notice.subject, "You already have a Kofra account");
    assert_eq!([1, 2, 3].map(|_| signup(&invite)), [3, 4, 4]);
    let recovery = h.ports().mailer.last_to(&email).unwrap();
    assert_eq!(recovery.subject, "Confirm your email address");
    h.advance(60 * MINUTE);
    assert_eq!(signup(&invite), 5);
}

#[test]
fn a_revoked_legacy_invite_cannot_create_an_account() {
    let h = Harness::new(SignupMode::Invite);
    let email = addr("ada");
    let (invite, token_hash) = crypto::new_token([8; 32]);
    let store = &h.ports().store;
    store.add_invite(InviteRecord {
        id: "inv_revoked".into(),
        token_hash,
        email_key: email.clone(),
        created_at: T0,
        expires_at: T0 + DAY_MS,
        used_at: Some(T0),
    });
    let body = json!({"invite": invite, "email": email, "name": "Ada", "password": PW});
    let a = h.call("POST", "signup", None, Some(body));
    assert_eq!((a.status, a.code()), (403, "invite_invalid"));
    assert!(
        pollster::block_on(store.user_by_email(&email))
            .unwrap()
            .is_none()
    );
    assert!(h.ports().mailer.sent.borrow().is_empty());
}

#[test]
fn a_repeated_invite_sign_up_leads_to_the_account_it_made() {
    let (email, moved) = (addr("ada"), addr("ada.new"));
    let user = |h: &Harness| pollster::block_on(h.ports().store.user_by_email(&email)).unwrap();
    let (h, invite) = signup_interrupted_after_save(&email, |h| h.invite(&email));
    let repeat = |password: &str| {
        let form = json!({"invite": invite, "email": email, "name": "Eve", "password": password});
        h.call("POST", "signup", None, Some(form))
    };
    let saved = user(&h);

    let again = repeat(PW);
    assert_eq!(
        (again.status, again.body),
        (202, json!({"state": "verify_email"}))
    );
    let mail = h.ports().mailer.last_to(&email).unwrap();
    assert_eq!(mail.subject, "You already have a Kofra account");
    assert_eq!(repeat("another long pass phrase").status, 202);
    assert_eq!(user(&h), saved, "a repeat changes nothing");

    let session = h.login(&email);
    let body = Some(json!({"email": moved}));
    h.call("POST", "email/change", Some(&session), body);
    let link = Some(json!({"token": h.mailed_token(&moved)}));
    assert_eq!(h.call("POST", "email/verify", None, link).status, 200);
    assert_eq!(repeat(PW).code(), "invite_invalid", "no second account");
}

#[test]
fn a_used_invite_still_expires() {
    let h = Harness::new(SignupMode::Invite);
    let email = addr("ada");
    let form = json!({"invite": h.invite(&email), "email": email, "name": "Ada", "password": PW});
    let first = h.call("POST", "signup", None, Some(form.clone()));
    assert_eq!(first.status, 202);
    h.advance(7 * 24 * 60 * MINUTE);
    let late = h.call("POST", "signup", None, Some(form));
    assert_eq!(late.code(), "invite_invalid");
}

#[test]
fn an_invite_from_before_confirming_invites_still_needs_the_mailed_link() {
    let h = Harness::new(SignupMode::Invite);
    let email = addr("ada");
    let legacy = h.invite_with_id(&email, "inv_0123456789abcdef0123456789abcdef");
    let ok = h.call(
        "POST",
        "signup",
        None,
        Some(json!({"invite": legacy, "email": email, "name": "Ada", "password": PW})),
    );
    assert_eq!(ok.status, 202);
    let mail = h.ports().mailer.last_to(&email).unwrap();
    assert_eq!(mail.subject, "Confirm your email address");
    let l = h.call(
        "POST",
        "login/password",
        None,
        Some(json!({"email": email, "password": PW})),
    );
    assert_eq!((l.status, l.code()), (401, "invalid_credentials"));
}

#[test]
fn open_sign_up_without_an_invite_needs_a_fresh_passed_challenge() {
    let h = Harness::new(SignupMode::Open);
    let body = |local: &str, turnstile: Value| {
        Some(json!({"email": addr(local), "name": "Ada", "password": PW, "turnstile": turnstile}))
    };
    let none = h.call("POST", "signup", None, body("a", Value::Null));
    assert_eq!((none.status, none.code()), (400, "captcha_failed"));
    let failed = h.call("POST", "signup", None, body("a", json!("fail-1")));
    assert_eq!((failed.status, failed.code()), (400, "captcha_failed"));
    let long = h.call("POST", "signup", None, body("a", json!(format!("pass-{}", "x".repeat(2048)))));
    assert_eq!(long.code(), "captcha_failed", "an oversized token is not passed on");
    assert!(h.ports().mailer.last_to(&addr("a")).is_none(), "no account, no mail");
    let ok = h.call("POST", "signup", None, body("a", json!("pass-open-1")));
    assert_eq!(ok.status, 202);
    let seen = h.ports().captcha.seen.borrow().last().cloned().unwrap();
    assert_eq!(seen, ("pass-open-1".to_owned(), Some("203.0.113.9".to_owned())));
    let reused = h.call("POST", "signup", None, body("b", json!("pass-open-1")));
    assert_eq!(reused.code(), "captcha_failed", "a token passes once");
    h.ports().captcha.replay.set(true);
    let first = h.call("POST", "signup", None, body("c", json!("pass-open-2")));
    assert_eq!(first.status, 202);
    let again = h.call("POST", "signup", None, body("d", json!("pass-open-2")));
    assert_eq!(again.code(), "captcha_failed", "a replayed token is claimed once");
    let now = h.ports().env.now.get();
    h.advance(60 * MINUTE - now % (60 * MINUTE) - 1_000);
    let before = h.call("POST", "signup", None, body("e", json!("pass-edge")));
    assert_eq!(before.status, 202);
    h.advance(3_000);
    let after = h.call("POST", "signup", None, body("f", json!("pass-edge")));
    assert_eq!(after.code(), "captcha_failed", "the claim holds across the boundary");
    let now = h.ports().env.now.get();
    let into = now % (60 * MINUTE);
    h.advance((90 * MINUTE - 1_000 - into) % (60 * MINUTE));
    let before = h.call("POST", "signup", None, body("g", json!("pass-half")));
    assert_eq!(before.status, 202);
    h.advance(3_000);
    let after = h.call("POST", "signup", None, body("h", json!("pass-half")));
    assert_eq!(after.code(), "captcha_failed", "the claim holds across the half hour");
    h.ports().captcha.replay.set(false);
    h.ports().captcha.fail.set(true);
    let down = h.call("POST", "signup", None, body("b", json!("pass-open-3")));
    assert_eq!(down.status, 503, "no check, no sign-up");
}

#[test]
fn open_sign_up_checks_a_sent_invite_and_fixtures_still_need_one() {
    let h = Harness::new(SignupMode::Open);
    let bogus = h.call(
        "POST",
        "signup",
        None,
        Some(json!({"invite": "x".repeat(43), "email": addr("eve"), "name": "Eve", "password": PW})),
    );
    assert_eq!(bogus.code(), "invite_invalid");
    let email = addr("ada");
    let inv = h.invite(&email);
    let before = h.ports().captcha.seen.borrow().len();
    let ok = h.call(
        "POST",
        "signup",
        None,
        Some(json!({"invite": inv, "email": email, "name": "Ada", "password": PW})),
    );
    assert_eq!(ok.status, 202);
    assert_eq!(h.ports().captcha.seen.borrow().len(), before);
    let fixture = format!("smoke-1{}{}", '@', kofra_account::email::FIXTURE_DOMAIN);
    let marked = h.call(
        "POST",
        "signup",
        None,
        Some(json!({"email": fixture, "name": "Smoke", "password": PW, "turnstile": "pass-fixture"})),
    );
    assert_eq!(marked.code(), "invite_invalid");
}

#[test]
fn open_sign_up_stops_at_the_daily_cap() {
    let h = Harness::with_cap(SignupMode::Open, 2);
    let signup = |local: &str| {
        h.call(
            "POST",
            "signup",
            None,
            Some(json!({"email": addr(local), "name": "N", "password": PW})),
        )
    };
    assert_eq!(signup("a").status, 202);
    assert_eq!(signup("b").status, 202);
    let checks = h.ports().captcha.seen.borrow().len();
    h.ports().captcha.fail.set(true);
    let third = signup("c");
    assert_eq!((third.status, third.code()), (429, "rate_limited"));
    let day = 24 * 60 * MINUTE;
    let wait = ((day - T0 % day) / 1000).to_string();
    assert_eq!(third.header("Retry-After"), Some(wait.as_str()));
    assert_eq!(h.ports().captcha.seen.borrow().len(), checks);
    let email = addr("invited");
    let invite = h.invite(&email);
    let invited = h.call(
        "POST",
        "signup",
        None,
        Some(json!({"invite": invite, "email": email, "name": "N", "password": PW})),
    );
    assert_eq!(invited.status, 202, "invites have their own admission path");
    h.ports().captcha.fail.set(false);
    h.advance(day - T0 % day);
    assert_eq!(signup("d").status, 202, "a new day, a new allowance");
    let closed = Harness::with_cap(SignupMode::Open, 0);
    let none = closed.call(
        "POST",
        "signup",
        None,
        Some(json!({"email": addr("a"), "name": "N", "password": PW})),
    );
    assert_eq!(none.code(), "rate_limited", "a cap of 0 opens nothing");
}

#[test]
fn a_refused_open_sign_up_leaves_its_place_and_a_full_day_checks_nothing() {
    let h = Harness::with_cap(SignupMode::Open, 1);
    let breached = "a password from a known breach";
    h.ports().breach.list.borrow_mut().push(breached.to_owned());
    let signup = |local: &str, password: &str| {
        h.call(
            "POST",
            "signup",
            None,
            Some(json!({"email": addr(local), "name": "N", "password": password})),
        )
    };
    let refused = signup("a", breached);
    assert_eq!((refused.status, refused.code()), (422, "breached_password"));
    assert_eq!(signup("b", PW).status, 202, "the last place was still free");
    let checks = h.ports().captcha.seen.borrow().len();
    let full = signup("c", breached);
    assert_eq!((full.status, full.code()), (429, "rate_limited"));
    assert_eq!(h.ports().captcha.seen.borrow().len(), checks);
}

#[test]
fn overlapping_open_sign_ups_share_the_last_places() {
    use std::{
        future::Future,
        pin::pin,
        task::{Context, Poll, Waker},
    };
    let h = Harness::with_cap(SignupMode::Open, 2);
    let requests = ["a", "b", "c", "d"].map(|local| Request {
        method: "POST".to_owned(),
        path: "/account/v1/signup".to_owned(),
        headers: vec![("Kofra-Client-IP".to_owned(), "203.0.113.9".to_owned())],
        body: serde_json::to_vec(&with_challenge(
            true,
            "signup",
            json!({"email": addr(local), "name": "N", "password": PW}),
        ))
        .unwrap(),
        from_console: true,
    });
    let [a, b, c, d] = &requests;
    let mut a = pin!(handle(&h.acc, a));
    let mut b = pin!(handle(&h.acc, b));
    let mut c = pin!(handle(&h.acc, c));
    let mut d = pin!(handle(&h.acc, d));
    let mut cx = Context::from_waker(Waker::noop());
    h.ports().captcha.hold.set(true);
    for request in [&mut a, &mut b, &mut c, &mut d] {
        assert!(
            request.as_mut().poll(&mut cx).is_pending(),
            "each request finds a free place and waits for its challenge"
        );
    }
    h.ports().captcha.hold.set(false);
    let statuses = [&mut d, &mut c, &mut b, &mut a].map(|request| {
        match request.as_mut().poll(&mut cx) {
            Poll::Ready(response) => response.status,
            Poll::Pending => panic!("nothing else waits"),
        }
    });
    assert_eq!(statuses, [202, 202, 429, 429]);
    let mailed = ["a", "b", "c", "d"].map(|l| h.ports().mailer.last_to(&addr(l)).is_some());
    assert_eq!(mailed, [false, false, true, true], "the refused get no account");
}

#[test]
fn sign_up_does_not_reveal_existing_accounts() {
    let h = Harness::new(SignupMode::Open);
    let email = addr("ada");
    let first = h.call(
        "POST",
        "signup",
        None,
        Some(json!({"email": email, "name": "Ada", "password": PW})),
    );
    let second = h.call("POST", "signup", None, Some(json!({"email": email.to_uppercase(), "name": "Bea", "password": "a different long password"})));
    assert_eq!((first.status, &first.body), (second.status, &second.body));
    let last = h.ports().mailer.last_to(&email).unwrap();
    assert_eq!(last.subject, "You already have a Kofra account");
    h.ports().store.race_next_sign_up.set(true);
    let raced = h.call(
        "POST",
        "signup",
        None,
        Some(json!({"email": addr("bea"), "name": "Bea", "password": PW})),
    );
    assert_eq!(
        (raced.status, &raced.body),
        (first.status, &first.body),
        "an account created in between answers the same"
    );
}

#[test]
fn only_duplicate_invite_sign_ups_use_up_the_already_registered_mails() {
    for (first_id, raced) in [
        (kofra_account::email::CONFIRMING_INVITE_PREFIX, false),
        ("inv_", false),
        (kofra_account::email::CONFIRMING_INVITE_PREFIX, true),
    ] {
        let h = Harness::new(SignupMode::Invite);
        let email = addr("ada");
        let signup = |id: &str| {
            let invite = h.invite_with_id(&email, id);
            let a = h.call(
                "POST",
                "signup",
                None,
                Some(json!({"invite": invite, "email": email, "name": "Ada", "password": PW})),
            );
            assert_eq!((a.status, a.body), (202, json!({"state": "verify_email"})));
        };
        let notices = || {
            let sent = h.ports().mailer.sent.borrow();
            sent.iter()
                .filter(|m| m.to == email && m.subject == "You already have a Kofra account")
                .count()
        };
        h.ports().store.race_next_sign_up.set(raced);
        signup(&format!("{first_id}first"));
        assert_eq!(notices(), 0);
        let sent = [1, 2, 3, 4].map(|n| {
            signup(&format!("inv_conf_again{n}"));
            notices()
        });
        assert_eq!(sent, [1, 2, 3, 3], "first invite {first_id}, raced: {raced}");
        h.advance(60 * MINUTE);
        signup("inv_conf_later");
        assert_eq!(notices(), 4, "a new hour, a new allowance");
    }
}

#[test]
fn an_open_sign_up_shares_its_mail_limit_with_the_duplicates() {
    let h = Harness::new(SignupMode::Open);
    let email = addr("ada");
    let sent = [1, 2, 3, 4].map(|_| {
        let a = h.call(
            "POST",
            "signup",
            None,
            Some(json!({"email": email, "name": "Ada", "password": PW})),
        );
        assert_eq!(a.status, 202);
        h.ports().mailer.sent.borrow().len()
    });
    assert_eq!(sent, [1, 2, 3, 3]);
}

#[test]
fn password_policy_and_breach_list_apply() {
    let h = Harness::new(SignupMode::Open);
    let short = h.call(
        "POST",
        "signup",
        None,
        Some(json!({"email": addr("a1"), "name": "A", "password": "short"})),
    );
    assert_eq!((short.status, short.code()), (422, "weak_password"));
    assert_eq!(short.body["detail"], "Use at least 12 characters.");
    h.ports()
        .breach
        .list
        .borrow_mut()
        .push("password123456".into());
    let breached = h.call(
        "POST",
        "signup",
        None,
        Some(json!({"email": addr("a2"), "name": "A", "password": "password123456"})),
    );
    assert_eq!(breached.code(), "breached_password");
    h.ports().breach.fail.set(true);
    let ok = h.call(
        "POST",
        "signup",
        None,
        Some(json!({"email": addr("a3"), "name": "A", "password": "password123456"})),
    );
    assert_eq!(ok.status, 202);
}

#[test]
fn unknown_fields_and_bad_bodies_are_refused() {
    let h = Harness::new(SignupMode::Open);
    let a = h.call(
        "POST",
        "login/password",
        None,
        Some(json!({"email": addr("a"), "password": PW, "admin": true})),
    );
    assert_eq!((a.status, a.code()), (400, "invalid_request"));
    let b = h.call("POST", "session/resolve", None, Some(json!({"x": 1})));
    assert_eq!(b.code(), "invalid_request");
    let c = h.call("GET", "nope", None, None);
    assert_eq!(c.code(), "not_found");
}

#[test]
fn verification_confirms_once_and_resolve_asks_for_a_workspace() {
    let h = Harness::new(SignupMode::Open);
    let s = h.signed_up_by_link("ada");
    let r = h.call("POST", "session/resolve", Some(&s), None);
    assert_eq!(r.status, 200);
    assert_eq!(r.body["needs"], "workspace");
    assert_eq!(r.body["user"]["email_verified"], true);
    assert_eq!(r.body["session"]["stage"], "full");
    assert_eq!(r.body["session"]["level"], 1);
    assert!(r.body["user"].get("password_hash").is_none());
    assert!(!r.body.to_string().contains("argon2"));
    let csrf = r.body["csrf"].as_str().unwrap().to_owned();
    let r2 = h.call("POST", "session/resolve", Some(&s), None);
    assert_eq!(r2.body["csrf"], csrf.as_str(), "stable per session");
    let reuse = h.call(
        "POST",
        "email/verify",
        None,
        Some(json!({"token": h.mailed_token(&addr("ada"))})),
    );
    assert_eq!((reuse.status, reuse.code()), (400, "token_invalid"));
}

#[test]
fn open_sign_up_holds_unconfirmed_accounts_at_sign_in() {
    let h = Harness::new(SignupMode::Open);
    let known = addr("known");
    h.call(
        "POST",
        "signup",
        None,
        Some(json!({"email": known, "name": "K", "password": PW})),
    );
    let link = h.mailed_token(&known);
    let v = h.call("POST", "email/verify", None, Some(json!({"token": link, "password": PW})));
    assert!(v.status < 300, "{}", v.body);
    let other = "another long password for a stranger";
    for email in [known.clone(), addr("new")] {
        let s = h.call(
            "POST",
            "signup",
            None,
            Some(json!({"email": email, "name": "Eve", "password": other})),
        );
        assert_eq!(s.status, 202);
        let l = h.call(
            "POST",
            "login/password",
            None,
            Some(json!({"email": email, "password": other})),
        );
        assert_eq!((l.status, l.code()), (401, "invalid_credentials"), "{email}");
    }
    let owner = addr("new");
    h.call("POST", "password/forgot", None, Some(json!({"email": owner})));
    let link = h.mailed_token(&owner);
    let r = h.call(
        "POST",
        "password/reset",
        None,
        Some(json!({"token": link, "password": PW})),
    );
    assert!(r.status < 300, "{}", r.body);
    let l = h.call(
        "POST",
        "login/password",
        None,
        Some(json!({"email": owner, "password": PW})),
    );
    assert_eq!(
        l.status, 200,
        "a reset proves the inbox, so it confirms the address: {}",
        l.body
    );
}

#[test]
fn unverified_users_are_held_at_verification() {
    let h = Harness::new(SignupMode::Open);
    let email = addr("ada");
    h.call(
        "POST",
        "signup",
        None,
        Some(json!({"email": email, "name": "Ada", "password": PW})),
    );
    let l = h.call(
        "POST",
        "login/password",
        None,
        Some(json!({"email": email, "password": PW})),
    );
    assert_eq!((l.status, l.code()), (401, "invalid_credentials"));
    let resend = h.call("POST", "email/resend", None, Some(json!({"email": email})));
    assert_eq!(resend.status, 202);
}

#[test]
fn sign_in_errors_are_identical_for_unknown_and_wrong() {
    let h = Harness::new(SignupMode::Invite);
    h.signed_up("ada");
    let wrong = h.call(
        "POST",
        "login/password",
        None,
        Some(json!({"email": addr("ada"), "password": "not the password"})),
    );
    let unknown = h.call(
        "POST",
        "login/password",
        None,
        Some(json!({"email": addr("nobody"), "password": PW})),
    );
    let junk = h.call(
        "POST",
        "login/password",
        None,
        Some(json!({"email": "not an address", "password": PW})),
    );
    assert_eq!(wrong.status, 401);
    assert_eq!(wrong.body, unknown.body);
    assert_eq!(wrong.body, junk.body);
    assert_eq!(wrong.code(), "invalid_credentials");
}

#[test]
fn sign_in_is_throttled_per_address_with_a_wait() {
    let h = Harness::new(SignupMode::Invite);
    h.signed_up("ada");
    for _ in 0..9 {
        let a = h.call(
            "POST",
            "login/password",
            None,
            Some(json!({"email": addr("ada"), "password": "wrong password!"})),
        );
        assert_eq!(a.status, 401);
    }
    let blocked = h.call(
        "POST",
        "login/password",
        None,
        Some(json!({"email": addr("ada"), "password": PW})),
    );
    assert_eq!((blocked.status, blocked.code()), (429, "rate_limited"));
    let wait: u64 = blocked.header("Retry-After").unwrap().parse().unwrap();
    assert!((1..=900).contains(&wait));
    h.advance(15 * MINUTE);
    let ok = h.call(
        "POST",
        "login/password",
        None,
        Some(json!({"email": addr("ada"), "password": PW})),
    );
    assert_eq!(ok.status, 200);
    let now = h.ports().env.now.get();
    for _ in 0..100 {
        let key = format!("login:mail:{}", addr("ada"));
        pollster::block_on(h.ports().throttle.hit(&key, 100, 15 * MINUTE, now)).unwrap();
    }
    let spread = h.send_from(
        "198.51.100.7",
        "POST",
        "login/password",
        Some(json!({"email": addr("ada"), "password": PW})),
    );
    assert_eq!(
        spread.code(),
        "rate_limited",
        "guesses spread over many networks meet a per-address cap"
    );
}

#[test]
fn workspace_creation_provisions_the_tenant_idempotently() {
    let h = Harness::new(SignupMode::Invite);
    let s = h.signed_up("ada");
    let w = h.call(
        "POST",
        "workspaces",
        Some(&s),
        Some(json!({"name": "Ada's workspace"})),
    );
    assert_eq!(w.status, 201, "{}", w.body);
    assert_eq!(w.body["state"], "active");
    assert_eq!(w.body["role"], "owner");
    let id = w.body["id"].as_str().unwrap();
    assert!(kofra_account::codec::is_id(id, "ws"));
    let ws = h.ports().store.all_workspaces();
    assert_eq!(
        ws[0].tenant_id.as_deref(),
        Some(StubTenancy::tenant_id_for(id).as_str())
    );
    let tenants = h.ports().tenancy.tenants.borrow().clone();
    assert_eq!(
        tenants.get(id).map(String::as_str),
        ws[0].tenant_id.as_deref()
    );
    let r = h.call("POST", "session/resolve", Some(&s), None);
    assert_eq!(r.body["needs"], Value::Null);
    assert_eq!(r.body["workspaces"][0]["id"], id);
    let second = h.call("POST", "workspaces", Some(&s), Some(json!({"name": "Two"})));
    let second = second.body["id"].as_str().unwrap();
    assert_ne!(
        id[..13],
        second[..13],
        "workspace IDs made in the same millisecond share no time prefix"
    );
}

#[test]
fn a_failed_provisioning_is_retried_on_resolve_after_ten_seconds() {
    let h = Harness::new(SignupMode::Invite);
    let s = h.signed_up("ada");
    h.ports().tenancy.fail_next.set(1);
    let w = h.call("POST", "workspaces", Some(&s), Some(json!({"name": "W"})));
    assert_eq!(w.body["state"], "setting_up");
    let r = h.call("POST", "session/resolve", Some(&s), None);
    assert_eq!(
        r.body["workspaces"][0]["state"], "setting_up",
        "not before ten seconds"
    );
    h.advance(10_000 - 1);
    let r = h.call("POST", "session/resolve", Some(&s), None);
    assert_eq!(r.body["workspaces"][0]["state"], "setting_up");
    h.advance(1);
    let r = h.call("POST", "session/resolve", Some(&s), None);
    assert_eq!(r.body["workspaces"][0]["state"], "active");
    assert_eq!(
        h.ports().store.all_workspaces()[0].state,
        WorkspaceState::Active
    );
}

#[test]
fn scheduled_provisioning_counts_workspace_outcomes() {
    let h = Harness::new(SignupMode::Invite);
    let session = h.signed_up("ada");
    let tenancy = &h.ports().tenancy;
    tenancy.fail_next.set(2);
    for name in ["First workspace", "Second workspace"] {
        let workspace = h.call(
            "POST",
            "workspaces",
            Some(&session),
            Some(json!({"name": name})),
        );
        assert_eq!(workspace.status, 201);
        assert_eq!(workspace.body["state"], "setting_up");
    }
    let retry = || pollster::block_on(h.acc.retry_provisioning(10)).unwrap();
    assert_eq!(retry(), ProvisioningRetries::default());

    h.advance(MINUTE);
    tenancy.fail_next.set(1);
    assert_eq!(
        retry(),
        ProvisioningRetries {
            active: 1,
            pending: 1,
            closed: 0
        }
    );
    assert_eq!(retry(), ProvisioningRetries::default());

    h.advance(MINUTE);
    tenancy.gone.set(true);
    assert_eq!(
        retry(),
        ProvisioningRetries {
            active: 0,
            pending: 0,
            closed: 1
        }
    );
    assert_eq!(retry(), ProvisioningRetries::default());
}

#[test]
fn a_new_failed_workspace_is_retried_next_tick_behind_ten_stuck_ones() {
    const FIRST_RETRY_MS: u64 = 10_000;
    let h = Harness::new(SignupMode::Open);
    let tenancy = &h.ports().tenancy;
    tenancy.fail_next.set(u32::MAX);
    for i in 0..10 {
        let s = h.signed_up(&format!("stuck{i}"));
        let w = h.call("POST", "workspaces", Some(&s), Some(json!({"name": "W"})));
        assert_eq!(w.body["state"], "setting_up");
    }
    let retry = || pollster::block_on(h.acc.retry_provisioning(10)).unwrap();
    for _ in 0..(24 * 60) {
        h.advance(MINUTE);
        retry();
    }
    h.advance(MINUTE);
    let stuck_tried = tenancy.fail_next.get();
    assert_eq!(
        retry(),
        ProvisioningRetries::default(),
        "after a day each stuck one waits an hour"
    );
    assert_eq!(tenancy.fail_next.get(), stuck_tried);

    let s = h.signed_up("fresh");
    tenancy.fail_next.set(1);
    let w = h.call("POST", "workspaces", Some(&s), Some(json!({"name": "W"})));
    assert_eq!(w.body["state"], "setting_up");
    let new_id = h
        .ports()
        .store
        .all_workspaces()
        .into_iter()
        .max_by_key(|w| w.created_at)
        .map(|w| w.id)
        .expect("new workspace");

    h.advance(FIRST_RETRY_MS - 1);
    assert_eq!(retry(), ProvisioningRetries::default(), "not before it is due");
    h.advance(1);
    assert_eq!(
        retry(),
        ProvisioningRetries {
            active: 1,
            pending: 0,
            closed: 0
        },
        "first retry within {FIRST_RETRY_MS} ms"
    );
    let state = h
        .ports()
        .store
        .all_workspaces()
        .into_iter()
        .find(|w| w.id == new_id)
        .map(|w| w.state);
    assert_eq!(state, Some(WorkspaceState::Active));
}

#[test]
fn a_new_failed_workspace_gets_a_slot_when_more_than_a_batch_is_due() {
    let h = Harness::new(SignupMode::Open);
    let tenancy = &h.ports().tenancy;
    tenancy.fail_next.set(u32::MAX);
    for i in 0..10 {
        let s = h.signed_up(&format!("stuck{i}"));
        let w = h.call("POST", "workspaces", Some(&s), Some(json!({"name": "W"})));
        assert_eq!(w.body["state"], "setting_up");
    }
    h.advance(DAY_MS);
    let s = h.signed_up("fresh");
    let w = h.call("POST", "workspaces", Some(&s), Some(json!({"name": "W"})));
    assert_eq!(w.body["state"], "setting_up");
    let all = h.ports().store.all_workspaces();
    let new_id = all
        .iter()
        .max_by_key(|w| w.created_at)
        .map(|w| w.id.clone())
        .expect("new workspace");
    tenancy.fail_next.set(0);
    h.advance(10_000);
    assert_eq!(
        pollster::block_on(h.acc.retry_provisioning(10)).unwrap(),
        ProvisioningRetries {
            active: 10,
            pending: 0,
            closed: 0
        }
    );
    let all = h.ports().store.all_workspaces();
    let new = all.iter().find(|w| w.id == new_id).expect("new workspace");
    assert_eq!(new.state, WorkspaceState::Active, "the new one got a slot");
    let waiting = all
        .iter()
        .filter(|w| w.state == WorkspaceState::SettingUp)
        .count();
    assert_eq!(waiting, 1, "one of the stuck ones waits for the next tick");
}

#[test]
fn session_refresh_respects_the_longer_provisioning_backoff() {
    let h = Harness::new(SignupMode::Invite);
    let session = h.signed_up("ada");
    h.ports().tenancy.fail_next.set(2);
    let w = h.call("POST", "workspaces", Some(&session), Some(json!({"name": "W"})));
    assert_eq!(w.status, 201);
    assert_eq!(w.body["state"], "setting_up");

    h.advance(4 * MINUTE);
    let resolve = || h.call("POST", "session/resolve", Some(&session), None);
    assert_eq!(resolve().body["workspaces"][0]["state"], "setting_up");
    assert_eq!(h.ports().tenancy.fail_next.get(), 0);

    h.advance(2 * MINUTE - 1);
    assert_eq!(resolve().body["workspaces"][0]["state"], "setting_up");
    h.advance(1);
    assert_eq!(resolve().body["workspaces"][0]["state"], "active");
}

#[test]
fn workspace_ownership_is_capped() {
    let h = Harness::new(SignupMode::Invite);
    let s = h.signed_up("ada");
    for _ in 0..2 {
        assert_eq!(
            h.call("POST", "workspaces", Some(&s), Some(json!({"name": "W"})))
                .status,
            201
        );
    }
    let third = h.call("POST", "workspaces", Some(&s), Some(json!({"name": "W"})));
    assert_eq!(
        (third.status, third.code()),
        (409, "workspace_limit_reached")
    );
}

#[test]
fn credential_changes_need_a_fresh_step() {
    let h = Harness::new(SignupMode::Invite);
    let s = h.signed_up("ada");
    h.advance(11 * MINUTE);
    let b = h.call("POST", "totp/begin", Some(&s), None);
    assert_eq!((b.status, b.code()), (403, "step_required"));
    let bad = h.call(
        "POST",
        "reauth",
        Some(&s),
        Some(json!({"password": "wrong password!"})),
    );
    assert_eq!(bad.code(), "invalid_credentials");
    let ok = h.call("POST", "reauth", Some(&s), Some(json!({"password": PW})));
    assert_eq!(ok.status, 200);
    assert_eq!(h.call("POST", "totp/begin", Some(&s), None).status, 200);
}

#[test]
fn totp_setup_second_step_and_replay_guard() {
    let h = Harness::new(SignupMode::Invite);
    let s = h.signed_up("ada");
    let b = h.call("POST", "totp/begin", Some(&s), None);
    let secret = b.body["secret"].as_str().unwrap().to_owned();
    assert!(
        b.body["uri"]
            .as_str()
            .unwrap()
            .starts_with("otpauth://totp/Kofra%3A")
    );
    let wrong = h.call(
        "POST",
        "totp/confirm",
        Some(&s),
        Some(json!({"code": "000000", "password": PW})),
    );
    if h.totp_code(&secret, 0) != "000000" {
        assert_eq!(wrong.code(), "code_invalid");
    }
    let c = h.call(
        "POST",
        "totp/confirm",
        Some(&s),
        Some(json!({"code": h.totp_code(&secret, 0), "password": PW})),
    );
    assert_eq!(c.status, 200);
    let codes = c.body["recovery_codes"].as_array().unwrap();
    assert_eq!(codes.len(), 10);
    let again = h.call("POST", "totp/begin", Some(&s), None);
    assert_eq!(again.code(), "already_enabled");
    let me = h.call("POST", "session/resolve", Some(&s), None);
    let user_id = me.body["user"]["id"].as_str().unwrap();
    let row = h.ports().store.totp_row(user_id).unwrap();
    assert!(
        !row.sealed
            .windows(20)
            .any(|w| w == base32_decode(&secret).as_slice())
    );

    let l = h.call(
        "POST",
        "login/password",
        None,
        Some(json!({"email": addr("ada"), "password": PW})),
    );
    assert_eq!(l.body["state"], "second_step");
    let half = l.token();
    let r = h.call("POST", "session/resolve", Some(&half), None);
    assert_eq!(r.body["needs"], "second_step");
    assert_eq!(
        h.call("GET", "sessions", Some(&half), None).code(),
        "session_invalid"
    );
    assert_eq!(
        h.call(
            "POST",
            "workspaces",
            Some(&half),
            Some(json!({"name": "W"}))
        )
        .code(),
        "session_invalid"
    );
    let replay = h.call(
        "POST",
        "login/totp",
        Some(&half),
        Some(json!({"code": h.totp_code(&secret, 0)})),
    );
    assert_eq!(replay.code(), "code_invalid");
    h.advance(30_000);
    h.ports().store.race_next_code_use.set(true);
    let raced = h.call(
        "POST",
        "login/totp",
        Some(&half),
        Some(json!({"code": h.totp_code(&secret, 0)})),
    );
    assert_eq!(
        raced.code(),
        "code_invalid",
        "a step another request accepted first is a replay"
    );
    h.advance(30_000);
    let ok = h.call(
        "POST",
        "login/totp",
        Some(&half),
        Some(json!({"code": h.totp_code(&secret, 0)})),
    );
    assert_eq!(ok.status, 200, "{}", ok.body);
    assert_eq!(ok.body["state"], "signed_in");
    let full = ok.token();
    assert_ne!(full, half);
    assert_eq!(
        h.call("POST", "session/resolve", Some(&half), None).code(),
        "session_invalid",
        "the second-step session ends"
    );
    let r = h.call("POST", "session/resolve", Some(&full), None);
    assert_eq!(r.body["session"]["level"], 2);
    assert_eq!(r.body["user"]["totp"], true);
    assert_eq!(r.body["user"]["recovery_codes_left"], 10);
}

#[test]
fn second_step_sessions_expire_after_ten_minutes() {
    let h = Harness::new(SignupMode::Invite);
    let s = h.signed_up("ada");
    let (secret, _) = h.enable_totp(&s);
    let l = h.call(
        "POST",
        "login/password",
        None,
        Some(json!({"email": addr("ada"), "password": PW})),
    );
    let half = l.token();
    h.advance(10 * MINUTE);
    let late = h.call(
        "POST",
        "login/totp",
        Some(&half),
        Some(json!({"code": h.totp_code(&secret, 0)})),
    );
    assert_eq!(late.code(), "session_invalid");
}

#[test]
fn recovery_codes_work_once_and_notify() {
    let h = Harness::new(SignupMode::Invite);
    let s = h.signed_up("ada");
    let (_, codes) = h.enable_totp(&s);
    let l = h.call(
        "POST",
        "login/password",
        None,
        Some(json!({"email": addr("ada"), "password": PW})),
    );
    let half = l.token();
    let code = codes[3].to_uppercase().replace('-', " ");
    let ok = h.call(
        "POST",
        "login/recovery",
        Some(&half),
        Some(json!({"code": code})),
    );
    assert_eq!(ok.status, 200, "{}", ok.body);
    assert!(
        h.ports()
            .mailer
            .last_to(&addr("ada"))
            .unwrap()
            .text
            .contains("9 left")
    );
    let l2 = h.call(
        "POST",
        "login/password",
        None,
        Some(json!({"email": addr("ada"), "password": PW})),
    );
    let again = h.call(
        "POST",
        "login/recovery",
        Some(&l2.token()),
        Some(json!({"code": codes[3]})),
    );
    assert_eq!(again.code(), "code_invalid");
}

#[test]
fn reset_keeps_two_step_and_ends_every_session() {
    let h = Harness::new(SignupMode::Invite);
    let s = h.signed_up("ada");
    let (secret, _) = h.enable_totp(&s);
    let email = addr("ada");
    assert_eq!(
        h.call(
            "POST",
            "password/forgot",
            None,
            Some(json!({"email": email}))
        )
        .status,
        202
    );
    let unknown = h.call(
        "POST",
        "password/forgot",
        None,
        Some(json!({"email": addr("nobody")})),
    );
    assert_eq!((unknown.status, &unknown.body), (202, &json!({})));
    let t = h.mailed_token(&email);
    let check = h.call(
        "POST",
        "password/reset/check",
        None,
        Some(json!({"token": t})),
    );
    assert_eq!(check.body["second_factor"], true);
    let new_pw = "a brand new pass phrase";
    let no_code = h.call(
        "POST",
        "password/reset",
        None,
        Some(json!({"token": t, "password": new_pw})),
    );
    assert_eq!(no_code.code(), "code_invalid");
    h.advance(30_000);
    let ok = h.call(
        "POST",
        "password/reset",
        None,
        Some(json!({"token": t, "password": new_pw, "code": h.totp_code(&secret, 0)})),
    );
    assert_eq!(ok.status, 200, "{}", ok.body);
    assert_eq!(
        h.call("POST", "session/resolve", Some(&s), None).code(),
        "session_invalid"
    );
    assert!(h.ports().store.all_sessions().is_empty());
    let reuse = h.call(
        "POST",
        "password/reset",
        None,
        Some(json!({"token": t, "password": new_pw, "code": "123456"})),
    );
    assert_eq!(reuse.code(), "token_invalid");
    let old = h.call(
        "POST",
        "login/password",
        None,
        Some(json!({"email": email, "password": PW})),
    );
    assert_eq!(old.code(), "invalid_credentials");
    let new = h.call(
        "POST",
        "login/password",
        None,
        Some(json!({"email": email, "password": new_pw})),
    );
    assert_eq!(
        new.body["state"], "second_step",
        "two-step stays on after a reset"
    );
    h.advance(30_000);
    h.ports().store.race_next_session_delete.set(true);
    let raced = h.call(
        "POST",
        "login/totp",
        Some(&new.token()),
        Some(json!({"code": h.totp_code(&secret, 0)})),
    );
    assert_eq!(
        raced.code(),
        "session_invalid",
        "a second step whose session a reset ended meanwhile signs nobody in"
    );
}

#[test]
fn reset_links_expire_after_thirty_minutes() {
    let h = Harness::new(SignupMode::Invite);
    h.signed_up("ada");
    h.call(
        "POST",
        "password/forgot",
        None,
        Some(json!({"email": addr("ada")})),
    );
    let t = h.mailed_token(&addr("ada"));
    h.advance(30 * MINUTE);
    let late = h.call(
        "POST",
        "password/reset/check",
        None,
        Some(json!({"token": t})),
    );
    assert_eq!(late.code(), "token_invalid");
}

#[test]
fn changing_the_password_rotates_this_session_and_ends_others() {
    let h = Harness::new(SignupMode::Invite);
    let s = h.signed_up("ada");
    let other = h
        .call(
            "POST",
            "login/password",
            None,
            Some(json!({"email": addr("ada"), "password": PW})),
        )
        .token();
    let c = h.call(
        "POST",
        "password/change",
        Some(&s),
        Some(json!({"current": PW, "password": "the next long password"})),
    );
    assert_eq!(c.status, 200, "{}", c.body);
    let fresh = c.token();
    assert_eq!(
        h.call("POST", "session/resolve", Some(&s), None).code(),
        "session_invalid"
    );
    assert_eq!(
        h.call("POST", "session/resolve", Some(&other), None).code(),
        "session_invalid"
    );
    assert_eq!(
        h.call("POST", "session/resolve", Some(&fresh), None).status,
        200
    );
    h.ports().store.raise_epoch_before_next_write.set(true);
    let raced = h.call(
        "POST",
        "password/change",
        Some(&fresh),
        Some(json!({"current": "the next long password", "password": "a third long password"})),
    );
    assert_eq!(
        raced.code(),
        "session_invalid",
        "a change that loses to another credential change writes nothing"
    );
}

#[test]
fn email_change_waits_for_the_new_link_and_notifies_the_old_address() {
    let h = Harness::new(SignupMode::Invite);
    let s = h.signed_up("ada");
    let new = addr("ada.new");
    let a = h.call(
        "POST",
        "email/change",
        Some(&s),
        Some(json!({"email": new})),
    );
    assert_eq!(a.status, 202);
    assert!(
        h.ports()
            .mailer
            .last_to(&addr("ada"))
            .unwrap()
            .subject
            .starts_with("Security notice")
    );
    let t = h.mailed_token(&new);
    let r = h.call("POST", "session/resolve", Some(&s), None);
    assert_eq!(
        r.body["user"]["email"],
        addr("ada"),
        "unchanged until the link is used"
    );
    let v = h.call("POST", "email/verify", None, Some(json!({"token": t})));
    assert_eq!(
        v.body,
        json!({"state": "verified", "what": "email_changed"})
    );
    let r = h.call("POST", "session/resolve", Some(&s), None);
    assert_eq!(r.body["user"]["email"], new);
    let l = h.call(
        "POST",
        "login/password",
        None,
        Some(json!({"email": new, "password": PW})),
    );
    assert_eq!(l.status, 200);
}

fn verify_survives_outages(
    prepare: impl Fn() -> (Harness, Value),
    applied: impl Fn(&Harness) -> bool,
    check: impl Fn(&Harness),
) {
    for steps in 0.. {
        let (h, link) = prepare();
        let verify = || h.call("POST", "email/verify", None, Some(link.clone()));
        h.ports().store.set_outage_after(Some(steps));
        let first = verify();
        h.ports().store.set_outage_after(None);
        if first.status != 200 {
            assert_eq!(first.code(), "service_unavailable", "outage after {steps}");
            let expected = if applied(&h) { 400 } else { 200 };
            let retry = verify();
            assert_eq!(
                retry.status, expected,
                "a link is spent exactly when its change is saved; outage after {steps}: {}",
                retry.body
            );
        }
        assert!(applied(&h), "outage after {steps}");
        assert_eq!(verify().code(), "token_invalid", "outage after {steps}");
        check(&h);
        if first.status == 200 {
            assert!(steps > 0, "the outage never reached the store");
            return;
        }
    }
}

/// Signs up while the store fails at each of its steps in turn, for good or for
/// that step only. A sign-up that fails must save nothing, so the next try is
/// the caller's retry with the same invite.
#[test]
fn signing_up_is_all_or_nothing_in_an_outage() {
    let email = addr("ada");
    for once in [false, true] {
        let mut steps = 0;
        loop {
            let h = Harness::new(SignupMode::Invite);
            let store = &h.ports().store;
            let invite = h.invite_with_id(&email, "inv_0123456789abcdef0123456789abcdef");
            let body = json!({"invite": invite, "email": email, "name": "Ada", "password": PW});
            let answer = loop {
                if once {
                    store.fail_once_after(steps);
                } else {
                    store.set_outage_after(Some(steps));
                }
                let answer = h.call("POST", "signup", None, Some(body.clone()));
                store.set_outage_after(None);
                steps += 1;
                let user = pollster::block_on(store.user_by_email(&email)).unwrap();
                if user.is_some() {
                    break answer;
                }
                assert_eq!(answer.code(), "service_unavailable", "step {steps}");
                h.ports().reset_throttles();
            };
            let at = format!("failed once: {once}, step {steps}");
            assert!(steps > 1, "the outage never reached the store");
            let ok = answer.status == 202;
            assert!(ok || !once, "{at}: the account needs its link: {}", answer.body);
            if !ok {
                assert_eq!(answer.code(), "service_unavailable", "{at}");
                h.call("POST", "email/resend", None, Some(json!({"email": email})));
            }
            let link = json!({"token": h.mailed_token(&email), "password": PW});
            let confirmed = h.call("POST", "email/verify", None, Some(link));
            assert_eq!(confirmed.status, 200, "{at}: {}", confirmed.body);
            if ok {
                break;
            }
        }
    }
}

#[test]
fn confirming_an_address_is_all_or_nothing_in_an_outage() {
    let email = addr("ada");
    let user = |h: &Harness| {
        pollster::block_on(h.ports().store.user_by_email(&email))
            .unwrap()
            .unwrap()
    };
    verify_survives_outages(
        || {
            let h = Harness::new(SignupMode::Open);
            h.call(
                "POST",
                "signup",
                None,
                Some(json!({"email": email, "name": "Ada", "password": PW})),
            );
            let link = json!({"token": h.mailed_token(&email), "password": PW});
            (h, link)
        },
        |h| user(h).email_verified_at.is_some(),
        |h| {
            assert_eq!(user(h).epoch, 1, "confirmed once");
            h.login(&email);
        },
    );
}

#[test]
fn changing_the_address_is_all_or_nothing_in_an_outage() {
    let (old, new, other) = (addr("ada"), addr("ada.new"), addr("ada.other"));
    let holds = |h: &Harness, email: &str| {
        pollster::block_on(h.ports().store.user_by_email(email))
            .unwrap()
            .is_some()
    };
    verify_survives_outages(
        || {
            let h = Harness::new(SignupMode::Invite);
            let s = h.signed_up("ada");
            for to in [&other, &new] {
                let a = h.call("POST", "email/change", Some(&s), Some(json!({"email": to})));
                assert_eq!(a.status, 202);
            }
            let link = json!({"token": h.mailed_token(&new)});
            (h, link)
        },
        |h| holds(h, &new),
        |h| {
            let late = h.call(
                "POST",
                "email/verify",
                None,
                Some(json!({"token": h.mailed_token(&other)})),
            );
            assert_eq!(late.code(), "token_invalid", "the change voids other links");
            assert!(holds(h, &new) && !holds(h, &old) && !holds(h, &other));
            h.login(&new);
        },
    );
}

const NEW_PW: &str = "a brand new pass phrase";

/// Everything of `ada` that a sign-in, a password write or a factor removal can
/// change, the security log and the mails sent included.
fn account_state(h: &Harness) -> impl PartialEq + std::fmt::Debug + use<> {
    let store = &h.ports().store;
    pollster::block_on(async {
        let user = store.user_by_email(&addr("ada")).await.unwrap().unwrap();
        (
            store.recovery_codes_left(&user.id).await.unwrap(),
            store.totp_row(&user.id),
            store.passkeys(&user.id).await.unwrap(),
            user,
            security_log(h),
            store.all_sessions(),
            h.ports().mailer.sent.borrow().clone(),
        )
    })
}

fn security_log(h: &Harness) -> Vec<SecurityEvent> {
    pollster::block_on(async {
        let store = &h.ports().store;
        let user = store.user_by_email(&addr("ada")).await.unwrap().unwrap();
        store.events(&user.id, 100).await.unwrap()
    })
}

/// Sends `act` while the store fails at each of its steps in turn, for good
/// or for that step only, until a save goes through. A save that fails must
/// leave the account as it was, so the next try is the caller's retry of the
/// same request. `check` then sees the whole save, also when only its answer
/// was lost. `events` and `notices` are what one save records and mails, a
/// notice the outage held back by the next cron. Only a sign-in is logged apart
/// from its save.
fn saves_survive_outages<T>(
    prepare: impl Fn() -> (Harness, T),
    act: impl Fn(&Harness, &T) -> Answer,
    events: &[&str],
    notices: &[&str],
    check: impl Fn(&Harness, &T, &Answer),
) {
    for once in [false, true] {
        let mut steps = 0;
        loop {
            let (h, input) = prepare();
            let store = &h.ports().store;
            let mailed = h.ports().mailer.sent.borrow().len();
            let before = account_state(&h);
            let old_events = security_log(&h);
            let answer = loop {
                if once {
                    store.fail_once_after(steps);
                } else {
                    store.set_outage_after(Some(steps));
                }
                let answer = act(&h, &input);
                store.set_outage_after(None);
                steps += 1;
                if account_state(&h) != before {
                    break answer;
                }
                assert_eq!(answer.code(), "service_unavailable", "step {steps}");
                h.ports().reset_throttles();
            };
            h.cron();
            let at = format!("failed once: {once}, step {steps}");
            assert!(steps > 1, "the outage never reached the store");

            let mut log = security_log(&h);
            log.retain(|e| !old_events.contains(e));
            let logged = |kind: &&&str| log.iter().filter(|e| e.kind.as_str() == **kind).count();
            let sent: Vec<String> = h.ports().mailer.sent.borrow()[mailed..]
                .iter()
                .map(|m| m.text.clone())
                .collect();
            let mailed = |text: &&&str| sent.iter().filter(|m| m.contains(**text)).count();
            let ok = matches!(answer.status, 200 | 204);
            assert!(ok || !once, "{at}: {}", answer.body);
            assert!(notices.iter().all(|n| mailed(&n) == 1), "{at}: {sent:?}");
            assert_eq!(sent.len(), notices.len(), "{at}: {sent:?}");
            let kept = |k: &&&str| once || **k != "sign_in";
            for kind in events.iter().filter(kept) {
                assert_eq!(logged(&kind), 1, "{at}: {kind}");
            }
            check(&h, &input, &answer);
            if ok {
                break;
            }
        }
    }
}

fn event_of(session: &SessionRecord, id: &str, kind: EventKind, at: u64) -> SecurityEvent {
    SecurityEvent {
        id: id.into(),
        user_id: session.user_id.clone(),
        kind,
        at,
        ip: None,
        country: None,
        user_agent: String::new(),
    }
}

fn added_to(session: &SessionRecord, kind: EventKind, at: u64) -> FactorAdded {
    FactorAdded {
        factor: event_of(session, &format!("sev_factor_{}", session.epoch), kind, at),
        codes: event_of(
            session,
            &format!("sev_codes_{}", session.epoch),
            EventKind::RecoveryCodesCreated,
            at,
        ),
    }
}

/// Adds the passkey `pk_1` without its ceremony and its notice.
fn add_passkey(h: &Harness, s: &str) {
    let session = h.stored_session(s);
    let passkey = PasskeyRecord {
        id: "pk_1".into(),
        user_id: session.user_id.clone(),
        credential_id: vec![1; 16],
        public_key: Vec::new(),
        alg: -7,
        sign_count: 0,
        backup_eligible: false,
        backed_up: false,
        name: "Laptop".into(),
        created_at: T0,
        last_used_at: None,
    };
    let store = &h.ports().store;
    let codes = [[1; 32]];
    let events = added_to(&session, EventKind::PasskeyAdded, T0);
    let added = store.insert_passkey(&passkey, &codes, session.epoch, &session.id, &events);
    let added = pollster::block_on(added).unwrap();
    pollster::block_on(store.finish_notice(&events.factor.id)).unwrap();
    assert!(matches!(added, InsertPasskey::Created { .. }), "{added:?}");
}

fn codes_left(h: &Harness) -> u32 {
    pollster::block_on(async {
        let store = &h.ports().store;
        let user = store.user_by_email(&addr("ada")).await.unwrap().unwrap();
        store.recovery_codes_left(&user.id).await.unwrap()
    })
}

fn start_sign_in(h: &Harness, password: &str) -> Answer {
    let body = json!({"email": addr("ada"), "password": password});
    h.call("POST", "login/password", None, Some(body))
}

fn reset_link(h: &Harness) -> String {
    let body = json!({"email": addr("ada")});
    h.call("POST", "password/forgot", None, Some(body));
    h.mailed_token(&addr("ada"))
}

fn reset(h: &Harness, link: &str, code: Option<&str>) -> Answer {
    let body = json!({"token": link, "password": NEW_PW, "code": code});
    h.call("POST", "password/reset", None, Some(body))
}

#[test]
fn signing_in_with_a_code_is_all_or_nothing_in_an_outage() {
    struct SignIn {
        path: &'static str,
        half: String,
        code: String,
        spare: String,
    }
    let act = |h: &Harness, i: &SignIn| {
        h.call("POST", i.path, Some(&i.half), Some(json!({"code": i.code})))
    };
    for recovery in [true, false] {
        let events: &[&str] = if recovery {
            &["recovery_code_used", "sign_in"]
        } else {
            &["sign_in"]
        };
        let notices: &[&str] = if recovery { &["A recovery code was used"] } else { &[] };
        saves_survive_outages(
            || {
                let h = Harness::new(SignupMode::Invite);
                let s = h.signed_up("ada");
                let (secret, codes) = h.enable_totp(&s);
                h.call("POST", "logout", Some(&s), None);
                h.advance(30_000);
                let (path, code) = if recovery {
                    ("login/recovery", codes[0].clone())
                } else {
                    ("login/totp", h.totp_code(&secret, 0))
                };
                let half = start_sign_in(&h, PW).token();
                let spare = codes[1].clone();
                (h, SignIn { path, half, code, spare })
            },
            act,
            events,
            notices,
            |h, i, answer| {
                let sessions = h.ports().store.all_sessions();
                assert_eq!(sessions.len(), 1, "the second step became the sign-in");
                assert_eq!((sessions[0].stage.as_str(), sessions[0].level), ("full", 2));
                assert_eq!(codes_left(h), if recovery { 9 } else { 10 });
                if answer.status == 200 {
                    assert_eq!(h.stored_session(&answer.token()), sessions[0]);
                }
                assert_eq!(act(h, i).code(), "session_invalid");
                let half = start_sign_in(h, PW).token();
                let again = h.call("POST", i.path, Some(&half), Some(json!({"code": i.code})));
                assert_eq!(again.code(), "code_invalid", "a code works once");
                let spare = json!({"code": i.spare});
                let ok = h.call("POST", "login/recovery", Some(&half), Some(spare));
                assert_eq!(ok.status, 200, "{}", ok.body);
            },
        );
    }
}

fn confirm(h: &Harness, s: &str, code: &str) -> Answer {
    let body = json!({"password": PW, "code": code});
    h.call("POST", "reauth", Some(s), Some(body))
}

#[test]
fn confirming_identity_with_a_code_is_all_or_nothing_in_an_outage() {
    // Another confirmation at the same time leaves the session this one asks for.
    for same_time in [false, true] {
        saves_survive_outages(
            || {
                let h = Harness::new(SignupMode::Invite);
                let s = h.signed_up("ada");
                let (_, mut codes) = h.enable_totp(&s);
                h.advance(11 * MINUTE);
                if same_time {
                    assert_eq!(confirm(&h, &s, &codes[1]).status, 200);
                }
                (h, (s, codes.remove(0)))
            },
            |h, (s, code)| confirm(h, s, code),
            &["recovery_code_used"],
            &["A recovery code was used"],
            |h, (s, code), _| {
                assert_eq!(codes_left(h), if same_time { 8 } else { 9 });
                assert_eq!(h.stored_session(s).step_at, h.ports().env.now.get());
                assert_eq!(confirm(h, s, code).code(), "code_invalid");
                assert_eq!(h.call("DELETE", "totp", Some(s), None).status, 204);
            },
        );
    }
}

#[test]
fn new_recovery_codes_are_all_or_nothing_in_an_outage() {
    saves_survive_outages(
        || {
            let h = Harness::new(SignupMode::Invite);
            let s = h.signed_up("ada");
            let (_, mut codes) = h.enable_totp(&s);
            h.advance(MINUTE);
            (h, (s, codes.remove(0)))
        },
        |h, (s, _)| h.call("POST", "recovery-codes", Some(s), None),
        &["recovery_codes_created"],
        &["New recovery codes were created for your account on 2025-11-19 at 10:01:00 UTC"],
        |h, (s, old), answer| {
            assert_eq!(codes_left(h), 10);
            assert_eq!(confirm(h, s, old).code(), "code_invalid");
            if answer.status == 200 {
                let new = answer.body["recovery_codes"][0].as_str().unwrap();
                assert_eq!(confirm(h, s, new).status, 200, "the answered codes work");
            }
        },
    );
}

#[test]
fn a_failed_confirmation_never_claims_another_requests_save() {
    let h = Harness::new(SignupMode::Invite);
    let s = h.signed_up("ada");
    let (secret, codes) = h.enable_totp(&s);
    let store = &h.ports().store;
    h.advance(11 * MINUTE);
    assert_eq!(confirm(&h, &s, &codes[0]).status, 200);
    let outcome = || {
        let used = security_log(&h)
            .iter()
            .filter(|e| e.kind.as_str() == "recovery_code_used")
            .count();
        (codes_left(&h), used, h.ports().mailer.sent.borrow().len())
    };
    let (_, used, mailed) = outcome();

    let before = account_state(&h);
    store.fail_next_step_up.set(true);
    assert_eq!(confirm(&h, &s, &codes[1]).code(), "service_unavailable");
    assert!(account_state(&h) == before, "nothing was saved");
    assert_eq!(confirm(&h, &s, &codes[1]).status, 200);
    assert_eq!(outcome(), (8, used + 1, mailed + 1));

    // A twin request with the same code saves first, so the session and the
    // code both look as this failed one wanted them.
    for (code, left) in [(codes[2].clone(), 7), (h.totp_code(&secret, 0), 7)] {
        store.race_next_code_use.set(true);
        store.fail_next_step_up.set(true);
        assert_eq!(confirm(&h, &s, &code).code(), "service_unavailable");
        assert_eq!(confirm(&h, &s, &code).code(), "code_invalid");
        assert_eq!(outcome(), (left, used + 1, mailed + 1));
    }
}

#[test]
fn a_password_reset_is_all_or_nothing_in_an_outage() {
    for factor in [true, false] {
        let events: &[&str] = if factor {
            &["recovery_code_used", "password_reset"]
        } else {
            &["password_reset"]
        };
        let notices: &[&str] = if factor {
            &["A recovery code was used", "Your password was reset"]
        } else {
            &["Your password was reset"]
        };
        saves_survive_outages(
            || {
                let h = Harness::new(SignupMode::Open);
                if !factor {
                    // Nobody opened the mailed link: the reset confirms the address.
                    let body = json!({"email": addr("ada"), "name": "Ada", "password": PW});
                    h.call("POST", "signup", None, Some(body));
                    let verify = h.mailed_token(&addr("ada"));
                    let link = reset_link(&h);
                    return (h, (link, None, verify, Purpose::Verify));
                }
                let s = h.signed_up_by_link("ada");
                let (_, mut codes) = h.enable_totp(&s);
                let body = json!({"email": addr("ada.new")});
                h.call("POST", "email/change", Some(&s), Some(body));
                let change = h.mailed_token(&addr("ada.new"));
                let input = (reset_link(&h), Some(codes.remove(0)), change, Purpose::EmailChange);
                (h, input)
            },
            |h, (link, code, ..)| reset(h, link, code.as_deref()),
            events,
            notices,
            |h, (link, code, other, purpose), _| {
                let store = &h.ports().store;
                assert!(store.all_sessions().is_empty());
                assert_eq!(codes_left(h), if factor { 9 } else { 0 });
                assert_eq!(reset(h, link, code.as_deref()).code(), "token_invalid");
                let now = h.ports().env.now.get();
                let hash = crypto::token_hash(other);
                let live = pollster::block_on(store.email_token(&hash, *purpose, now)).unwrap();
                assert_eq!(live, None, "a reset voids every other link");
                assert_eq!(start_sign_in(h, PW).code(), "invalid_credentials");
                let state = if factor { "second_step" } else { "signed_in" };
                assert_eq!(start_sign_in(h, NEW_PW).body["state"], state);
            },
        );
    }
}

#[test]
fn a_password_change_is_all_or_nothing_in_an_outage() {
    let act = |h: &Harness, s: &str| {
        let body = json!({"current": PW, "password": NEW_PW});
        h.call("POST", "password/change", Some(s), Some(body))
    };
    saves_survive_outages(
        || {
            let h = Harness::new(SignupMode::Invite);
            let s = h.signed_up("ada");
            let other = h.login(&addr("ada"));
            let link = reset_link(&h);
            (h, (s, other, link))
        },
        |h, (s, ..)| act(h, s),
        &["password_changed"],
        &["Your password was changed"],
        |h, (s, other, link), answer| {
            let sessions = h.ports().store.all_sessions();
            assert_eq!(sessions.len(), 1, "only this device's new session is left");
            if answer.status == 200 {
                assert_eq!(h.stored_session(&answer.token()), sessions[0]);
                let me = h.call("POST", "session/resolve", Some(&answer.token()), None);
                assert_eq!(me.status, 200, "{}", me.body);
            }
            assert_eq!(act(h, s).code(), "session_invalid");
            let theirs = h.call("POST", "session/resolve", Some(other), None);
            assert_eq!(theirs.code(), "session_invalid");
            assert_eq!(reset(h, link, None).code(), "token_invalid");
            assert_eq!(start_sign_in(h, PW).code(), "invalid_credentials");
            assert_eq!(start_sign_in(h, NEW_PW).body["state"], "signed_in");
        },
    );
}

#[test]
fn removing_a_factor_is_all_or_nothing_in_an_outage() {
    const APP: &str = "totp";
    const PASSKEY: &str = "passkeys/pk_1";
    for (path, other_left, event, notice) in [
        (APP, false, "totp_disabled", "Two-step verification was turned off"),
        (APP, true, "totp_disabled", "The authenticator app was removed"),
        (PASSKEY, false, "passkey_removed", "A passkey was removed"),
        (PASSKEY, true, "passkey_removed", "A passkey was removed"),
    ] {
        saves_survive_outages(
            || {
                let h = Harness::new(SignupMode::Invite);
                let s = h.signed_up("ada");
                let app = path == APP || other_left;
                let secret = app.then(|| h.enable_totp(&s).0);
                if path == PASSKEY || other_left {
                    add_passkey(&h, &s);
                }
                h.advance(30_000);
                let mut other = start_sign_in(&h, PW).token();
                if let Some(secret) = &secret {
                    let code = json!({"code": h.totp_code(secret, 0)});
                    other = h.call("POST", "login/totp", Some(&other), Some(code)).token();
                }
                let link = reset_link(&h);
                (h, (s, other, link, secret))
            },
            |h, (s, ..)| h.call("DELETE", path, Some(s), None),
            &[],
            &[notice],
            |h, (s, other, link, secret), _| {
                let logged = security_log(h);
                let logged = logged.iter().filter(|e| e.kind.as_str() == event);
                assert_eq!(logged.count(), 1, "a removal is recorded once");
                let sessions = h.ports().store.all_sessions();
                assert_eq!(sessions.len(), 1, "only this device stays signed in");
                assert_eq!(h.stored_session(s), sessions[0]);
                assert_eq!(sessions[0].level, if other_left { 2 } else { 1 });
                let theirs = h.call("POST", "session/resolve", Some(other), None);
                assert_eq!(theirs.code(), "session_invalid");
                let now = h.ports().env.now.get();
                let hash = crypto::token_hash(link);
                let live = h.ports().store.email_token(&hash, Purpose::Reset, now);
                assert_eq!(pollster::block_on(live).unwrap(), None, "links are void");

                let removed = account_state(h);
                assert_eq!(h.call("DELETE", path, Some(s), None).code(), "not_found");
                assert!(account_state(h) == removed, "a repeat changes nothing");

                let me = h.call("POST", "session/resolve", Some(s), None);
                let user = &me.body["user"];
                let app_left = other_left && path == PASSKEY;
                assert_eq!(user["totp"], app_left);
                assert_eq!(user["passkeys"], u32::from(other_left && path == APP));
                assert_eq!(codes_left(h), if other_left { 10 } else { 0 });
                let half = start_sign_in(h, PW);
                let state = if other_left { "second_step" } else { "signed_in" };
                assert_eq!(half.body["state"], state);
                if let Some(secret) = secret.as_ref().filter(|_| app_left) {
                    h.advance(30_000);
                    let code = json!({"code": h.totp_code(secret, 0)});
                    let full = h.call("POST", "login/totp", Some(&half.token()), Some(code));
                    assert_eq!(full.status, 200, "{}", full.body);
                }
            },
        );
    }
}

#[test]
fn a_security_notice_outlives_an_outage() {
    // A removal and any other change keep their notices apart.
    for (removal, once) in [(true, false), (true, true), (false, false), (false, true)] {
        let mut step = 0;
        loop {
            let h = Harness::new(SignupMode::Invite);
            let s = h.signed_up("ada");
            let link = if removal {
                h.enable_totp(&s);
                Value::Null
            } else {
                let body = json!({"email": addr("ada.new")});
                h.call("POST", "email/change", Some(&s), Some(body));
                json!({"token": h.mailed_token(&addr("ada.new"))})
            };
            let kind = if removal {
                EventKind::TotpDisabled
            } else {
                EventKind::EmailChanged
            };
            let store = &h.ports().store;
            let user_id = h.stored_session(&s).user_id;
            let mailed = h.ports().mailer.sent.borrow().len();
            let notices = || h.ports().mailer.sent.borrow().len() - mailed;
            let logged = || {
                let log = pollster::block_on(store.events(&user_id, 100)).unwrap();
                log.iter().filter(|e| e.kind == kind).count()
            };
            if once {
                store.fail_once_after(step);
            } else {
                store.set_outage_after(Some(step));
            }
            let answer = if removal {
                h.call("DELETE", "totp", Some(&s), None)
            } else {
                h.call("POST", "email/verify", None, Some(link))
            };
            store.set_outage_after(None);
            let at = format!(
                "{kind:?}, failed once: {once}, step {step}, {}",
                answer.status
            );
            if !store.outage_hit() {
                assert!(answer.status < 300, "{at}: {}", answer.body);
                assert_eq!((logged(), notices()), (1, 1), "{at}");
                assert_eq!(h.cron(), 0, "{at}");
                break;
            }
            let in_request = notices();

            h.advance(MINUTE);
            let first = h.cron();
            assert_eq!(h.cron(), 0, "{at}: a second worker finds nothing");
            h.advance(NOTICE_RETRY_MS);
            let late = h.cron();
            assert_eq!(h.cron(), 0, "{at}");
            h.advance(DAY_MS);
            assert_eq!(h.cron(), 0, "{at}");

            let saved = usize::from(if removal {
                store.totp_row(&user_id).is_none()
            } else {
                let user = pollster::block_on(store.user(&user_id)).unwrap();
                user.unwrap().email == addr("ada.new")
            });
            assert_eq!(logged(), saved, "{at}");
            // Only a mail that was accepted and could not be marked goes out
            // again: a second notice is better than none.
            let unmarked = usize::from(in_request == 1 && late == 1);
            assert_eq!(notices(), saved + unmarked, "{at}");
            assert_eq!(first + late, saved + unmarked - in_request, "{at}");
            step += 1;
        }
        assert!(step > 3, "the outage never reached the notice");
    }
}

#[test]
fn a_late_security_notice_tells_what_happened_and_when() {
    let h = Harness::new(SignupMode::Invite);
    let s = h.signed_up("ada");
    let mailer = &h.ports().mailer;
    mailer.fail.set(true);
    let (_, codes) = h.enable_totp(&s);
    h.advance(MINUTE);
    assert_eq!(confirm(&h, &s, &codes[0]).status, 200);
    h.advance(MINUTE);
    let body = json!({"current": PW, "password": NEW_PW});
    let changed = h.call("POST", "password/change", Some(&s), Some(body));
    assert_eq!(changed.status, 200, "{}", changed.body);
    let s = changed.token();
    for new in ["ada.new", "ada.newer"] {
        h.advance(MINUTE);
        mailer.fail.set(false);
        let body = json!({"email": addr(new)});
        h.call("POST", "email/change", Some(&s), Some(body));
        let link = json!({"token": h.mailed_token(&addr(new))});
        mailer.fail.set(true);
        assert_eq!(h.call("POST", "email/verify", None, Some(link)).status, 200);
    }
    h.advance(MINUTE);
    mailer.fail.set(false);
    h.call(
        "POST",
        "password/forgot",
        None,
        Some(json!({"email": addr("ada.newer")})),
    );
    let link = h.mailed_token(&addr("ada.newer"));
    mailer.fail.set(true);
    assert_eq!(reset(&h, &link, Some(&codes[1])).status, 200);
    mailer.fail.set(false);

    // What the account looks like by now is not what the notices are about.
    let mailed = mailer.sent.borrow().len();
    h.advance(DAY_MS);
    assert_eq!(h.cron(), 7);
    let mut told: Vec<(String, String)> = mailer.sent.borrow()[mailed..]
        .iter()
        .map(|m| {
            (
                m.to.clone(),
                m.text.split("\n\n").nth(1).unwrap().to_owned(),
            )
        })
        .collect();
    told.sort();
    let now = addr("ada.newer");
    let expected = [
        (
            &now,
            "Two-step verification with an authenticator app was turned on for your account on 2025-11-19 at 10:00:00 UTC.",
        ),
        (
            &now,
            "A recovery code was used to sign in to your account on 2025-11-19 at 10:01:00 UTC. You had 9 left.",
        ),
        (
            &now,
            "Your password was changed on 2025-11-19 at 10:02:00 UTC, and your other devices were signed out.",
        ),
        (
            &addr("ada"),
            "The sign-in address of your Kofra account was changed to ada.new@example.com on 2025-11-19 at 10:03:00 UTC.",
        ),
        (
            &addr("ada.new"),
            "The sign-in address of your Kofra account was changed to ada.newer@example.com on 2025-11-19 at 10:04:00 UTC.",
        ),
        (
            &now,
            "A recovery code was used to sign in to your account on 2025-11-19 at 10:05:00 UTC. You had 8 left.",
        ),
        (
            &now,
            "Your password was reset on 2025-11-19 at 10:05:00 UTC, and every device was signed out.",
        ),
    ];
    let mut expected = expected.map(|(to, text)| (to.clone(), text.to_owned()));
    expected.sort();
    assert_eq!(told, expected);
}

#[test]
fn a_late_removal_notice_tells_what_happened_and_when() {
    let h = Harness::new(SignupMode::Invite);
    let s = h.signed_up("ada");
    h.enable_totp(&s);
    add_passkey(&h, &s);
    let mailer = &h.ports().mailer;
    let mailed = mailer.sent.borrow().len();
    mailer.fail.set(true);
    assert_eq!(h.call("DELETE", "totp", Some(&s), None).status, 204);
    mailer.fail.set(false);
    h.advance(5 * MINUTE);
    let passkey = h.call("DELETE", "passkeys/pk_1", Some(&s), None);
    assert_eq!(passkey.status, 204);
    h.advance(DAY_MS);
    assert_eq!(h.cron(), 1);
    let sent = mailer.sent.borrow();
    let told = |i: usize| sent[mailed + i].text.split("\n\n").nth(1).unwrap().to_owned();
    assert_eq!(sent.len(), mailed + 2);
    assert_eq!(
        told(0),
        "A passkey was removed from your account on 2025-11-19 at 10:05:00 UTC."
    );
    assert_eq!(
        told(1),
        "The authenticator app was removed from your account on 2025-11-19 at 10:00:00 UTC, \
         and your other devices were signed out."
    );
}

#[test]
fn regenerating_recovery_codes_mails_now_or_retries_the_notice_once() {
    for outage in [false, true] {
        let h = Harness::new(SignupMode::Invite);
        let session = h.signed_up("ada");
        h.enable_totp(&session);
        assert!(h.finish_notices());
        let mailer = &h.ports().mailer;
        let before = mailer.sent.borrow().len();
        mailer.fail.set(outage);

        let response = h.call("POST", "recovery-codes", Some(&session), None);
        assert_eq!(response.status, 200);
        assert_eq!(
            response.body["recovery_codes"].as_array().map(Vec::len),
            Some(10)
        );
        assert_eq!(mailer.sent.borrow().len() - before, usize::from(!outage));

        if outage {
            mailer.fail.set(false);
            assert_eq!(h.cron(), 0, "a failed send waits before retrying");
            h.advance(NOTICE_RETRY_MS);
            assert_eq!(h.cron(), 1);
        } else {
            assert!(h.finish_notices());
        }
        h.advance(NOTICE_RETRY_MS);
        assert_eq!(h.cron(), 0, "a delivered notice is never sent twice");

        let sent = mailer.sent.borrow();
        assert_eq!(sent.len() - before, 1);
        assert!(
            sent[before]
                .text
                .contains("New recovery codes were created")
        );
    }
}

#[test]
fn a_security_notice_is_not_mailed_once_its_record_expired() {
    let h = Harness::new(SignupMode::Invite);
    let s = h.signed_up("ada");
    let mailer = &h.ports().mailer;
    let mailed = mailer.sent.borrow().len();
    let remove = |path| assert_eq!(h.call("DELETE", path, Some(&s), None).status, 204);
    mailer.fail.set(true);
    h.enable_totp(&s);
    add_passkey(&h, &s);
    remove("totp");
    remove("passkeys/pk_1");
    // More than one cron handles at once, and all due before the last one.
    for _ in 0..10 {
        add_passkey(&h, &s);
        remove("passkeys/pk_1");
    }
    h.advance(1);
    h.enable_totp(&s);
    remove("totp");
    mailer.fail.set(false);

    h.advance(400 * DAY_MS);
    assert_eq!(h.cron(), 2, "only the records of exactly 400 days are kept");
    let sent = mailer.sent.borrow();
    assert_eq!(sent.len(), mailed + 2);
    assert!(
        sent[mailed]
            .text
            .contains("Two-step verification was turned off")
    );
    assert!(
        sent[mailed + 1]
            .text
            .contains("was turned on for your account")
    );
}

#[test]
fn a_refused_removal_notice_is_tried_again_at_growing_intervals() {
    let h = Harness::new(SignupMode::Invite);
    let s = h.signed_up("ada");
    h.enable_totp(&s);
    let mailer = &h.ports().mailer;
    let mailed = mailer.sent.borrow().len();
    mailer.fail.set(true);
    assert_eq!(h.call("DELETE", "totp", Some(&s), None).status, 204);
    let quarter = |_| {
        h.advance(NOTICE_RETRY_MS);
        h.cron()
    };
    let tries: Vec<usize> = (1..=8).map(quarter).collect();
    assert_eq!(tries, [1, 1, 0, 1, 0, 0, 0, 1]);
    mailer.fail.set(false);
    let tries: Vec<usize> = (9..=40).map(quarter).collect();
    assert_eq!(tries.iter().sum::<usize>(), 1, "an accepted notice is over");
    assert_eq!(mailer.sent.borrow().len(), mailed + 1);
    assert_eq!(mailer.sent.borrow()[mailed].to, addr("ada"));
}

#[test]
fn security_notice_retry_wait_is_capped_after_a_multi_day_outage() {
    let h = Harness::new(SignupMode::Invite);
    let s = h.signed_up("ada");
    h.enable_totp(&s);
    assert!(h.finish_notices());
    let mailer = &h.ports().mailer;
    let mailed = mailer.sent.borrow().len();

    mailer.fail.set(true);
    // Queue both an event notice (recovery codes regenerated) and a removal notice (TOTP disabled).
    assert_eq!(
        h.call("POST", "recovery-codes", Some(&s), None).status,
        200
    );
    assert_eq!(h.call("DELETE", "totp", Some(&s), None).status, 204);
    assert_eq!(mailer.sent.borrow().len(), mailed);

    // Simulate a 3-day mail outage with hourly cron attempts.
    let hour_ms = 60 * MINUTE;
    for _ in 0..72 {
        h.advance(hour_ms);
        let _ = h.cron();
    }
    assert_eq!(mailer.sent.borrow().len(), mailed);

    // Once mail recovers, both notices must deliver within NOTICE_MAX_RETRY_MS (6h),
    // not after an unbounded multi-day backoff.
    mailer.fail.set(false);
    let cap_hours = (NOTICE_MAX_RETRY_MS / hour_ms) as usize;
    let mut delivered = 0;
    for _ in 0..cap_hours {
        h.advance(hour_ms);
        delivered += h.cron();
    }
    assert_eq!(delivered, 2, "both removal and event notices deliver within the cap");
    assert_eq!(mailer.sent.borrow().len(), mailed + 2);

    // Delivered notices are never retried again.
    h.advance(NOTICE_MAX_RETRY_MS);
    assert_eq!(h.cron(), 0);
}

/// A18a in the `verify-usage-totals` catalog, issue 236: durable via
/// `account_event_notices` (#258).
#[test]
fn a_password_change_notice_survives_a_mail_outage() {
    let h = Harness::new(SignupMode::Invite);
    let s = h.signed_up("ada");
    let mailer = &h.ports().mailer;
    let mailed = mailer.sent.borrow().len();
    mailer.fail.set(true);
    let change = json!({"current": PW, "password": NEW_PW});
    let changed = h.call("POST", "password/change", Some(&s), Some(change));
    assert_eq!(changed.status, 200, "{}", changed.body);
    mailer.fail.set(false);
    h.advance(DAY_MS);
    h.cron();
    assert_eq!(
        mailer.sent.borrow().len(),
        mailed + 1,
        "nobody was told about the password change"
    );
}

#[test]
fn a_wrong_code_spends_the_reset_link_and_nothing_else() {
    let used = "used";
    for wrong in ["000000", "00000-00000", "not a code", used] {
        let h = Harness::new(SignupMode::Invite);
        let s = h.signed_up("ada");
        let (secret, codes) = h.enable_totp(&s);
        h.login_second(&codes[0]);
        h.advance(30_000);
        assert_ne!(h.totp_code(&secret, 0), wrong);
        let link = reset_link(&h);
        let sessions = h.ports().store.all_sessions();
        let mailed = h.ports().mailer.sent.borrow().len();

        let refused = reset(&h, &link, Some(if wrong == used { &codes[0] } else { wrong }));
        assert_eq!((refused.status, refused.code()), (401, "code_invalid"), "{wrong}");
        let detail = refused.body["detail"].as_str().unwrap();
        assert!(detail.contains("the link is now used"), "{detail}");

        assert_eq!(h.ports().store.all_sessions(), sessions, "{wrong}");
        assert_eq!(h.ports().mailer.sent.borrow().len(), mailed, "{wrong}");
        let log = h.call("GET", "security-log", Some(&s), None);
        assert_eq!(log.body["data"][0]["kind"], "second_step_failed", "{wrong}");
        assert_eq!(reset(&h, &link, Some(&codes[1])).code(), "token_invalid");
        assert_eq!(codes_left(&h), 9, "{wrong}");
        assert_eq!(start_sign_in(&h, PW).body["state"], "second_step");
        let fresh = reset(&h, &reset_link(&h), Some(&codes[1]));
        assert_eq!(fresh.status, 200, "{}", fresh.body);
    }
}

#[test]
fn a_code_or_password_save_that_loses_a_race_changes_nothing_more() {
    let h = Harness::new(SignupMode::Invite);
    let s = h.signed_up("ada");
    let (_, codes) = h.enable_totp(&s);
    let store = &h.ports().store;
    let sign_in = |half: &str, code: &str| {
        h.call("POST", "login/recovery", Some(half), Some(json!({"code": code})))
    };
    let mails = || h.ports().mailer.sent.borrow().len();
    let half = start_sign_in(&h, PW).token();
    let link = reset_link(&h);
    let mailed = mails();

    store.race_next_code_use.set(true);
    assert_eq!(sign_in(&half, &codes[0]).code(), "code_invalid");
    assert_eq!((codes_left(&h), store.all_sessions().len()), (9, 2));

    store.race_next_code_use.set(true);
    assert_eq!(reset(&h, &link, Some(&codes[1])).code(), "code_invalid");
    assert_eq!(reset(&h, &link, Some(&codes[2])).code(), "token_invalid");
    assert_eq!((codes_left(&h), store.all_sessions().len()), (8, 2));

    store.race_next_session_delete.set(true);
    assert_eq!(sign_in(&half, &codes[2]).code(), "session_invalid");
    assert_eq!((codes_left(&h), store.all_sessions().len()), (8, 0));
    assert_eq!(mails(), mailed, "no notice for a code that did nothing");

    let half = start_sign_in(&h, PW).token();
    let full = sign_in(&half, &codes[2]).token();
    let link = reset_link(&h);
    let mailed = mails();
    store.race_next_session_delete.set(true);
    let change = json!({"current": PW, "password": NEW_PW});
    let ended = h.call("POST", "password/change", Some(&full), Some(change));
    assert_eq!(ended.code(), "session_invalid");
    assert!(store.all_sessions().is_empty());

    store.raise_epoch_before_next_write.set(true);
    assert_eq!(reset(&h, &link, Some(&codes[3])).code(), "token_invalid");
    assert_eq!((codes_left(&h), mails()), (7, mailed));
    assert_eq!(start_sign_in(&h, PW).body["state"], "second_step");
}

#[test]
fn a_refused_email_link_changes_nothing() {
    let h = Harness::new(SignupMode::Open);
    let (old, new) = (addr("ada"), addr("taken"));
    let verify = |body: Value| h.call("POST", "email/verify", None, Some(body));
    let user = |email: &str| {
        pollster::block_on(h.ports().store.user_by_email(email))
            .unwrap()
            .unwrap()
    };
    let signup = |email: &str| {
        let body = json!({"email": email, "name": "Ada", "password": PW});
        assert_eq!(h.call("POST", "signup", None, Some(body)).status, 202);
    };
    let link = |purpose, token: &str| {
        pollster::block_on(h.ports().store.email_token(
            &crypto::token_hash(token),
            purpose,
            T0,
        ))
        .unwrap()
    };

    signup(&old);
    let stale = h.mailed_token(&old);
    h.ports().store.raise_epoch_before_next_write.set(true);
    let lost = verify(json!({"token": stale, "password": PW}));
    assert_eq!(lost.code(), "token_invalid");
    assert_eq!(user(&old).email_verified_at, None);
    assert!(link(Purpose::Verify, &stale).is_some());

    h.call("POST", "email/resend", None, Some(json!({"email": old})));
    let fresh = json!({"token": h.mailed_token(&old), "password": PW});
    assert_eq!(verify(fresh).status, 200);

    let s = h.login(&old);
    h.call("POST", "email/change", Some(&s), Some(json!({"email": new})));
    let change = h.mailed_token(&new);
    signup(&new);
    let before = (user(&old), user(&new));
    let taken = verify(json!({"token": change}));
    assert_eq!(taken.code(), "token_invalid");
    assert_eq!((user(&old), user(&new)), before);
    assert!(link(Purpose::EmailChange, &change).is_some());
}

#[test]
fn sessions_list_revoke_and_logout() {
    let h = Harness::new(SignupMode::Invite);
    let s = h.signed_up("ada");
    let doubled = Request {
        method: "POST".into(),
        path: "/account/v1/session/resolve".into(),
        headers: vec![
            ("Kofra-Session".into(), s.clone()),
            ("kofra-session".into(), s.clone()),
        ],
        body: vec![],
        from_console: true,
    };
    assert_eq!(
        pollster::block_on(handle(&h.acc, &doubled)).status,
        401,
        "a repeated header counts as absent"
    );
    let other = h
        .call(
            "POST",
            "login/password",
            None,
            Some(json!({"email": addr("ada"), "password": PW})),
        )
        .token();
    let list = h.call("GET", "sessions", Some(&s), None);
    let data = list.body["data"].as_array().unwrap();
    assert_eq!(data.len(), 2);
    assert_eq!(data.iter().filter(|r| r["current"] == true).count(), 1);
    assert_eq!(data[0]["country"], "US");
    assert_eq!(
        h.call("POST", "sessions/revoke-others", Some(&s), None)
            .status,
        204
    );
    assert_eq!(
        h.call("POST", "session/resolve", Some(&other), None).code(),
        "session_invalid"
    );
    assert_eq!(
        h.call("DELETE", "sessions/ses_nope", Some(&s), None).code(),
        "not_found"
    );
    assert_eq!(h.call("POST", "logout", Some(&s), None).status, 204);
    assert_eq!(
        h.call("POST", "session/resolve", Some(&s), None).code(),
        "session_invalid"
    );
    let log = {
        let s2 = h
            .call(
                "POST",
                "login/password",
                None,
                Some(json!({"email": addr("ada"), "password": PW})),
            )
            .token();
        h.call("GET", "security-log", Some(&s2), None)
    };
    let kinds: Vec<&str> = log.body["data"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["kind"].as_str().unwrap())
        .collect();
    assert!(kinds.contains(&"signed_out"));
    assert!(kinds.contains(&"sessions_revoked"));
    assert!(kinds.contains(&"email_verified"));
}

#[test]
fn idle_and_absolute_expiry_end_sessions() {
    let h = Harness::new(SignupMode::Invite);
    let s = h.signed_up("ada");
    h.advance(7 * 24 * 60 * MINUTE);
    assert_eq!(
        h.call("POST", "session/resolve", Some(&s), None).code(),
        "session_invalid"
    );
    let s2 = h
        .call(
            "POST",
            "login/password",
            None,
            Some(json!({"email": addr("ada"), "password": PW})),
        )
        .token();
    for _ in 0..4 {
        h.advance(6 * 24 * 60 * MINUTE);
        assert_eq!(
            h.call("POST", "session/resolve", Some(&s2), None).status,
            200
        );
    }
    h.advance(1 + 6 * 24 * 60 * MINUTE);
    assert_eq!(
        h.call("POST", "session/resolve", Some(&s2), None).code(),
        "session_invalid",
        "30 days at most"
    );
}

#[test]
fn malformed_session_tokens_are_refused_without_a_lookup() {
    let h = Harness::new(SignupMode::Invite);
    h.ports()
        .store
        .fail
        .set(Some(kofra_account::ports::PortError::Internal));
    let a = h.call("POST", "session/resolve", Some("short"), None);
    assert_eq!(a.code(), "session_invalid");
    let b = h.call("POST", "session/resolve", Some(&"A".repeat(43)), None);
    assert_eq!((b.status, b.code()), (500, "internal_error"));
}

#[test]
fn totp_off_voids_recovery_codes_and_other_sessions() {
    let h = Harness::new(SignupMode::Invite);
    let s = h.signed_up("ada");
    let (_, old_codes) = h.enable_totp(&s);
    let off = h.call("DELETE", "totp", Some(&s), None);
    assert_eq!(off.status, 204);
    let notice = h.ports().mailer.last_to(&addr("ada")).unwrap();
    assert!(notice.text.contains("Two-step verification was turned off"));
    let r = h.call("POST", "session/resolve", Some(&s), None);
    assert_eq!(r.body["user"]["totp"], false);
    assert_eq!(r.body["user"]["recovery_codes_left"], 0);
    assert_eq!(r.body["session"]["level"], 1);
    let l = h.call(
        "POST",
        "login/password",
        None,
        Some(json!({"email": addr("ada"), "password": PW})),
    );
    assert_eq!(l.body["state"], "signed_in");

    let (_, new_codes) = h.enable_totp(&s);
    assert_eq!(new_codes.len(), 10);
    assert!(old_codes.iter().all(|code| !new_codes.contains(code)));
    let half = h.login(&addr("ada"));
    let old = h.call(
        "POST",
        "login/recovery",
        Some(&half),
        Some(json!({"code": old_codes[0]})),
    );
    assert_eq!(old.code(), "code_invalid");
    h.login_second(&new_codes[0]);
}

#[test]
fn confirming_the_address_signs_nobody_in_and_ends_earlier_sessions() {
    let h = Harness::new(SignupMode::Open);
    let email = addr("ada");
    h.call(
        "POST",
        "signup",
        None,
        Some(json!({"email": email, "name": "Ada", "password": PW})),
    );
    h.call("POST", "email/resend", None, Some(json!({"email": email})));
    let second_link = h.mailed_token(&email);
    let first_link = {
        let sent = h.ports().mailer.sent.borrow();
        let m = sent.iter().find(|m| m.to == email).unwrap();
        let i = m.text.find("token=").unwrap() + 6;
        m.text[i..].split_whitespace().next().unwrap().to_owned()
    };
    assert_ne!(first_link, second_link);
    let user = pollster::block_on(h.ports().store.user_by_email(&email))
        .unwrap()
        .unwrap();
    let (early, early_hash) = crypto::new_token([4; 32]);
    pollster::block_on(h.ports().store.insert_session(&SessionRecord {
        id: "ses_early".into(),
        user_id: user.id,
        epoch: user.epoch,
        token_hash: early_hash,
        stage: kofra_account::model::Stage::Full,
        level: 1,
        step_at: T0,
        created_at: T0,
        last_seen_at: T0,
        expires_at: T0 + 86_400_000,
        ip: None,
        country: None,
        user_agent: String::new(),
    }))
    .unwrap();
    let v = h.call(
        "POST",
        "email/verify",
        None,
        Some(json!({"token": first_link, "password": PW})),
    );
    assert_eq!(v.body, json!({"state": "verified", "what": "address"}));
    assert!(v.body.get("session").is_none(), "a link is never a sign-in");
    assert_eq!(
        h.call("POST", "session/resolve", Some(&early), None).code(),
        "session_invalid",
        "a session from before the confirmation ends with it"
    );
    h.login(&email);
    let other = h.call(
        "POST",
        "email/verify",
        None,
        Some(json!({"token": second_link, "password": PW})),
    );
    assert_eq!(other.code(), "token_invalid", "sibling links are voided");
}

#[test]
fn a_pending_address_change_dies_with_a_password_reset() {
    let h = Harness::new(SignupMode::Invite);
    let s = h.signed_up("ada");
    let intruder = addr("intruder");
    assert_eq!(
        h.call(
            "POST",
            "email/change",
            Some(&s),
            Some(json!({"email": intruder}))
        )
        .status,
        202
    );
    let change_link = h.mailed_token(&intruder);
    h.call(
        "POST",
        "password/forgot",
        None,
        Some(json!({"email": addr("ada")})),
    );
    let reset = h.mailed_token(&addr("ada"));
    let r = h.call(
        "POST",
        "password/reset",
        None,
        Some(json!({"token": reset, "password": "the owner's new passphrase"})),
    );
    assert_eq!(r.status, 200, "{}", r.body);
    let late = h.call(
        "POST",
        "email/verify",
        None,
        Some(json!({"token": change_link})),
    );
    assert_eq!(late.code(), "token_invalid");
}

#[test]
fn a_pending_address_change_dies_with_a_password_change() {
    let h = Harness::new(SignupMode::Invite);
    let s = h.signed_up("ada");
    let intruder = addr("intruder");
    h.call(
        "POST",
        "email/change",
        Some(&s),
        Some(json!({"email": intruder})),
    );
    let change_link = h.mailed_token(&intruder);
    let c = h.call(
        "POST",
        "password/change",
        Some(&s),
        Some(json!({"current": PW, "password": "the owner's new passphrase"})),
    );
    assert_eq!(c.status, 200);
    let late = h.call(
        "POST",
        "email/verify",
        None,
        Some(json!({"token": change_link})),
    );
    assert_eq!(late.code(), "token_invalid");
}

#[test]
fn one_user_cannot_end_another_users_session() {
    let h = Harness::new(SignupMode::Invite);
    let a = h.signed_up("ada");
    let h2 = &h;
    let b = {
        let email = addr("bea");
        let (token, hash) = crypto::new_token([8; 32]);
        h2.ports().store.add_invite(InviteRecord {
            id: "inv_conf_2".into(),
            token_hash: hash,
            email_key: email.clone(),
            created_at: T0,
            expires_at: T0 + MINUTE * 60,
            used_at: None,
        });
        h2.call(
            "POST",
            "signup",
            None,
            Some(json!({"invite": token, "email": email, "name": "Bea", "password": PW})),
        );
        h2.login(&email)
    };
    let b_id = h.call("POST", "session/resolve", Some(&b), None).body["session"]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let d = h.call("DELETE", &format!("sessions/{b_id}"), Some(&a), None);
    assert_eq!(d.code(), "not_found");
    assert_eq!(
        h.call("POST", "session/resolve", Some(&b), None).status,
        200
    );
}

#[test]
fn reauth_asks_for_the_code_when_two_step_is_on() {
    let h = Harness::new(SignupMode::Invite);
    let s = h.signed_up("ada");
    let (secret, _) = h.enable_totp(&s);
    let no_code = h.call("POST", "reauth", Some(&s), Some(json!({"password": PW})));
    assert_eq!(no_code.code(), "code_invalid");
    h.advance(30_000);
    let ok = h.call(
        "POST",
        "reauth",
        Some(&s),
        Some(json!({"password": PW, "code": h.totp_code(&secret, 0)})),
    );
    assert_eq!(ok.status, 200, "{}", ok.body);
}

#[test]
fn turning_two_step_off_ends_other_sessions() {
    let h = Harness::new(SignupMode::Invite);
    let s = h.signed_up("ada");
    let (secret, _) = h.enable_totp(&s);
    let p = h.call(
        "POST",
        "login/password",
        None,
        Some(json!({"email": addr("ada"), "password": PW})),
    );
    h.advance(30_000);
    let other = h
        .call(
            "POST",
            "login/totp",
            Some(&p.token()),
            Some(json!({"code": h.totp_code(&secret, 0)})),
        )
        .token();
    let before = h.stored_session(&other);
    assert_eq!(before.level, 2);
    assert_eq!(h.call("DELETE", "totp", Some(&s), None).status, 204);
    assert_eq!(h.stored_session(&s).epoch, before.epoch + 1);
    assert_eq!(
        h.call("POST", "session/resolve", Some(&other), None).code(),
        "session_invalid"
    );
    assert!(!pollster::block_on(h.ports().store.insert_session(&before)).unwrap());
    assert_eq!(
        h.call("POST", "session/resolve", Some(&other), None).code(),
        "session_invalid"
    );
}

#[test]
fn a_second_step_session_sees_no_workspaces() {
    let h = Harness::new(SignupMode::Invite);
    let s = h.signed_up("ada");
    let w = h.call("POST", "workspaces", Some(&s), Some(json!({"name": "W"})));
    assert_eq!(w.status, 201, "{}", w.body);
    let full = h.call("POST", "session/resolve", Some(&s), None);
    assert_eq!(full.body["workspaces"].as_array().unwrap().len(), 1);
    h.enable_totp(&s);
    let p = h.call(
        "POST",
        "login/password",
        None,
        Some(json!({"email": addr("ada"), "password": PW})),
    );
    let r = h.call("POST", "session/resolve", Some(&p.token()), None);
    assert_eq!(r.body["workspaces"], json!([]));
    assert_eq!(r.body["needs"], "second_step");
}

#[test]
fn ipv6_clients_share_a_throttle_per_64() {
    let h = Harness::new(SignupMode::Invite);
    for i in 0..50 {
        let mut req_ip = format!("2001:db8:1:2::{i:x}");
        if i % 2 == 0 {
            req_ip = format!("2001:db8:1:2:ffff::{i:x}");
        }
        let a = h.send_from(
            &req_ip,
            "POST",
            "login/password",
            Some(json!({"email": addr(&format!("u{i}")), "password": PW})),
        );
        assert_eq!(a.status, 401);
    }
    let blocked = h.send_from(
        "2001:db8:1:2::abcd",
        "POST",
        "login/password",
        Some(json!({"email": addr("z"), "password": PW})),
    );
    assert_eq!(blocked.code(), "rate_limited");
    let other_net = h.send_from(
        "2001:db8:1:3::1",
        "POST",
        "login/password",
        Some(json!({"email": addr("z"), "password": PW})),
    );
    assert_eq!(other_net.code(), "invalid_credentials");
}

#[test]
fn confirming_needs_the_accounts_password_and_keeps_the_link_on_a_miss() {
    let h = Harness::new(SignupMode::Open);
    let email = addr("ada");
    h.call(
        "POST",
        "signup",
        None,
        Some(json!({"email": email, "name": "Ada", "password": PW})),
    );
    let t = h.mailed_token(&email);
    let none = h.call("POST", "email/verify", None, Some(json!({"token": t})));
    assert_eq!(none.code(), "invalid_credentials");
    let wrong = h.call(
        "POST",
        "email/verify",
        None,
        Some(json!({"token": t, "password": "someone else's password"})),
    );
    assert_eq!(wrong.code(), "invalid_credentials");
    let ok = h.call(
        "POST",
        "email/verify",
        None,
        Some(json!({"token": t, "password": PW})),
    );
    assert_eq!(ok.status, 200);
}

#[test]
fn a_password_only_session_cannot_remove_a_new_second_factor() {
    let h = Harness::new(SignupMode::Invite);
    let s1 = h.signed_up("ada");
    let s2 = h.login(&addr("ada"));
    h.enable_totp(&s1);
    let off = h.call("DELETE", "totp", Some(&s2), None);
    assert_eq!(off.code(), "session_invalid");
    assert_eq!(
        h.call("POST", "session/resolve", Some(&s1), None).body["user"]["totp"],
        true
    );
}

#[test]
fn a_session_issued_under_an_old_epoch_is_refused() {
    use kofra_account::model::Stage;
    let h = Harness::new(SignupMode::Invite);
    let s = h.signed_up("ada");
    let me = h.call("POST", "session/resolve", Some(&s), None);
    let user_id = me.body["user"]["id"].as_str().unwrap().to_owned();
    h.call(
        "POST",
        "password/forgot",
        None,
        Some(json!({"email": addr("ada")})),
    );
    let reset = h.mailed_token(&addr("ada"));
    let (late_token, late_hash) = crypto::new_token([3; 32]);
    let epoch_before = pollster::block_on(h.ports().store.user(&user_id))
        .unwrap()
        .unwrap()
        .epoch;
    let (pre_token, pre_hash) = crypto::new_token([2; 32]);
    assert!(
        pollster::block_on(kofra_account::ports::Store::insert_session(
            &h.ports().store,
            &SessionRecord {
                id: "ses_pre".into(),
                user_id: user_id.clone(),
                epoch: epoch_before,
                token_hash: pre_hash,
                stage: Stage::Full,
                level: 1,
                step_at: T0,
                created_at: T0,
                last_seen_at: T0,
                expires_at: T0 + 86_400_000,
                ip: None,
                country: None,
                user_agent: String::new(),
            },
        ))
        .unwrap()
    );
    assert_eq!(
        pollster::block_on(kofra_account::ports::Store::bump_epoch(
            &h.ports().store,
            &user_id,
            epoch_before,
            None,
            T0 + 1,
        ))
        .unwrap(),
        Some(epoch_before + 1)
    );
    assert_eq!(
        h.call("POST", "session/resolve", Some(&pre_token), None)
            .code(),
        "session_invalid"
    );
    assert_eq!(h.stored_session(&pre_token).id, "ses_pre");
    let r = h.call(
        "POST",
        "password/reset",
        None,
        Some(json!({"token": reset, "password": "a brand new pass phrase"})),
    );
    assert_eq!(r.code(), "token_invalid");
    assert!(
        !pollster::block_on(kofra_account::ports::Store::insert_session(
            &h.ports().store,
            &SessionRecord {
                id: "ses_late".into(),
                user_id,
                epoch: epoch_before,
                token_hash: late_hash,
                stage: Stage::Full,
                level: 1,
                step_at: T0,
                created_at: T0,
                last_seen_at: T0,
                expires_at: T0 + 86_400_000,
                ip: None,
                country: None,
                user_agent: String::new(),
            },
        ))
        .unwrap()
    );
    assert_eq!(
        h.call("POST", "session/resolve", Some(&late_token), None)
            .code(),
        "session_invalid"
    );
}

#[test]
fn an_expired_reset_link_never_spends_a_recovery_code() {
    let h = Harness::new(SignupMode::Invite);
    let s = h.signed_up("ada");
    let (_, codes) = h.enable_totp(&s);
    h.call(
        "POST",
        "password/forgot",
        None,
        Some(json!({"email": addr("ada")})),
    );
    let link = h.mailed_token(&addr("ada"));
    h.advance(30 * MINUTE);
    let r = h.call(
        "POST",
        "password/reset",
        None,
        Some(json!({"token": link, "password": "a brand new pass phrase", "code": codes[0]})),
    );
    assert_eq!(r.code(), "token_invalid");
    let me = h.call(
        "POST",
        "session/resolve",
        Some(&h.login_second(&codes[1])),
        None,
    );
    assert_eq!(
        me.body["user"]["recovery_codes_left"], 9,
        "only the code used to sign in now"
    );
}

#[test]
fn idle_devices_are_not_listed() {
    let h = Harness::new(SignupMode::Invite);
    let laptop = h.signed_up("ada");
    h.advance(8 * 24 * 60 * MINUTE);
    let phone = h.login(&addr("ada"));
    let list = h.call("GET", "sessions", Some(&phone), None);
    assert_eq!(list.body["data"].as_array().unwrap().len(), 1);
    assert_eq!(
        h.call("POST", "session/resolve", Some(&laptop), None)
            .code(),
        "session_invalid"
    );
}

#[test]
fn a_gone_tenant_reference_closes_the_workspace() {
    let h = Harness::new(SignupMode::Invite);
    let s = h.signed_up("ada");
    h.ports().tenancy.gone.set(true);
    let w = h.call("POST", "workspaces", Some(&s), Some(json!({"name": "W"})));
    assert_eq!((w.status, w.code()), (503, "service_unavailable"));
    assert_eq!(w.header("Retry-After"), Some("5"));
    assert_eq!(
        h.ports().store.all_workspaces()[0].state,
        kofra_account::model::WorkspaceState::Closed
    );
    let r = h.call("POST", "session/resolve", Some(&s), None);
    assert_eq!(r.body["workspaces"], json!([]), "the slot is free again");
}

#[test]
fn unknown_addresses_cost_the_same_work() {
    let h = Harness::new(SignupMode::Open);
    h.signed_up_by_link("ada");
    let post = |path: &str, body: Value| {
        let writes = h.ports().store.equalised.get();
        let started = std::time::Instant::now();
        h.call("POST", path, None, Some(body));
        (h.ports().store.equalised.get() - writes, started.elapsed())
    };
    let (forgot, _) = post("password/forgot", json!({"email": addr("nobody")}));
    let (resend, _) = post("email/resend", json!({"email": addr("nobody")}));
    let (_, known) = post(
        "login/password",
        json!({"email": addr("ada"), "password": "wrong horse battery"}),
    );
    let (login, unknown) = post(
        "login/password",
        json!({"email": addr("nobody"), "password": PW}),
    );
    let (_, new) = post(
        "signup",
        json!({"email": addr("bob"), "name": "Bob Example", "password": PW}),
    );
    let (signup, taken) = post(
        "signup",
        json!({"email": addr("ada"), "name": "Ada Example", "password": PW}),
    );
    let (invited, _) = post(
        "signup",
        json!({"invite": h.invite(&addr("ada")), "email": addr("ada"), "name": "Ada Example", "password": PW}),
    );
    // A confirming invite also logs the address it confirms.
    assert_eq!((forgot, resend, login, signup, invited), (1, 1, 1, 1, 2));
    assert!(
        unknown * 10 > known,
        "sign-in took {unknown:?} for an unknown address and {known:?} for a known one: \
         same_work_as_a_failed_sign_in must run the Argon2 check"
    );
    assert!(
        taken * 10 > new,
        "sign-up took {taken:?} for a taken address and {new:?} for a new one: \
         a duplicate sign-up must also hash the password"
    );
}

#[test]
fn strangers_elsewhere_cannot_lock_the_owner_out() {
    let h = Harness::new(SignupMode::Invite);
    h.signed_up("ada");
    for _ in 0..12 {
        h.send_from(
            "198.51.100.7",
            "POST",
            "login/password",
            Some(json!({"email": addr("ada"), "password": "guess guess guess"})),
        );
    }
    let blocked = h.send_from(
        "198.51.100.7",
        "POST",
        "login/password",
        Some(json!({"email": addr("ada"), "password": PW})),
    );
    assert_eq!(blocked.code(), "rate_limited");
    let owner = h.call(
        "POST",
        "login/password",
        None,
        Some(json!({"email": addr("ada"), "password": PW})),
    );
    assert_eq!(owner.status, 200, "{}", owner.body);
}

#[test]
fn second_step_codes_are_throttled_per_user() {
    let h = Harness::new(SignupMode::Invite);
    let s = h.signed_up("ada");
    let (secret, _) = h.enable_totp(&s);
    let p = h.call(
        "POST",
        "login/password",
        None,
        Some(json!({"email": addr("ada"), "password": PW})),
    );
    let half = p.token();
    let right = h.totp_code(&secret, 0);
    let wrong = if right == "000000" {
        "111111"
    } else {
        "000000"
    };
    for _ in 0..9 {
        let a = h.call(
            "POST",
            "login/totp",
            Some(&half),
            Some(json!({"code": wrong})),
        );
        assert_eq!(a.code(), "code_invalid");
    }
    h.advance(30_000);
    let blocked = h.call(
        "POST",
        "login/totp",
        Some(&half),
        Some(json!({"code": h.totp_code(&secret, 0)})),
    );
    assert_eq!(blocked.code(), "rate_limited");
    let b = h.signed_up("bea");
    let (b_secret, _) = h.enable_totp(&b);
    let bp = h.call(
        "POST",
        "login/password",
        None,
        Some(json!({"email": addr("bea"), "password": PW})),
    );
    h.advance(30_000);
    let bt = h.call(
        "POST",
        "login/totp",
        Some(&bp.token()),
        Some(json!({"code": h.totp_code(&b_secret, 0)})),
    );
    assert_eq!(bt.status, 200, "{}", bt.body);
}

#[test]
fn a_unicode_variant_of_a_breached_password_is_refused() {
    let h = Harness::new(SignupMode::Open);
    h.ports()
        .breach
        .list
        .borrow_mut()
        .push("caf\u{e9} au lait 2024".into());
    let a = h.call(
        "POST",
        "signup",
        None,
        Some(json!({"email": addr("a"), "name": "A", "password": "cafe\u{301} au lait 2024"})),
    );
    assert_eq!(a.code(), "breached_password");
}

#[test]
fn a_link_that_expires_mid_reset_never_spends_a_recovery_code() {
    let h = Harness::new(SignupMode::Invite);
    let s = h.signed_up("ada");
    let (_, codes) = h.enable_totp(&s);
    h.call(
        "POST",
        "password/forgot",
        None,
        Some(json!({"email": addr("ada")})),
    );
    let link = h.mailed_token(&addr("ada"));
    h.ports().store.expire_link_before_next_write.set(true);
    let r = h.call(
        "POST",
        "password/reset",
        None,
        Some(json!({"token": link, "password": "a brand new pass phrase", "code": codes[0]})),
    );
    assert_eq!(r.code(), "token_invalid");
    let me = h.call("POST", "session/resolve", Some(&s), None);
    assert_eq!(me.body["user"]["recovery_codes_left"], 10);
}

#[test]
fn a_password_change_does_not_renew_the_fresh_step() {
    let h = Harness::new(SignupMode::Invite);
    let s = h.signed_up("ada");
    h.enable_totp(&s);
    h.advance(9 * MINUTE);
    let c = h.call(
        "POST",
        "password/change",
        Some(&s),
        Some(json!({"current": PW, "password": "the owner's new passphrase"})),
    );
    assert_eq!(c.status, 200, "{}", c.body);
    let fresh = c.token();
    h.advance(2 * MINUTE);
    let off = h.call("DELETE", "totp", Some(&fresh), None);
    assert_eq!(off.code(), "step_required");
}

#[test]
fn a_throttled_reset_keeps_its_link() {
    let h = Harness::new(SignupMode::Invite);
    let s = h.signed_up("ada");
    let (secret, _) = h.enable_totp(&s);
    let p = h.call(
        "POST",
        "login/password",
        None,
        Some(json!({"email": addr("ada"), "password": PW})),
    );
    let half = p.token();
    let wrong = if h.totp_code(&secret, 0) == "000000" {
        "111111"
    } else {
        "000000"
    };
    for _ in 0..9 {
        h.call(
            "POST",
            "login/totp",
            Some(&half),
            Some(json!({"code": wrong})),
        );
    }
    h.call(
        "POST",
        "password/forgot",
        None,
        Some(json!({"email": addr("ada")})),
    );
    let link = h.mailed_token(&addr("ada"));
    h.advance(30_000);
    let body = json!({"token": link, "password": "a brand new pass phrase", "code": h.totp_code(&secret, 0)});
    let blocked = h.call("POST", "password/reset", None, Some(body));
    assert_eq!(blocked.code(), "rate_limited");
    h.advance(15 * MINUTE);
    let body = json!({"token": link, "password": "a brand new pass phrase", "code": h.totp_code(&secret, 0)});
    let ok = h.call("POST", "password/reset", None, Some(body));
    assert_eq!(ok.status, 200, "the link is still usable: {}", ok.body);
}

#[test]
fn a_first_second_factor_needs_the_current_password() {
    let h = Harness::new(SignupMode::Invite);
    let s = h.signed_up("ada");
    let b = h.call("POST", "totp/begin", Some(&s), None);
    let secret = b.body["secret"].as_str().unwrap().to_owned();
    assert_eq!(h.stored_session(&s).level, 1);
    let no_pw = h.call(
        "POST",
        "totp/confirm",
        Some(&s),
        Some(json!({"code": h.totp_code(&secret, 0)})),
    );
    assert_eq!(no_pw.code(), "invalid_credentials");
    let wrong = h.call(
        "POST",
        "totp/confirm",
        Some(&s),
        Some(json!({"code": h.totp_code(&secret, 0), "password": "not the password"})),
    );
    assert_eq!(wrong.code(), "invalid_credentials");
    let me = h.call("POST", "session/resolve", Some(&s), None);
    assert_eq!(me.body["user"]["totp"], false);
}

#[test]
fn a_level_two_session_can_confirm_pending_totp_without_a_password() {
    let h = Harness::new(SignupMode::Invite);
    let s = h.signed_up("ada");
    let (secret, _) = h.enable_totp(&s);
    let session = h.stored_session(&s);
    assert_eq!(session.level, 2);
    let store = &h.ports().store;
    let mut rec = store.totp_row(&session.user_id).unwrap();
    rec.enabled = false;
    store.set_totp_row(rec);
    let confirm = h.call(
        "POST",
        "totp/confirm",
        Some(&s),
        Some(json!({"code": h.totp_code(&secret, 0)})),
    );
    assert_eq!(confirm.status, 200, "{}", confirm.body);
    assert!(confirm.body["recovery_codes"].is_null());
}

#[test]
fn a_reset_link_made_before_a_factor_was_added_stops_working() {
    let h = Harness::new(SignupMode::Invite);
    let s = h.signed_up("ada");
    h.call(
        "POST",
        "password/forgot",
        None,
        Some(json!({"email": addr("ada")})),
    );
    let link = h.mailed_token(&addr("ada"));
    let (_, codes) = h.enable_totp(&s);
    let check = h.call(
        "POST",
        "password/reset/check",
        None,
        Some(json!({"token": link})),
    );
    assert_eq!(check.code(), "token_invalid");
    let r = h.call(
        "POST",
        "password/reset",
        None,
        Some(json!({"token": link, "password": "a brand new pass phrase", "code": codes[0]})),
    );
    assert_eq!(r.code(), "token_invalid", "{}", r.body);
    let me = h.call("POST", "session/resolve", Some(&s), None);
    assert_eq!(me.body["user"]["recovery_codes_left"], 10);
    let old = h.call(
        "POST",
        "login/password",
        None,
        Some(json!({"email": addr("ada"), "password": PW})),
    );
    assert_eq!(
        old.body["state"], "second_step",
        "the password did not change"
    );
}

#[test]
fn bodies_over_the_limit_are_refused_on_every_route() {
    let h = Harness::new(SignupMode::Invite);
    let req = kofra_account::handler::Request {
        method: "POST".into(),
        path: "/account/v1/session/resolve".into(),
        headers: vec![],
        body: vec![b' '; kofra_account::handler::MAX_BODY + 1],
        from_console: true,
    };
    let res = pollster::block_on(handle(&h.acc, &req));
    assert_eq!(res.status, 400);
}

fn receipt(id: &str, user_id: &str, at: u64) -> ChallengeRecord {
    ChallengeRecord {
        id: id.into(),
        purpose: ChallengePurpose::Reauth,
        user_id: Some(user_id.into()),
        challenge: [0; 32],
        created_at: at,
        expires_at: at + 1,
    }
}

/// Saves `hashes` as the user's recovery codes, already told of `sev_given`.
fn give_codes(store: &impl Store, session: &SessionRecord, hashes: &[[u8; 32]]) {
    pollster::block_on(async {
        let given = event_of(session, "sev_given", EventKind::RecoveryCodesCreated, T0);
        let saved = store.replace_recovery_codes(hashes, session.epoch, &session.id, &given);
        assert!(saved.await.unwrap());
        store.finish_notice(&given.id).await.unwrap();
    });
}

/// Spends a recovery code the way the user's own session would.
fn use_code(store: &impl Store, user_id: &str, hash: &[u8; 32]) -> bool {
    pollster::block_on(async {
        let session = store.sessions(user_id, T0).await.unwrap().remove(0);
        let code = FactorCode::Recovery { hash: *hash };
        let receipt = receipt(&format!("{hash:?}"), user_id, T0);
        let done = store
            .step_up(&session, &session, &code, None, &receipt)
            .await;
        let saved = store.take_challenge(&receipt.id, receipt.purpose, T0).await;
        done.unwrap() == StepUp::Done && saved.unwrap() == Some(receipt)
    })
}

/// `once` loses one answer only, which the request must then make up for.
fn totp_confirm_survives_outages(once: bool, unused: &[[u8; 32]]) {
    for steps in 0.. {
        let h = Harness::new(SignupMode::Invite);
        let s = h.signed_up("ada");
        let session = h.stored_session(&s);
        let user_id = &session.user_id;
        let store = &h.ports().store;
        give_codes(store, &session, unused);
        let begin = h.call("POST", "totp/begin", Some(&s), None);
        let code = h.totp_code(begin.body["secret"].as_str().unwrap(), 0);
        let confirm = || {
            let body = json!({"code": code, "password": PW});
            h.call("POST", "totp/confirm", Some(&s), Some(body))
        };
        let codes_left = || pollster::block_on(store.recovery_codes_left(user_id)).unwrap();
        let state = || {
            let user = pollster::block_on(store.user(user_id)).unwrap();
            let totp = store.totp_row(user_id).unwrap();
            (user, store.all_sessions(), totp, codes_left())
        };
        let shown = |a: &Answer| a.body["recovery_codes"].as_array().map_or(0, Vec::len);
        let (new, left) = if unused.is_empty() {
            (10, 10)
        } else {
            (0, u32::try_from(unused.len()).unwrap())
        };

        let before = state();
        if once {
            store.fail_once_after(steps);
        } else {
            store.set_outage_after(Some(steps));
        }
        let first = confirm();
        store.set_outage_after(None);
        if first.status == 200 {
            assert_eq!(shown(&first), new);
        } else {
            assert_eq!(first.code(), "service_unavailable", "outage after {steps}");
        }
        let saved = store.totp_row(user_id).unwrap().enabled;
        assert!(
            !(once && saved) || first.status == 200,
            "the codes were saved and nobody saw them; outage after {steps}"
        );
        if !saved {
            assert_eq!(state(), before, "outage after {steps}");
            let retry = confirm();
            assert_eq!((retry.status, shown(&retry)), (200, new), "{}", retry.body);
        }
        assert_eq!(codes_left(), left, "outage after {steps}");

        let saved = state();
        assert_eq!(confirm().code(), "not_found", "the setup is saved once");
        assert_eq!(state(), saved);
        for hash in unused {
            assert!(use_code(store, user_id, hash));
        }
        let again = h.call("POST", "recovery-codes", Some(&s), None);
        assert_eq!(
            shown(&again),
            10,
            "a lost answer is replaced: {}",
            again.body
        );
        if !store.outage_hit() {
            assert_eq!(first.status, 200, "{}", first.body);
            assert!(steps > 0, "the outage never reached the store");
            return;
        }
    }
}

#[test]
fn turning_on_totp_saves_its_first_codes_or_nothing_in_an_outage() {
    totp_confirm_survives_outages(false, &[]);
    totp_confirm_survives_outages(true, &[]);
}

#[test]
fn turning_on_totp_keeps_unused_codes_in_an_outage() {
    totp_confirm_survives_outages(false, &[[1; 32], [2; 32]]);
    totp_confirm_survives_outages(true, &[[1; 32], [2; 32]]);
}

#[test]
fn totp_setup_shows_and_logs_only_codes_it_saved() {
    let setup = |old: &[([u8; 32], bool)]| {
        let h = Harness::new(SignupMode::Invite);
        let s = h.signed_up("ada");
        let session = h.stored_session(&s);
        let id = session.user_id.clone();
        let store = &h.ports().store;
        let hashes: Vec<[u8; 32]> = old.iter().map(|(c, _)| *c).collect();
        give_codes(store, &session, &hashes);
        for (code, _) in old.iter().filter(|(_, used)| *used) {
            assert!(use_code(store, &id, code));
        }
        let begin = h.call("POST", "totp/begin", Some(&s), None);
        let code = h.totp_code(begin.body["secret"].as_str().unwrap(), 0);
        let body = json!({"code": code, "password": PW});
        let answer = h.call("POST", "totp/confirm", Some(&s), Some(body));
        assert_eq!(answer.status, 200, "{}", answer.body);
        (h, id, answer)
    };
    let (_, user_id, plain) = setup(&[]);
    let proposed: Vec<[u8; 32]> = plain.body["recovery_codes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| recovery::normalise(c.as_str().unwrap()).unwrap())
        .map(|c| crypto::Keys::derive(&[42; 32]).recovery_hash(&user_id, &c))
        .collect();
    let (same, other) = (proposed[0], [1; 32]);
    let cases = [
        ("no old code", vec![]),
        ("disjoint", vec![(other, false)]),
        (
            "overlap with an unused code",
            vec![(same, false), (other, false)],
        ),
        (
            "overlap with a used code",
            vec![(same, true), (other, false)],
        ),
        ("all used", vec![(other, true)]),
        ("all used, overlap", vec![(same, true), (other, true)]),
    ];
    for (case, old) in cases {
        let (h, id, answer) = setup(&old);
        assert_eq!(id, user_id);
        let unused: Vec<[u8; 32]> = old.iter().filter(|(_, u)| !u).map(|(c, _)| *c).collect();
        let saves = unused.is_empty();
        let (shown, stored) = if saves {
            (&plain.body["recovery_codes"], &proposed)
        } else {
            (&Value::Null, &unused)
        };
        assert_eq!(&answer.body["recovery_codes"], shown, "{case}");
        let store = &h.ports().store;
        let events = pollster::block_on(store.events(&id, 50)).unwrap();
        let new = |e: &&SecurityEvent| e.id != "sev_given";
        let count = |kind| events.iter().filter(new).filter(|e| e.kind == kind).count();
        assert_eq!(
            count(EventKind::RecoveryCodesCreated),
            usize::from(saves),
            "{case}"
        );
        assert_eq!(count(EventKind::TotpEnabled), 1, "{case}");
        let left = || pollster::block_on(store.recovery_codes_left(&id)).unwrap() as usize;
        assert_eq!(left(), stored.len(), "{case}");
        for code in stored {
            assert!(use_code(store, &id, code), "{case}");
        }
    }
}

#[test]
fn a_stale_epoch_bump_leaves_the_user_and_keep_session_unchanged() {
    let h = Harness::new(SignupMode::Invite);
    let token = h.signed_up("ada");
    let session = h.stored_session(&token);
    let store = &h.ports().store;
    pollster::block_on(async {
        let epoch = store
            .bump_epoch(&session.user_id, session.epoch, Some(&session.id), T0 + 1)
            .await
            .unwrap()
            .unwrap();
        let user = store.user(&session.user_id).await.unwrap().unwrap();
        assert_eq!(user.epoch, epoch);
        assert_eq!(user.updated_at, T0 + 1);
        assert_eq!(h.stored_session(&token).epoch, epoch);
        assert_eq!(
            store
                .bump_epoch(&session.user_id, session.epoch, Some(&session.id), T0 + 2)
                .await
                .unwrap(),
            None
        );
        assert_eq!(store.user(&session.user_id).await.unwrap().unwrap(), user);
        assert_eq!(h.stored_session(&token).epoch, epoch);
    });
}

#[test]
fn totp_confirmation_loses_an_epoch_race_after_fresh() {
    let h = Harness::new(SignupMode::Invite);
    let token = h.signed_up("ada");
    let session = h.stored_session(&token);
    let store = &h.ports().store;
    let begin = h.call("POST", "totp/begin", Some(&token), None);
    assert_eq!(begin.status, 200);
    let pending = store.totp_row(&session.user_id).unwrap();
    let mail_count = h.ports().mailer.sent.borrow().len();
    store.raise_epoch_before_next_write.set(true);
    let confirm = h.call(
        "POST",
        "totp/confirm",
        Some(&token),
        Some(
            json!({"code": h.totp_code(begin.body["secret"].as_str().unwrap(), 0), "password": PW}),
        ),
    );
    assert_eq!(confirm.code(), "session_invalid");
    assert!(confirm.body.get("recovery_codes").is_none());
    assert_eq!(store.totp_row(&session.user_id).unwrap(), pending);
    assert_eq!(
        pollster::block_on(store.recovery_codes_left(&session.user_id)).unwrap(),
        0
    );
    assert_eq!(h.ports().mailer.sent.borrow().len(), mail_count);
    assert_eq!(
        pollster::block_on(store.user(&session.user_id))
            .unwrap()
            .unwrap()
            .epoch,
        session.epoch + 1
    );
    assert_eq!(h.stored_session(&token).epoch, session.epoch);
    assert!(!store.raise_epoch_before_next_write.get());
}

#[test]
fn totp_disabling_loses_an_epoch_race_after_fresh() {
    let h = Harness::new(SignupMode::Invite);
    let token = h.signed_up("ada");
    let (_, codes) = h.enable_totp(&token);
    let session = h.stored_session(&token);
    let store = &h.ports().store;
    let enabled = store.totp_row(&session.user_id).unwrap();
    store.raise_epoch_before_next_write.set(true);
    let answer = h.call("DELETE", "totp", Some(&token), None);
    assert_eq!(answer.code(), "session_invalid");
    assert_eq!(store.totp_row(&session.user_id).unwrap(), enabled);
    assert_eq!(
        pollster::block_on(store.recovery_codes_left(&session.user_id)).unwrap(),
        codes.len() as u32
    );
    h.login_second(&codes[0]);
}

#[test]
fn totp_begin_loses_an_epoch_race_after_fresh() {
    let h = Harness::new(SignupMode::Invite);
    let token = h.signed_up("ada");
    let session = h.stored_session(&token);
    let store = &h.ports().store;
    store.raise_epoch_before_next_write.set(true);
    let answer = h.call("POST", "totp/begin", Some(&token), None);
    assert_eq!(answer.code(), "session_invalid");
    assert!(store.totp_row(&session.user_id).is_none());
}

#[test]
fn beginning_totp_in_the_store_preserves_an_enabled_record() {
    let h = Harness::new(SignupMode::Invite);
    let token = h.signed_up("ada");
    h.enable_totp(&token);
    let session = h.stored_session(&token);
    let store = &h.ports().store;
    let enabled = store.totp_row(&session.user_id).unwrap();
    let mut pending = enabled.clone();
    pending.enabled = false;
    pending.last_step = 0;
    assert!(!pollster::block_on(store.begin_totp(&pending, session.epoch, &session.id)).unwrap());
    assert_eq!(store.totp_row(&session.user_id).unwrap(), enabled);
}

#[test]
fn recovery_code_regeneration_loses_an_epoch_race_after_fresh() {
    let h = Harness::new(SignupMode::Invite);
    let token = h.signed_up("ada");
    let (_, codes) = h.enable_totp(&token);
    let store = &h.ports().store;
    store.raise_epoch_before_next_write.set(true);
    let answer = h.call("POST", "recovery-codes", Some(&token), None);
    assert_eq!(answer.code(), "session_invalid");
    assert!(answer.body.get("recovery_codes").is_none());
    h.login_second(&codes[0]);
}

#[test]
fn credential_writes_reject_stale_foreign_and_missing_keep_sessions() {
    let h = Harness::new(SignupMode::Invite);
    let token = h.signed_up("ada");
    let old = h.stored_session(&token);
    let current = h.stored_session(&h.login(&addr("ada")));
    let foreign = h.stored_session(&h.signed_up("bea"));
    let store = &h.ports().store;
    let begin = h.call("POST", "totp/begin", Some(&token), None);
    assert_eq!(begin.status, 200);
    let pending = store.totp_row(&old.user_id).unwrap();

    pollster::block_on(async {
        let epoch = store
            .bump_epoch(&old.user_id, old.epoch, Some(&current.id), T0)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            store
                .bump_epoch(&foreign.user_id, foreign.epoch, Some(&foreign.id), T0)
                .await
                .unwrap(),
            Some(epoch)
        );

        let hash = [1; 32];
        let created = event_of(&old, "sev_0", EventKind::RecoveryCodesCreated, T0);
        assert!(
            store
                .replace_recovery_codes(&[hash], epoch, &current.id, &created)
                .await
                .unwrap()
        );
        let user = store.user(&old.user_id).await.unwrap().unwrap();
        let sessions = store.all_sessions();
        let added = added_to(&old, EventKind::TotpEnabled, T0 + 1);
        let removed = event_of(&old, "sev_1", EventKind::TotpDisabled, T0);
        let used = event_of(&old, "sev_2", EventKind::RecoveryCodeUsed, T0 + 1);
        let changed = event_of(&old, "sev_3", EventKind::PasswordChanged, T0 + 1);
        let events = store.events(&old.user_id, 100).await.unwrap();
        for keep in [old.id.as_str(), foreign.id.as_str(), "missing"] {
            assert_eq!(
                store
                    .bump_epoch(&old.user_id, epoch, Some(keep), T0 + 1)
                    .await
                    .unwrap(),
                None,
                "bump with {keep}"
            );
            assert_eq!(
                store
                    .enable_totp(&pending, totp::step(T0), &[[2; 32]], epoch, keep, &added)
                    .await
                    .unwrap(),
                None,
                "enable with {keep}"
            );
            assert_eq!(
                store.disable_totp(epoch, keep, &removed).await.unwrap(),
                None,
                "disable with {keep}"
            );
            let from = SessionRecord {
                id: keep.to_owned(),
                epoch,
                ..old.clone()
            };
            let code = FactorCode::Recovery { hash };
            assert_eq!(
                store
                    .step_up(
                        &from,
                        &from,
                        &code,
                        Some(&used),
                        &receipt("chl_1", &from.user_id, T0 + 1)
                    )
                    .await
                    .unwrap(),
                StepUp::SessionEnded,
                "step up with {keep}"
            );
            assert!(
                !store
                    .change_password(&from, &from, "new hash", &changed)
                    .await
                    .unwrap(),
                "change the password with {keep}"
            );
            assert_eq!(store.user(&old.user_id).await.unwrap().unwrap(), user);
            assert_eq!(store.all_sessions(), sessions);
            assert_eq!(store.totp_row(&old.user_id).unwrap(), pending);
            assert_eq!(store.recovery_codes_left(&old.user_id).await.unwrap(), 1);
            assert_eq!(store.events(&old.user_id, 100).await.unwrap(), events);
        }
    });
}

#[test]
fn a_session_touch_cannot_undo_an_epoch_restamp() {
    let h = Harness::new(SignupMode::Invite);
    let token = h.signed_up("ada");
    let mut old = h.stored_session(&token);
    let store = &h.ports().store;
    pollster::block_on(async {
        assert_eq!(
            store
                .bump_epoch(&old.user_id, old.epoch, Some(&old.id), T0 + 1)
                .await
                .unwrap(),
            Some(old.epoch + 1)
        );
        old.last_seen_at = T0 + 2;
        assert!(!store.update_session(&old).await.unwrap());
    });
    let keep = h.stored_session(&token);
    assert_ne!(keep.last_seen_at, old.last_seen_at);
    assert_eq!(keep.epoch, old.epoch + 1);
    assert_eq!(
        h.call("POST", "session/resolve", Some(&token), None).status,
        200
    );
}

#[test]
fn disabling_totp_in_the_store_removes_the_record_and_all_codes() {
    let h = Harness::new(SignupMode::Invite);
    let token = h.signed_up("ada");
    h.enable_totp(&token);
    let session = h.stored_session(&token);
    let removed = event_of(&session, "sev_1", EventKind::TotpDisabled, T0);
    let store = &h.ports().store;
    pollster::block_on(async {
        assert_eq!(
            store
                .disable_totp(session.epoch - 1, &session.id, &removed)
                .await
                .unwrap(),
            None
        );
        assert!(store.totp_row(&session.user_id).unwrap().enabled);
        assert_eq!(
            store.recovery_codes_left(&session.user_id).await.unwrap(),
            10
        );
        assert_eq!(
            store
                .disable_totp(session.epoch, &session.id, &removed)
                .await
                .unwrap(),
            Some((session.epoch + 1, true))
        );
        assert!(store.totp_row(&session.user_id).is_none());
        assert_eq!(
            store.recovery_codes_left(&session.user_id).await.unwrap(),
            0
        );
        let keep = h.stored_session(&token);
        assert_eq!((keep.epoch, keep.level), (session.epoch + 1, 1));
    });
}

#[test]
fn taking_a_stale_reset_link_leaves_it_unused() {
    let h = Harness::new(SignupMode::Invite);
    let session = h.stored_session(&h.signed_up("ada"));
    h.call(
        "POST",
        "password/forgot",
        None,
        Some(json!({"email": addr("ada")})),
    );
    let hash = crypto::token_hash(&h.mailed_token(&addr("ada")));
    let store = &h.ports().store;
    pollster::block_on(async {
        let link = store
            .email_token(&hash, Purpose::Reset, T0)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(link.epoch, session.epoch);
        assert!(
            store
                .bump_epoch(&session.user_id, session.epoch, None, T0)
                .await
                .unwrap()
                .is_some()
        );
        assert!(
            store
                .take_email_token(&hash, Purpose::Reset, T0)
                .await
                .unwrap()
                .is_none()
        );
        let still_unused = store
            .email_token(&hash, Purpose::Reset, T0)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(still_unused.used_at, None);
    });
}

#[test]
fn a_late_tenant_write_leaves_a_closed_workspace_alone() {
    let h = Harness::new(SignupMode::Invite);
    let s = h.signed_up("ada");
    h.ports().tenancy.gone.set(true);
    h.call(
        "POST",
        "workspaces",
        Some(&s),
        Some(json!({"name": "Closed"})),
    );
    let store = &h.ports().store;
    let before = store.all_workspaces().pop().unwrap();
    assert_eq!(before.state, WorkspaceState::Closed);
    pollster::block_on(store.set_tenant(&before.id, "late")).unwrap();
    assert_eq!(store.all_workspaces(), vec![before]);
}

#[test]
fn a_late_close_leaves_an_active_workspace_alone() {
    let h = Harness::new(SignupMode::Invite);
    let s = h.signed_up("ada");
    h.call(
        "POST",
        "workspaces",
        Some(&s),
        Some(json!({"name": "Active"})),
    );
    let store = &h.ports().store;
    let before = store.all_workspaces().pop().unwrap();
    assert_eq!(before.state, WorkspaceState::Active);
    pollster::block_on(store.close_workspace(&before.id)).unwrap();
    assert_eq!(store.all_workspaces(), vec![before]);
}

#[test]
fn only_the_checked_pending_secret_is_enabled() {
    let h = Harness::new(SignupMode::Invite);
    let s = h.signed_up("ada");
    let session = h.stored_session(&s);
    let begin = h.call("POST", "totp/begin", Some(&s), None);
    assert_eq!(begin.status, 200);
    let store = &h.ports().store;
    let pending = store.totp_row(&session.user_id).unwrap();
    let mut other = pending.clone();
    other.sealed = vec![1, 2, 3];
    store.set_totp_row(other.clone());
    assert_eq!(
        pollster::block_on(store.enable_totp(
            &pending,
            totp::step(T0),
            &[[1; 32]],
            session.epoch,
            &session.id,
            &added_to(&session, EventKind::TotpEnabled, T0),
        ))
        .unwrap(),
        None
    );
    assert_eq!(store.totp_row(&session.user_id).unwrap(), other);
}

#[test]
fn a_stale_session_copy_cannot_put_back_a_level_it_lost() {
    let h = Harness::new(SignupMode::Invite);
    let s = h.signed_up("ada");
    h.enable_totp(&s);
    let read = h.stored_session(&s);
    assert_eq!(read.level, 2);
    let store = &h.ports().store;
    let removed = event_of(&read, "sev_1", EventKind::TotpDisabled, T0);
    pollster::block_on(store.disable_totp(read.epoch, &read.id, &removed))
        .unwrap()
        .unwrap();
    let mut stale = read.clone();
    stale.step_at = T0 + 5;
    assert!(!pollster::block_on(store.update_session(&stale)).unwrap());
    let now = h.stored_session(&s);
    assert_eq!(now.level, 1);
    assert_eq!(now.epoch, read.epoch + 1);
}

#[test]
fn a_reauth_that_loses_to_a_factor_removal_answers_session_invalid() {
    let h = Harness::new(SignupMode::Invite);
    let s = h.signed_up("ada");
    let (secret, _) = h.enable_totp(&s);
    h.advance(30_000);
    let before = h.stored_session(&s);
    h.ports().store.restamp_before_next_session_update.set(true);
    let r = h.call(
        "POST",
        "reauth",
        Some(&s),
        Some(json!({"password": PW, "code": h.totp_code(&secret, 0)})),
    );
    assert_eq!(r.code(), "session_invalid", "{}", r.body);
    let after = h.stored_session(&s);
    assert_eq!(after.level, 1);
    assert_eq!(after.step_at, before.step_at);
}

#[test]
fn a_touch_writes_only_the_time() {
    let h = Harness::new(SignupMode::Invite);
    let s = h.signed_up("ada");
    let read = h.stored_session(&s);
    let store = &h.ports().store;
    let mut fresh = read.clone();
    fresh.level = 2;
    fresh.step_at = read.step_at + 1_000;
    assert!(pollster::block_on(store.update_session(&fresh)).unwrap());
    assert!(
        pollster::block_on(store.touch_session(&read.id, read.epoch, read.last_seen_at + 7))
            .unwrap()
    );
    let now = h.stored_session(&s);
    assert_eq!((now.level, now.step_at), (2, fresh.step_at));
    assert_eq!(now.last_seen_at, read.last_seen_at + 7);
    assert!(pollster::block_on(store.update_session(&fresh)).unwrap());
    assert!(
        pollster::block_on(store.touch_session(&read.id, read.epoch, read.last_seen_at)).unwrap()
    );
    assert_eq!(
        h.stored_session(&s).last_seen_at,
        read.last_seen_at + 7,
        "a write from an older read never moves the time back"
    );
    assert!(!pollster::block_on(store.touch_session(&read.id, read.epoch + 1, 1)).unwrap());
}

#[test]
fn a_session_touch_goes_through_the_time_only_write() {
    let h = Harness::new(SignupMode::Invite);
    let s = h.signed_up("ada");
    h.enable_totp(&s);
    let before = h.stored_session(&s);
    h.advance(2 * 60 * 60_000);
    h.ports().store.restamp_before_next_session_update.set(true);
    let r = h.call("POST", "session/resolve", Some(&s), None);
    assert_eq!(r.status, 200, "{}", r.body);
    assert!(h.ports().store.restamp_before_next_session_update.get());
    let after = h.stored_session(&s);
    assert_eq!((after.level, after.epoch), (before.level, before.epoch));
    assert!(after.last_seen_at > before.last_seen_at);
    h.ports()
        .store
        .restamp_before_next_session_update
        .set(false);
}

fn fixture_addr(local: &str) -> String {
    format!(
        "{local}{}{}",
        '@',
        kofra_account::email::FIXTURE_DOMAIN
    )
}

#[test]
fn a_smoke_fixture_needs_its_invite_in_every_mode_is_verified_and_gets_no_mail() {
    for mode in [SignupMode::Invite, SignupMode::Open] {
        let h = Harness::new(mode);
        let email = fixture_addr("smoke-1");
        let body = |invite: Option<&str>, to: &str| {
            let mut b = json!({"email": to, "name": "Release smoke", "password": PW});
            if let Some(i) = invite {
                b["invite"] = json!(i);
            }
            Some(b)
        };
        let none = h.call("POST", "signup", None, body(None, &email));
        assert_eq!(none.code(), "invite_invalid", "{mode:?}: no invite");
        let other = h.invite(&fixture_addr("smoke-2"));
        let wrong = h.call("POST", "signup", None, body(Some(&other), &email));
        assert_eq!(wrong.code(), "invite_invalid", "{mode:?}: another address");
        let inv = h.invite(&email);
        let ok = h.call("POST", "signup", None, body(Some(&inv), &email));
        assert_eq!(ok.status, 202, "{}", ok.body);
        let again = h.call("POST", "signup", None, body(Some(&inv), &email));
        assert_eq!(again.code(), "invite_invalid", "{mode:?}: an invite works once");
        let s = h.login(&email);
        let w = h.call("POST", "workspaces", Some(&s), Some(json!({"name": "Smoke"})));
        assert_eq!(w.status, 201, "{}", w.body);
        let forgot = h.call("POST", "password/forgot", None, Some(json!({"email": email})));
        assert_eq!(forgot.status, 202, "{}", forgot.body);
        h.enable_totp(&s);
        assert_eq!(h.call("DELETE", "totp", Some(&s), None).status, 204);
        assert!(
            h.ports().mailer.sent.borrow().is_empty(),
            "{mode:?}: no mail at all"
        );
        let out = h.call(
            "POST",
            "email/change",
            Some(&s),
            Some(json!({"email": addr("smoke")})),
        );
        assert_eq!(out.code(), "invalid_email");
        let real = h.signed_up("ada");
        let into = h.call(
            "POST",
            "email/change",
            Some(&real),
            Some(json!({"email": fixture_addr("ada")})),
        );
        assert_eq!(into.code(), "invalid_email");
    }
}

#[test]
fn only_a_smoke_invite_creates_a_fixture() {
    let h = Harness::new(SignupMode::Invite);
    let email = fixture_addr("smoke-legacy");
    let legacy = h.invite_with_id(&email, "inv_0123456789abcdef0123456789abcdef");
    let r = h.call(
        "POST",
        "signup",
        None,
        Some(json!({"invite": legacy, "email": email, "name": "Legacy", "password": PW})),
    );
    assert_eq!(r.code(), "invite_invalid");
}

#[test]
fn a_pending_email_change_link_cannot_move_an_account_into_or_out_of_the_fixture_domain() {
    let h = Harness::new(SignupMode::Invite);
    let s = h.signed_up("ada");
    let user = h.call("POST", "session/resolve", Some(&s), None).body["user"]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let stored = pollster::block_on(h.ports().store.user(&user))
        .unwrap()
        .unwrap();
    let (token, hash) = crypto::new_token([9; 32]);
    pollster::block_on(h.ports().store.insert_email_token(
        &kofra_account::model::EmailToken {
            token_hash: hash,
            purpose: Purpose::EmailChange,
            user_id: user.clone(),
            email: fixture_addr("ada"),
            epoch: stored.epoch,
            created_at: T0,
            expires_at: T0 + 60 * MINUTE,
            used_at: None,
        },
        None,
    ))
    .unwrap();
    let v = h.call("POST", "email/verify", None, Some(json!({"token": token})));
    assert_eq!(v.code(), "token_invalid");
    let r = h.call("POST", "session/resolve", Some(&s), None);
    assert_eq!(r.body["user"]["email"], addr("ada"));

    let fixture = fixture_addr("smoke-out");
    let inv = h.invite(&fixture);
    let up = h.call(
        "POST",
        "signup",
        None,
        Some(json!({"invite": inv, "email": fixture, "name": "Smoke", "password": PW})),
    );
    assert_eq!(up.status, 202, "{}", up.body);
    let fs = h.login(&fixture);
    let fid = h.call("POST", "session/resolve", Some(&fs), None).body["user"]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let fstored = pollster::block_on(h.ports().store.user(&fid))
        .unwrap()
        .unwrap();
    let (token, hash) = crypto::new_token([10; 32]);
    pollster::block_on(
        h.ports().store.insert_email_token(
            &kofra_account::model::EmailToken {
                token_hash: hash,
                purpose: Purpose::EmailChange,
                user_id: fid.clone(),
                email: addr("smoke-out"),
                epoch: fstored.epoch,
                created_at: T0,
                expires_at: T0 + 60 * MINUTE,
                used_at: None,
            },
            None,
        ),
    )
    .unwrap();
    let v = h.call("POST", "email/verify", None, Some(json!({"token": token})));
    assert_eq!(v.code(), "token_invalid");
    let r = h.call("POST", "session/resolve", Some(&fs), None);
    assert_eq!(r.body["user"]["email"], fixture);
}

#[test]
fn a_smoke_fixture_invite_expires() {
    let h = Harness::new(SignupMode::Invite);
    let email = fixture_addr("smoke-late");
    let inv = h.invite(&email);
    h.advance(7 * 24 * 60 * MINUTE);
    let late = h.call(
        "POST",
        "signup",
        None,
        Some(json!({"invite": inv, "email": email, "name": "Late", "password": PW})),
    );
    assert_eq!(late.code(), "invite_invalid");
}

#[test]
fn disabling_totp_before_confirming_returns_not_found_and_sends_no_notice() {
    let h = Harness::new(SignupMode::Invite);
    let s = h.signed_up("ada");
    let before_epoch = h.stored_session(&s).epoch;
    let begin = h.call("POST", "totp/begin", Some(&s), None);
    assert_eq!(begin.status, 200, "{}", begin.body);
    let mail_before = h.ports().mailer.sent.borrow().len();

    let del = h.call("DELETE", "totp", Some(&s), None);
    assert_eq!(del.code(), "not_found", "{}", del.body);
    assert_eq!(h.stored_session(&s).epoch, before_epoch);
    assert_eq!(h.ports().mailer.sent.borrow().len(), mail_before);
}

#[test]
fn revoked_session_loses_race_on_profile_email_totp_codes_and_workspace() {
    let h = Harness::new(SignupMode::Invite);
    let s = h.signed_up("ada");
    let (_, codes) = h.enable_totp(&s);
    let store = &h.ports().store;

    store.race_next_session_delete.set(true);
    let r = h.call(
        "PATCH",
        "profile",
        Some(&s),
        Some(json!({"name": "Hijacked"})),
    );
    assert_eq!(r.code(), "session_invalid", "{}", r.body);

    let s = h.login_second(&codes[0]);
    let mail_before = h.ports().mailer.sent.borrow().len();
    store.race_next_session_delete.set(true);
    let r = h.call(
        "POST",
        "email/change",
        Some(&s),
        Some(json!({"email": addr("moved")})),
    );
    assert_eq!(r.code(), "session_invalid", "{}", r.body);
    assert_eq!(h.ports().mailer.sent.borrow().len(), mail_before);

    let s = h.login_second(&codes[1]);
    store.race_next_session_delete.set(true);
    let r = h.call("POST", "recovery-codes", Some(&s), None);
    assert_eq!(r.code(), "session_invalid", "{}", r.body);

    let s = h.login_second(&codes[2]);
    store.race_next_session_delete.set(true);
    let r = h.call(
        "POST",
        "workspaces",
        Some(&s),
        Some(json!({"name": "Late"})),
    );
    assert_eq!(r.code(), "session_invalid", "{}", r.body);
    assert!(store.all_workspaces().is_empty());

    let h2 = Harness::new(SignupMode::Invite);
    let s2 = h2.signed_up("bea");
    let u2 = h2.stored_session(&s2).user_id;
    h2.ports().store.race_next_session_delete.set(true);
    let r = h2.call("POST", "totp/begin", Some(&s2), None);
    assert_eq!(r.code(), "session_invalid", "{}", r.body);
    assert!(h2.ports().store.totp_row(&u2).is_none());
}

#[test]
fn password_login_and_reauth_refuse_stale_user_epoch() {
    let h = Harness::new(SignupMode::Invite);
    let _s = h.signed_up("ada");
    let before = h.ports().store.all_sessions().len();
    h.ports().store.raise_epoch_before_next_write.set(true);
    let login = h.call(
        "POST",
        "login/password",
        None,
        Some(json!({"email": addr("ada"), "password": PW})),
    );
    assert_eq!(login.code(), "invalid_credentials", "{}", login.body);
    assert_eq!(h.ports().store.all_sessions().len(), before);

    let h2 = Harness::new(SignupMode::Invite);
    let s2 = h2.signed_up("bea");
    h2.advance(11 * MINUTE);
    h2.ports().store.raise_epoch_before_next_write.set(true);
    let reauth = h2.call("POST", "reauth", Some(&s2), Some(json!({"password": PW})));
    assert_eq!(reauth.code(), "session_invalid", "{}", reauth.body);
}

#[test]
fn duplicate_invites_for_one_email_are_all_retired_on_signup() {
    let h = Harness::new(SignupMode::Invite);
    let email = addr("double");
    let inv1 = h.invite(&email);
    let (inv2, hash2) = crypto::new_token([77; 32]);
    h.ports().store.add_invite(InviteRecord {
        id: "inv_second".into(),
        token_hash: hash2,
        email_key: email.clone(),
        created_at: T0,
        expires_at: T0 + 60 * MINUTE,
        used_at: None,
    });
    let up = h.call(
        "POST",
        "signup",
        None,
        Some(json!({"invite": inv1, "email": email, "name": "Ada", "password": PW})),
    );
    assert_eq!(up.status, 202, "{}", up.body);
    let s = h.login(&email);
    let moved = addr("double-moved");
    assert_eq!(
        h.call(
            "POST",
            "email/change",
            Some(&s),
            Some(json!({"email": moved})),
        )
        .status,
        202
    );
    let link = h.mailed_token(&moved);
    assert_eq!(
        h.call("POST", "email/verify", None, Some(json!({"token": link})))
            .status,
        200
    );
    let reuse = h.call(
        "POST",
        "signup",
        None,
        Some(json!({"invite": inv2, "email": email, "name": "Clone", "password": PW})),
    );
    assert_eq!(reuse.code(), "invite_invalid", "{}", reuse.body);
}

#[test]
fn workspace_creation_returns_setting_up_when_provisioning_hits_transient_outage() {
    let h = Harness::new(SignupMode::Invite);
    let s = h.signed_up("ada");
    h.ports().tenancy.fail_next.set(1);
    let res = h.call(
        "POST",
        "workspaces",
        Some(&s),
        Some(json!({"name": "Alpha"})),
    );
    assert_eq!(res.status, 201, "{}", res.body);
    assert_eq!(res.body["state"], "setting_up");
    assert_eq!(h.ports().store.all_workspaces().len(), 1);

    let mut saw_503_after_save = 0;
    let mut saw_201_setting_up = 0;
    for steps in 0.. {
        let h = Harness::new(SignupMode::Invite);
        let s = h.signed_up("bea");
        h.ports().store.set_outage_after(Some(steps));
        let res = h.call(
            "POST",
            "workspaces",
            Some(&s),
            Some(json!({"name": "Beta"})),
        );
        h.ports().store.set_outage_after(None);
        let saved = h.ports().store.all_workspaces();
        if saved.is_empty() {
            assert_eq!(res.code(), "service_unavailable", "outage after {steps}");
        } else if res.status == 503 {
            saw_503_after_save += 1;
            assert!(
                saw_503_after_save <= 1,
                "at most the lost commit response may answer 503 (outage after {steps}): {}",
                res.body
            );
        } else {
            assert_eq!(res.status, 201, "outage after {steps}: {}", res.body);
            assert_eq!(saved.len(), 1);
            if res.body["state"] == "setting_up" {
                saw_201_setting_up += 1;
            }
            if res.body["state"] == "active" {
                assert!(saw_201_setting_up >= 1, "no provisioning outage hit");
                return;
            }
        }
    }
}

/// Creates a workspace while one step of the store fails, each step in turn. An
/// error must mean that nothing was saved, or the caller's retry makes a second
/// workspace and uses up the limit.
#[test]
fn a_retried_workspace_creation_makes_one_workspace() {
    for step in 0.. {
        let h = Harness::new(SignupMode::Invite);
        let s = h.signed_up("ada");
        let create = || {
            let body = json!({"name": "Photos"});
            h.call("POST", "workspaces", Some(&s), Some(body))
        };
        h.ports().store.fail_once_after(step);
        let mut answer = create();
        h.ports().store.set_outage_after(None);
        if answer.status != 201 {
            assert_eq!(answer.code(), "service_unavailable", "step {step}");
            answer = create();
        }
        assert_eq!(answer.status, 201, "step {step}: {}", answer.body);
        let saved = h.ports().store.all_workspaces();
        assert_eq!(saved.len(), 1, "step {step} failed: {saved:?}");
        assert_eq!(answer.body["id"], saved[0].id, "step {step}");
        if !h.ports().store.outage_hit() {
            assert!(step > 0, "the outage never reached the store");
            return;
        }
    }
}

/// The first answer never reaches the person, whatever it was, while the store
/// goes down for good at each step in turn. The same form is then sent again.
#[test]
fn a_form_sent_again_after_its_answer_is_lost_makes_one_workspace() {
    let mut saved_before_retry = 0;
    for step in 0.. {
        let h = Harness::new(SignupMode::Invite);
        let s = h.signed_up("ada");
        h.ports().store.set_outage_after(Some(step));
        drop(h.create_workspace(&s, &["form-1"], "Photos"));
        let hit = h.ports().store.outage_hit();
        h.ports().store.set_outage_after(None);
        saved_before_retry += h.ports().store.all_workspaces().len();

        let answer = h.create_workspace(&s, &["form-1"], "Photos");
        assert_eq!(answer.status, 201, "step {step}: {}", answer.body);
        // Provisioning that failed is due again after its retry delay.
        h.advance(DAY_MS);
        pollster::block_on(h.acc.retry_provisioning(10)).unwrap();
        let saved = h.ports().store.all_workspaces();
        assert_eq!(saved.len(), 1, "step {step}: {saved:?}");
        assert_eq!(answer.body["id"], saved[0].id, "step {step}");
        assert_eq!(saved[0].state, WorkspaceState::Active, "step {step}");
        assert_eq!(h.ports().tenancy.tenants.borrow().len(), 1, "step {step}");
        if !hit {
            assert!(step > 0, "the outage never reached the store");
            break;
        }
    }
    assert!(saved_before_retry > 1, "no outage came after the save");
}

#[test]
fn only_the_same_form_of_the_same_person_finds_its_workspace() {
    let h = Harness::new(SignupMode::Invite);
    let ada = h.signed_up("ada");
    let bob = h.signed_up("bob");
    let first = h.create_workspace(&ada, &["form-1"], "Photos");
    let second = h.create_workspace(&ada, &["form-2"], "Photos");
    let other = h.create_workspace(&bob, &["form-1"], "Photos");
    for a in [&first, &second, &other] {
        assert_eq!(a.status, 201, "{}", a.body);
    }
    assert_eq!(h.ports().store.all_workspaces().len(), 3);
    assert_eq!(h.ports().tenancy.tenants.borrow().len(), 3);

    // Two is the limit, so a new form is refused and a repeated one is not. It
    // is found from a new session too, and does not use up the daily limit.
    let ada = h.login(&addr("ada"));
    for _ in 0..12 {
        let again = h.create_workspace(&ada, &["form-1"], "Photos");
        assert_eq!(again.status, 201, "{}", again.body);
        assert_eq!(again.body, first.body);
    }
    let third = h.create_workspace(&ada, &["form-3"], "Photos");
    assert_eq!(third.code(), "workspace_limit_reached", "{}", third.body);
}

#[test]
fn requests_without_a_key_each_make_a_workspace() {
    let h = Harness::new(SignupMode::Invite);
    let s = h.signed_up("ada");
    let first = h.create_workspace(&s, &[], "Photos");
    let second = h.create_workspace(&s, &[], "Photos");
    assert_eq!((first.status, second.status), (201, 201));
    assert_ne!(first.body["id"], second.body["id"]);
    assert_eq!(h.ports().tenancy.tenants.borrow().len(), 2);
}

/// Both requests look for the workspace before either saves it. The second save
/// meets the first one's row, or the limit that the first one reached.
#[test]
fn two_requests_of_one_form_at_once_make_one_workspace() {
    for at_limit in [false, true] {
        let h = Harness::new(SignupMode::Invite);
        let s = h.signed_up("ada");
        if at_limit {
            assert_eq!(h.create_workspace(&s, &[], "Older").status, 201);
        }
        h.ports().store.race_next_workspace.set(true);
        let answer = h.create_workspace(&s, &["form-1"], "Photos");
        assert_eq!(answer.status, 201, "at limit {at_limit}: {}", answer.body);
        let saved = h.ports().store.all_workspaces();
        assert_eq!(saved.len(), 1 + usize::from(at_limit), "{saved:?}");
        assert!(saved.iter().any(|w| answer.body["id"] == w.id));
        assert_eq!(h.ports().tenancy.tenants.borrow().len(), saved.len());
    }
}

/// The answer to a rejected workspace says to try again, so the same form must
/// be able to make a new one.
#[test]
fn a_form_whose_workspace_was_rejected_can_be_sent_again() {
    let h = Harness::new(SignupMode::Invite);
    let s = h.signed_up("ada");
    h.ports().tenancy.gone.set(true);
    for _ in 0..2 {
        let rejected = h.create_workspace(&s, &["form-1"], "Photos");
        assert_eq!(rejected.code(), "service_unavailable", "{}", rejected.body);
    }
    h.ports().tenancy.gone.set(false);
    let made = h.create_workspace(&s, &["form-1"], "Photos");
    assert_eq!(made.status, 201, "{}", made.body);
    assert_eq!(made.body["state"], "active");
    let again = h.create_workspace(&s, &["form-1"], "Photos");
    assert_eq!(again.body, made.body);
    assert_eq!(h.ports().tenancy.tenants.borrow().len(), 1);
}

#[test]
fn an_unusable_idempotency_key_is_refused_before_anything_is_saved() {
    let h = Harness::new(SignupMode::Invite);
    let s = h.signed_up("ada");
    let long = "k".repeat(256);
    for keys in [
        &[""][..],
        &["has space"],
        &["caf\u{e9}"],
        &[long.as_str()],
        &["form-1", "form-1"],
    ] {
        let refused = h.create_workspace(&s, keys, "Photos");
        assert_eq!(refused.code(), "invalid_request", "{keys:?}");
    }
    assert!(h.ports().store.all_workspaces().is_empty());
    let longest = h.create_workspace(&s, &[&long[1..]], "Photos");
    assert_eq!(longest.status, 201, "{}", longest.body);
}

#[test]
fn rejected_tenant_whose_close_fails_or_loses_reply_never_returns_setting_up() {
    let mut saw_rejected_close_outage = 0;
    for once in [true, false] {
        for steps in 0.. {
            let h = Harness::new(SignupMode::Invite);
            let s = h.signed_up("cat");
            h.ports().tenancy.gone.set(true);
            if once {
                h.ports().store.fail_once_after(steps);
            } else {
                h.ports().store.set_outage_after(Some(steps));
            }
            let res = h.call(
                "POST",
                "workspaces",
                Some(&s),
                Some(json!({"name": "Rejected"})),
            );
            let hit = h.ports().store.outage_hit();
            let rejected = h.ports().tenancy.rejected.get() > 0;
            h.ports().store.set_outage_after(None);
            if rejected {
                assert_eq!(
                    res.status, 503,
                    "rejected tenant must never return 201 setting_up (once={once}, steps={steps}): {}",
                    res.body
                );
                assert_eq!(res.code(), "service_unavailable");
                if hit {
                    saw_rejected_close_outage += 1;
                } else {
                    assert!(
                        h.ports()
                            .store
                            .all_workspaces()
                            .into_iter()
                            .any(|w| w.state == WorkspaceState::Closed),
                        "without outage the rejected workspace closes"
                    );
                    break;
                }
            } else {
                assert!(hit, "create_tenant must run when no outage occurred");
                let saved = h.ports().store.all_workspaces();
                if saved.is_empty() {
                    assert_eq!(res.status, 503);
                    assert_eq!(res.code(), "service_unavailable");
                } else {
                    assert!(
                        res.status == 503
                            || (res.status == 201 && res.body["state"] == "setting_up"),
                        "pre-tenancy transient outage must keep 503 or 201 setting_up (once={once}, steps={steps}): {}",
                        res.body
                    );
                }
            }
        }
    }
    assert!(
        saw_rejected_close_outage >= 2,
        "must hit close_workspace outages for both single-fault and persistent modes"
    );
}

#[test]
fn revoked_session_loses_race_on_session_revocation_and_taken_email_change() {
    let h = Harness::new(SignupMode::Invite);
    let s1 = h.signed_up("ada");
    let _other_user = h.signed_up("bob");
    let s2 = h.login(&addr("ada"));
    let s2_id = h.stored_session(&s2).id;
    let user_id = h.stored_session(&s1).user_id;

    let mail_before = h.ports().mailer.sent.borrow().len();
    let events_before = pollster::block_on(h.ports().store.events(&user_id, 50))
        .unwrap()
        .len();
    h.ports().store.race_next_session_delete.set(true);
    let r = h.call(
        "POST",
        "email/change",
        Some(&s1),
        Some(json!({"email": addr("bob")})),
    );
    assert_eq!(r.code(), "session_invalid", "{}", r.body);
    assert_eq!(h.ports().mailer.sent.borrow().len(), mail_before);
    assert_eq!(
        pollster::block_on(h.ports().store.events(&user_id, 50))
            .unwrap()
            .len(),
        events_before
    );

    let s1 = h.login(&addr("ada"));
    let s2 = h.login(&addr("ada"));
    let live_s2_id = h.stored_session(&s2).id;
    assert_ne!(live_s2_id, s2_id);
    h.ports().store.raise_epoch_before_next_write.set(true);
    let r = h.call("POST", "sessions/revoke-others", Some(&s1), None);
    assert_eq!(r.code(), "session_invalid", "{}", r.body);
    assert!(
        h.ports()
            .store
            .all_sessions()
            .iter()
            .any(|s| s.id == live_s2_id)
    );

    let s1 = h.login(&addr("ada"));
    let s2 = h.login(&addr("ada"));
    let target_id = h.stored_session(&s2).id;
    h.ports().store.raise_epoch_before_next_write.set(true);
    let r = h.call("DELETE", &format!("sessions/{target_id}"), Some(&s1), None);
    assert_eq!(r.code(), "session_invalid", "{}", r.body);
    assert!(
        h.ports()
            .store
            .all_sessions()
            .iter()
            .any(|s| s.id == target_id)
    );
}
