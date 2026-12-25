//! The breached-password check: the k-anonymity range query of Have I Been
//! Pwned. Only the first five hex digits of the password's SHA-1 leave the
//! Worker; the answer is padded (`Add-Padding`), so its size does not tell
//! which range was asked.

use std::{future::Future, time::Duration};

use kofra_account::ports::{BreachCheck, PortError, PortResult};
use sha1::{Digest, Sha1};

use crate::outbound::{self, Check, Miss, Sink, Transport};

fn entry(line: &str) -> Option<(&str, u64)> {
    let (suffix, count) = line.trim().split_once(':')?;
    if suffix.len() != 35 || !suffix.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    Some((suffix, count.trim().parse().ok()?))
}

/// Padding lines have a count of zero.
pub fn listed(body: &str, suffix: &str) -> bool {
    body.lines()
        .filter_map(entry)
        .any(|(s, n)| s.eq_ignore_ascii_case(suffix) && n > 0)
}

pub fn split_hash(password: &str) -> (String, String) {
    let h = Sha1::digest(password.as_bytes());
    let hex: String = h.iter().map(|b| format!("{b:02X}")).collect();
    (hex[..5].to_owned(), hex[5..].to_owned())
}

const RANGE_URL: &str = "https://api.pwnedpasswords.com/range/";
const HEADERS: [(&str, &str); 2] = [("Add-Padding", "true"), ("User-Agent", "kofra-api")];

fn range_query(password: &str) -> (String, String) {
    let (prefix, suffix) = split_hash(password);
    (format!("{RANGE_URL}{prefix}"), suffix)
}

pub struct Breach {
    pub enabled: bool,
    pub(crate) env: worker::Env,
}

const TIMEOUT: Duration = Duration::from_secs(2);

fn parse(body: &str, suffix: &str) -> Option<bool> {
    if listed(body, suffix) {
        return Some(true);
    }
    if body.is_empty() || body.lines().any(|line| entry(line).is_none()) {
        return None;
    }
    Some(false)
}

async fn run_check<F, T>(
    enabled: bool,
    password: &str,
    fetch: impl FnOnce(String) -> F,
    timer: impl FnOnce() -> T,
    sink: &mut impl Sink,
) -> PortResult<bool>
where
    F: Future<Output = Transport>,
    T: Future<Output = ()>,
{
    if !enabled {
        return Ok(false);
    }
    let (url, suffix) = range_query(password);
    outbound::run(
        Check::Breach,
        fetch(url),
        timer(),
        |body| parse(body, &suffix),
        sink,
    )
    .await
    .or_else(|miss| match miss {
        Miss::Invalid => Ok(false),
        Miss::Timeout | Miss::Failed => Err(PortError::Unavailable { retry_after: 1 }),
    })
}

fn request(url: &str) -> worker::Result<worker::Request> {
    let headers = worker::Headers::new();
    for (name, value) in HEADERS {
        headers.set(name, value)?;
    }
    let mut init = worker::RequestInit::new();
    init.with_headers(headers);
    worker::Request::new_with_init(url, &init)
}

impl BreachCheck for Breach {
    async fn breached(&self, password: &str) -> PortResult<bool> {
        run_check(
            self.enabled,
            password,
            |url| outbound::fetch(&self.env, request(&url)),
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
    fn the_range_answer_is_read_line_by_line() {
        let (prefix, suffix) = split_hash("password");
        assert_eq!(prefix, "5BAA6");
        assert_eq!(suffix, "1E4C9B93F3F0682250B6CF8331B7EE68FD8");
        let (url, _) = range_query("password");
        assert_eq!(url, "https://api.pwnedpasswords.com/range/5BAA6");
        assert!(HEADERS.contains(&("Add-Padding", "true")));
        let body = "0018A45C4D1DEF81644B54AB7F969B88D65:1\r\n\
                    1E4C9B93F3F0682250B6CF8331B7EE68FD8:10437277\r\n";
        assert!(listed(body, &suffix));
        assert!(!listed(body, "0000000000000000000000000000000000A"));
        assert!(!listed("1E4C9B93F3F0682250B6CF8331B7EE68FD8:0\n", &suffix));
        assert!(!listed("garbage", &suffix));
        assert_eq!(parse(body, &suffix), Some(true));
        assert_eq!(
            parse("0018A45C4D1DEF81644B54AB7F969B88D65:0\r\n", &suffix),
            Some(false)
        );
        assert_eq!(parse(&body.to_lowercase(), &suffix), Some(true));
    }

    #[test]
    fn disabled_check_skips_fetch_and_emits_no_diagnostic() {
        let mut called = false;
        let mut timer_called = false;
        let mut logs = Vec::new();
        let outcome = pollster::block_on(run_check(
            false,
            "pw-disabled-marker-2019",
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
    fn breach_diagnostics_distinguish_failure_modes_preserve_outcomes_and_redact_inputs() {
        let password = "pw-marker-7c91f";
        let (prefix, suffix) = split_hash(password);
        let expected_url = format!("{RANGE_URL}{prefix}");
        let body_marker = "breach-body-marker-4a82";
        let markers = [
            password,
            prefix.as_str(),
            suffix.as_str(),
            expected_url.as_str(),
            body_marker,
        ];
        let assert_no_markers = |line: &str| {
            let lower = line.to_ascii_lowercase();
            for marker in markers {
                assert!(
                    !lower.contains(&marker.to_ascii_lowercase()),
                    "diagnostic leaked marker {marker:?}: {line}"
                );
            }
        };

        let listed_body = format!("0018A45C4D1DEF81644B54AB7F969B88D65:1\r\n{suffix}:42\r\n");
        let clean_body = format!("0018A45C4D1DEF81644B54AB7F969B88D65:0\r\n{suffix}:0\r\n");
        for (body, expected) in [
            (listed_body.as_str(), Ok(true)),
            (&listed_body.to_lowercase(), Ok(true)),
            (&format!("{body_marker}\n{listed_body}"), Ok(true)),
            (&format!("{listed_body}{body_marker}\n"), Ok(true)),
            (clean_body.as_str(), Ok(false)),
        ] {
            let mut seen_url = None;
            let mut logs = Vec::new();
            let outcome = pollster::block_on(run_check(
                true,
                password,
                |url| {
                    seen_url = Some(url);
                    ready(Transport::response(200, Some(body.to_owned())))
                },
                pending,
                &mut logs,
            ));
            assert_eq!(seen_url.as_deref(), Some(expected_url.as_str()));
            assert_eq!(outcome, expected, "{body}");
            assert!(logs.is_empty(), "unexpected log for {body:?}: {logs:?}");
        }

        let mut timeout_logs = Vec::new();
        let timeout = pollster::block_on(run_check(
            true,
            password,
            |_| pending(),
            || ready(()),
            &mut timeout_logs,
        ));
        assert_eq!(timeout, Err(PortError::Unavailable { retry_after: 1 }));
        assert_eq!(
            timeout_logs,
            vec!["breach check: unavailable (timeout); password accepted"]
        );

        let mut transport_lines = BTreeSet::new();
        for transport in [
            Transport::error(),
            Transport::response(503, Some(body_marker.to_owned())),
            Transport::response(302, Some(body_marker.to_owned())),
            Transport::response(200, None),
        ] {
            let mut logs = Vec::new();
            let failed = pollster::block_on(run_check(
                true,
                password,
                |_| ready(transport),
                pending,
                &mut logs,
            ));
            assert_eq!(failed, Err(PortError::Unavailable { retry_after: 1 }));
            assert_eq!(
                logs,
                vec!["breach check: unavailable (request failed); password accepted"]
            );
            transport_lines.insert(logs[0]);
        }

        let not_hex = format!("{}:1", "Z".repeat(35));
        let marker_row = format!("{body_marker}:1");
        let mixed_marker = format!("0018A45C4D1DEF81644B54AB7F969B88D65:1\r\n{body_marker}\r\n");
        let mut invalid_lines = BTreeSet::new();
        for broken in [
            "",
            "   \r\n",
            "garbage",
            body_marker,
            marker_row.as_str(),
            mixed_marker.as_str(),
            "0018A45C4D1DEF81644B54AB7F969B88D65:many",
            "0018A45C4D1DEF81644B54AB7F969B88D65:-1",
            "garbage:1",
            ":1",
            not_hex.as_str(),
            "0018A45C4D1DEF81644B54AB7F969B88D6:1",
            "0018A45C4D1DEF81644B54AB7F969B88D655:1",
        ] {
            let mut logs = Vec::new();
            let invalid = pollster::block_on(run_check(
                true,
                password,
                |_| ready(Transport::response(200, Some(broken.to_owned()))),
                pending,
                &mut logs,
            ));
            assert_eq!(invalid, Ok(false), "{broken}");
            assert_eq!(
                logs,
                vec!["breach check: unavailable (invalid answer); password accepted"],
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
