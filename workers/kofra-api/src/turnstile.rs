use std::{future::Future, time::Duration};

use kofra_account::ports::{Captcha, PortError, PortResult};
use serde::Deserialize;

use crate::outbound::{self, Check, Sink, Transport};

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
    // Distinguish an omitted field from an explicit null. Neither verifies a signup.
    #[serde(
        default,
        deserialize_with = "kofra_api_types::bounded::deserialize_present"
    )]
    hostname: Option<Option<String>>,
    #[serde(
        default,
        deserialize_with = "kofra_api_types::bounded::deserialize_present"
    )]
    action: Option<Option<String>>,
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
            && a.hostname
                .flatten()
                .is_some_and(|h| h.eq_ignore_ascii_case(hostname))
            && a.action.flatten().as_deref() == Some(ACTION),
    )
}

fn form(secret: Option<&str>, token: &str, ip: Option<&str>) -> Option<String> {
    let mut form = serde_json::json!({ "secret": secret?, "response": token });
    if let Some(ip) = ip {
        form["remoteip"] = ip.into();
    }
    Some(form.to_string())
}

struct Query<'a> {
    secret: Option<&'a str>,
    hostname: &'a str,
    token: &'a str,
    ip: Option<&'a str>,
}

async fn run_check<F, T>(
    query: Query<'_>,
    fetch: impl FnOnce(String) -> F,
    timer: impl FnOnce() -> T,
    sink: &mut impl Sink,
) -> PortResult<bool>
where
    F: Future<Output = Transport>,
    T: Future<Output = ()>,
{
    let Some(body) = form(query.secret, query.token, query.ip) else {
        return Ok(false);
    };
    outbound::run(
        Check::Turnstile,
        fetch(body),
        timer(),
        |answer| passes(answer, query.hostname),
        sink,
    )
    .await
    .map_err(|_| PortError::Unavailable { retry_after: 5 })
}

fn request(body: String) -> worker::Result<worker::Request> {
    let headers = worker::Headers::new();
    headers.set("Content-Type", "application/json")?;
    let mut init = worker::RequestInit::new();
    // The pinned Worker runtime supports manual redirects.
    init.with_redirect(worker::RequestRedirect::Manual)
        .with_method(worker::Method::Post)
        .with_headers(headers)
        .with_body(Some(body.into()));
    worker::Request::new_with_init(SITEVERIFY, &init)
}

impl Captcha for Turnstile {
    async fn passed(&self, token: &str, ip: Option<&str>) -> PortResult<bool> {
        run_check(
            Query {
                secret: self.secret.as_deref(),
                hostname: &self.hostname,
                token,
                ip,
            },
            |body| outbound::fetch(&self.env, request(body)),
            || worker::Delay::from(TIMEOUT),
            &mut outbound::Console,
        )
        .await
    }
}

#[cfg(test)]
mod tests {
    use std::{
        collections::BTreeSet,
        future::{pending, ready},
    };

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
            r#"{"success":false,"error-codes":["missing-input-secret"]}"#,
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
        let without_ip = form(Some("0xsecret"), "tok", None).unwrap();
        assert!(!without_ip.contains("remoteip"), "{without_ip}");
    }

    #[test]
    fn signup_answers_distinguish_omission_null_and_repeated_fields() {
        let host = "console.example.com";
        let omitted = r#"{"success":true,"action":"signup"}"#;
        let null = r#"{"success":true,"hostname":null,"action":null}"#;
        let present = r#"{"success":true,"hostname":"console.example.com","action":"signup"}"#;
        let decoded: Answer = serde_json::from_str(omitted).unwrap();
        assert_eq!(decoded.hostname, None);
        assert!(decoded.action.is_some());
        let decoded: Answer = serde_json::from_str(null).unwrap();
        assert!(decoded.hostname.is_some(), "explicit null is present");
        assert!(decoded.action.is_some(), "explicit null is present");

        for body in [
            omitted,
            null,
            r#"{"success":true,"hostname":"console.example.com","action":null}"#,
            r#"{"success":true,"hostname":null,"action":"signup"}"#,
            r#"{"success":false,"hostname":null,"action":null,"error-codes":["invalid-input-response"]}"#,
        ] {
            assert_eq!(passes(body, host), Some(false), "{body}");
        }
        for body in [
            r#"{"success":true,"hostname":null,"hostname":"console.example.com","action":"signup"}"#,
            r#"{"success":false,"action":null,"action":"signup"}"#,
            r#"{"success":true,"hostname":"console.example.com","action":5}"#,
        ] {
            assert_eq!(passes(body, host), None, "{body}");
        }
        assert_eq!(passes(present, host), Some(true));
    }

    #[test]
    fn missing_secret_skips_fetch_and_emits_no_diagnostic() {
        let mut called = false;
        let mut timer_called = false;
        let mut logs = Vec::new();
        let outcome = pollster::block_on(run_check(
            Query {
                secret: None,
                hostname: "console-marker-3e19.example.invalid",
                token: "token-marker-9d42",
                ip: Some("203.0.113.77"),
            },
            |_| {
                called = true;
                ready(Transport::error())
            },
            || {
                timer_called = true;
                pending()
            },
            &mut logs,
        ));
        assert_eq!(outcome, Ok(false));
        assert!(!called);
        assert!(!timer_called);
        assert!(logs.is_empty());
    }

    #[test]
    fn turnstile_diagnostics_distinguish_failure_modes_preserve_outcomes_and_redact_inputs() {
        let secret = "secret-marker-8b31";
        let token = "token-marker-9d42";
        let ip = "203.0.113.77";
        let hostname = "console-marker-3e19.example.invalid";
        let body_marker = "turnstile-body-marker-6f50";
        let markers = [secret, token, ip, hostname, body_marker];
        let assert_no_markers = |line: &str| {
            let lower = line.to_ascii_lowercase();
            for marker in markers {
                assert!(
                    !lower.contains(&marker.to_ascii_lowercase()),
                    "diagnostic leaked marker {marker:?}: {line}"
                );
            }
        };

        let query = || Query {
            secret: Some(secret),
            hostname,
            token,
            ip: Some(ip),
        };

        let ok_body = format!(
            r#"{{"success":true,"hostname":"{hostname}","action":"signup","error-codes":[]}}"#
        );
        let upper_host_body = format!(
            r#"{{"success":true,"hostname":"{}","action":"signup","error-codes":[]}}"#,
            hostname.to_ascii_uppercase()
        );
        let rejected_body =
            r#"{"success":false,"error-codes":["timeout-or-duplicate"]}"#.to_owned();
        let wrong_action_body = format!(
            r#"{{"success":true,"hostname":"{hostname}","action":"login","error-codes":[]}}"#
        );
        for (body, expected) in [
            (ok_body, Ok(true)),
            (upper_host_body, Ok(true)),
            (rejected_body, Ok(false)),
            (wrong_action_body, Ok(false)),
        ] {
            let mut seen_body = None;
            let mut logs = Vec::new();
            let outcome = pollster::block_on(run_check(
                query(),
                |sent| {
                    seen_body = Some(sent);
                    ready(Transport::response(200, Some(body.clone())))
                },
                pending,
                &mut logs,
            ));
            let sent = seen_body.unwrap();
            assert!(sent.contains(secret) && sent.contains(token) && sent.contains(ip));
            assert_eq!(outcome, expected, "{body}");
            assert!(logs.is_empty(), "unexpected log for {body:?}: {logs:?}");
        }

        let mut timeout_logs = Vec::new();
        let timeout = pollster::block_on(run_check(
            query(),
            |_| pending(),
            || ready(()),
            &mut timeout_logs,
        ));
        assert_eq!(timeout, Err(PortError::Unavailable { retry_after: 5 }));
        assert_eq!(
            timeout_logs,
            vec!["turnstile: check unavailable (timeout); sign-up refused"]
        );

        let mut transport_lines = BTreeSet::new();
        for transport in [
            Transport::error(),
            Transport::response(503, Some(body_marker.to_owned())),
            Transport::response(302, Some(body_marker.to_owned())),
            Transport::response(200, None),
        ] {
            let mut logs = Vec::new();
            let failed =
                pollster::block_on(run_check(query(), |_| ready(transport), pending, &mut logs));
            assert_eq!(failed, Err(PortError::Unavailable { retry_after: 5 }));
            assert_eq!(
                logs,
                vec!["turnstile: check unavailable (request failed); sign-up refused"]
            );
            transport_lines.insert(logs[0]);
        }

        let not_run_missing = format!(
            r#"{{"success":false,"hostname":"{body_marker}","error-codes":["missing-input-secret"]}}"#
        );
        let not_run_invalid = format!(
            r#"{{"success":false,"hostname":"{body_marker}","error-codes":["invalid-input-secret"]}}"#
        );
        let not_run_internal = format!(
            r#"{{"success":false,"hostname":"{body_marker}","error-codes":["internal-error"]}}"#
        );
        let mut invalid_lines = BTreeSet::new();
        for broken in [
            "",
            "not json",
            body_marker,
            r#"{"success":"true"}"#,
            not_run_missing.as_str(),
            not_run_invalid.as_str(),
            not_run_internal.as_str(),
        ] {
            let mut logs = Vec::new();
            let invalid = pollster::block_on(run_check(
                query(),
                |_| ready(Transport::response(200, Some(broken.to_owned()))),
                pending,
                &mut logs,
            ));
            assert_eq!(
                invalid,
                Err(PortError::Unavailable { retry_after: 5 }),
                "{broken}"
            );
            assert_eq!(
                logs,
                vec!["turnstile: check unavailable (invalid answer); sign-up refused"],
                "{broken}"
            );
            invalid_lines.insert(logs[0]);
        }

        let distinct: BTreeSet<&str> = [
            timeout_logs[0],
            *transport_lines.iter().next().unwrap(),
            *invalid_lines.iter().next().unwrap(),
        ]
        .into_iter()
        .collect();
        assert_eq!(distinct.len(), 3);
        for line in distinct {
            assert_no_markers(line);
        }
    }
}
