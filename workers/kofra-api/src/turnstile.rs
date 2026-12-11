use std::time::Duration;

use futures_util::future::{Either, select};
use kofra_account::ports::{Captcha, PortError, PortResult};
use serde::Deserialize;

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

impl Captcha for Turnstile {
    async fn passed(&self, token: &str, ip: Option<&str>) -> PortResult<bool> {
        let Some(secret) = &self.secret else {
            return Ok(false);
        };
        let mut form = serde_json::json!({ "secret": secret, "response": token });
        if let Some(ip) = ip {
            form["remoteip"] = ip.into();
        }
        let body = form.to_string();
        let fetch = Box::pin(async move {
            let headers = worker::Headers::new();
            headers.set("Content-Type", "application/json").ok()?;
            let mut init = worker::RequestInit::new();
            // The pinned Worker runtime supports manual redirects. The status
            // check below rejects them without sending the secret to a new URL.
            init.with_redirect(worker::RequestRedirect::Manual)
                .with_method(worker::Method::Post)
                .with_headers(headers)
                .with_body(Some(body.into()));
            let req = worker::Request::new_with_init(SITEVERIFY, &init).ok()?;
            let mut resp = crate::private_fetch::send(&self.env, &req).await.ok()?;
            if resp.status_code() != 200 {
                return None;
            }
            resp.text().await.ok()
        });
        let timer = Box::pin(worker::Delay::from(TIMEOUT));
        match select(fetch, timer).await {
            Either::Left((Some(answer), _))
                if let Some(passed) = passes(&answer, &self.hostname) =>
            {
                Ok(passed)
            }
            Either::Left(_) | Either::Right(_) => {
                worker::console_error!("turnstile: check unavailable; sign-up refused");
                Err(PortError::Unavailable { retry_after: 5 })
            }
        }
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
    }
}
