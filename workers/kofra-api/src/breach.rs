//! The breached-password check: the k-anonymity range query of Have I Been
//! Pwned. Only the first five hex digits of the password's SHA-1 leave the
//! Worker; the answer is padded (`Add-Padding`), so its size does not tell
//! which range was asked.

use std::time::Duration;

use kofra_account::ports::{BreachCheck, PortError, PortResult};
use sha1::{Digest, Sha1};

use crate::outbound::{self, Miss};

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

fn verdict(answer: Result<String, Miss>, suffix: &str) -> Result<bool, Miss> {
    let body = answer?;
    if listed(&body, suffix) {
        return Ok(true);
    }
    if body.is_empty() || body.lines().any(|line| entry(line).is_none()) {
        return Err(Miss::Invalid);
    }
    Ok(false)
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
        if !self.enabled {
            return Ok(false);
        }
        let (url, suffix) = range_query(password);
        let answer = outbound::text(&self.env, request(&url), TIMEOUT).await;
        verdict(answer, &suffix).or_else(|miss| {
            worker::console_error!("breach check: unavailable ({miss}); password accepted");
            match miss {
                Miss::Invalid => Ok(false),
                Miss::Timeout | Miss::Failed => Err(PortError::Unavailable { retry_after: 1 }),
            }
        })
    }
}

#[cfg(test)]
mod tests {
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
        let verdict = |body: &str| verdict(Ok(body.to_owned()), &suffix);
        assert_eq!(verdict(body), Ok(true));
        assert_eq!(
            verdict("0018A45C4D1DEF81644B54AB7F969B88D65:0\r\n"),
            Ok(false)
        );
        let not_hex = format!("{}:1", "Z".repeat(35));
        assert_eq!(verdict(""), Err(Miss::Invalid));
        for broken in [
            "garbage",
            "0018A45C4D1DEF81644B54AB7F969B88D65:many",
            "garbage:1",
            ":1",
            &not_hex,
            "0018A45C4D1DEF81644B54AB7F969B88D6:1",
            "0018A45C4D1DEF81644B54AB7F969B88D655:1",
        ] {
            assert_eq!(verdict(broken), Err(Miss::Invalid), "{broken}");
            let mixed = format!("0018A45C4D1DEF81644B54AB7F969B88D65:1\r\n{broken}\r\n");
            assert_eq!(verdict(&mixed), Err(Miss::Invalid), "{mixed}");
            assert_eq!(verdict(&format!("{broken}\n{body}")), Ok(true), "{broken}");
        }
        assert_eq!(verdict(&body.to_lowercase()), Ok(true));
        for miss in [Miss::Timeout, Miss::Failed] {
            assert_eq!(super::verdict(Err(miss), &suffix), Err(miss));
        }
    }
}
