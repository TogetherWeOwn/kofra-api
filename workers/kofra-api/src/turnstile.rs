use std::time::Duration;

use kofra_account::ports::{Captcha, PortError, PortResult};
use serde::Deserialize;

use crate::outbound::{self, Miss};

const SITEVERIFY: &str = "https://challenges.cloudflare.com/turnstile/v0/siteverify";
const TIMEOUT: Duration = Duration::from_secs(5);
pub const ACTION: &str = "signup";

pub struct Turnstile {
    pub secret: Option<String>,
    pub hostname: String,
    pub(crate) env: worker::Env,
}

#[derive(Deserialize)]
struct Answer {
    success: bool,
    hostname: Option<String>,
    action: Option<String>,
    #[serde(default, rename = "error-codes")]
    error_codes: Vec<String>,
}

const NOT_RUN: [&str; 3] = [
    "missing-input-secret",
    "invalid-input-secret",
    "internal-error",
];

pub fn passes(body: &str, hostname: &str) -> Option<bool> {
    let a = serde_json::from_str::<Answer>(body).ok()?;
    if !a.success
        && a.error_codes
            .iter()
            .any(|code| NOT_RUN.contains(&code.as_str()))
    {
        return None;
    }
    Some(
        a.success
            && a.hostname.is_some_and(|h| h.eq_ignore_ascii_case(hostname))
            && a.action.as_deref() == Some(ACTION),
    )
}

fn form(secret: Option<&str>, token: &str, ip: Option<&str>) -> Option<String> {
    let mut form = serde_json::json!({ "secret": secret?, "response": token });
    if let Some(ip) = ip {
        form["remoteip"] = ip.into();
    }
    Some(form.to_string())
}

fn verdict(answer: Result<String, Miss>, hostname: &str) -> Result<bool, Miss> {
    passes(&answer?, hostname).ok_or(Miss::Invalid)
}

fn request(body: String) -> worker::Result<worker::Request> {
    let headers = worker::Headers::new();
    headers.set("Content-Type", "application/json")?;
    let mut init = worker::RequestInit::new();
    // The pinned Worker runtime supports manual redirects. Only a 200 answer
    // is read, so a redirect never sends the secret to a new URL.
    init.with_redirect(worker::RequestRedirect::Manual)
        .with_method(worker::Method::Post)
        .with_headers(headers)
        .with_body(Some(body.into()));
    worker::Request::new_with_init(SITEVERIFY, &init)
}

impl Captcha for Turnstile {
    async fn passed(&self, token: &str, ip: Option<&str>) -> PortResult<bool> {
        let Some(body) = form(self.secret.as_deref(), token, ip) else {
            return Ok(false);
        };
        let answer = outbound::text(&self.env, request(body), TIMEOUT).await;
        verdict(answer, &self.hostname).map_err(|miss| {
            worker::console_error!("turnstile: check unavailable ({miss}); sign-up refused");
            PortError::Unavailable { retry_after: 5 }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_successful_answer_for_this_console_and_action_passes() {
        let host = "console.example.com";
        let ok = r#"{"success":true,"hostname":"console.example.com","action":"signup","error-codes":[]}"#;
        assert_eq!(passes(ok, host), Some(true));
        assert_eq!(passes(ok, "Console.Example.com"), Some(true));
        for broken in [
            r#"{"success":"true"}"#,
            "not json",
            "",
            r#"{"success":false,"error-codes":["invalid-input-secret"]}"#,
            r#"{"success":false,"error-codes":["internal-error"]}"#,
        ] {
            assert_eq!(passes(broken, host), None, "{broken}");
        }
        for bad in [
            r#"{"success":false,"hostname":"console.example.com","action":"signup"}"#,
            r#"{"success":true,"hostname":"evil.example.com","action":"signup"}"#,
            r#"{"success":true,"hostname":"console.example.com","action":"login"}"#,
            r#"{"success":true,"hostname":"console.example.com"}"#,
            r#"{"success":true,"action":"signup"}"#,
            r#"{"success":false,"error-codes":["timeout-or-duplicate"]}"#,
        ] {
            assert_eq!(passes(bad, host), Some(false), "{bad}");
        }
        assert_eq!(form(None, "tok", Some("203.0.113.9")), None);
        let sent = form(Some("0xsecret"), "tok", Some("203.0.113.9")).unwrap();
        assert!(
            sent.contains("0xsecret") && sent.contains("203.0.113.9"),
            "{sent}"
        );
        assert_eq!(verdict(Ok(ok.to_owned()), host), Ok(true));
        assert_eq!(verdict(Ok("not json".to_owned()), host), Err(Miss::Invalid));
        for miss in [Miss::Timeout, Miss::Failed] {
            assert_eq!(verdict(Err(miss), host), Err(miss));
        }
    }
}
