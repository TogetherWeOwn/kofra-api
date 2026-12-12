//! The normal form trims, and lowercases the whole address: local parts are
//! case-insensitive at every mailbox provider customers use, and treating
//! `A@x` and `a@x` as two accounts would be worse than the rare provider that
//! differs. Dots and `+tags` are kept: folding them is wrong for many
//! providers.

/// The longest address accepted (RFC 5321 path limit).
pub const MAX_LEN: usize = 254;

/// `.invalid` (RFC 2606) never resolves, so no mailbox exists there.
pub const FIXTURE_DOMAIN: &str = "fixtures.kofra.invalid";

pub const SMOKE_INVITE_PREFIX: &str = "inv_smoke_";

pub const CONFIRMING_INVITE_PREFIX: &str = "inv_conf_";

pub fn is_fixture(address: &str) -> bool {
    address
        .trim()
        .rsplit_once('@')
        .is_some_and(|(local, domain)| {
            !local.is_empty() && domain.eq_ignore_ascii_case(FIXTURE_DOMAIN)
        })
}

pub const JOURNEY_PREFIX: &str = "journey-";

pub fn is_journey(address: &str) -> bool {
    is_fixture(address)
        && address.trim().rsplit_once('@').is_some_and(|(local, _)| {
            local.len() > JOURNEY_PREFIX.len()
                && local.as_bytes()[..JOURNEY_PREFIX.len()]
                    .eq_ignore_ascii_case(JOURNEY_PREFIX.as_bytes())
        })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Email {
    pub display: String,
    pub key: String,
}

pub fn parse(input: &str) -> Option<Email> {
    let s = input.trim();
    if s.is_empty() || s.len() > MAX_LEN || !s.is_ascii() {
        return None;
    }
    let (local, domain) = s.rsplit_once('@')?;
    if local.is_empty() || local.len() > 64 || local.contains('@') {
        return None;
    }
    let local_ok = local
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+/=?^_`{|}~.-".contains(&b))
        && !local.starts_with('.')
        && !local.ends_with('.')
        && !local.contains("..");
    if !local_ok {
        return None;
    }
    let labels: Vec<&str> = domain.split('.').collect();
    if labels.len() < 2 {
        return None;
    }
    for l in &labels {
        if l.is_empty()
            || l.len() > 63
            || l.starts_with('-')
            || l.ends_with('-')
            || !l.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        {
            return None;
        }
    }
    if labels
        .last()
        .is_some_and(|tld| tld.bytes().all(|b| b.is_ascii_digit()))
    {
        return None;
    }
    Some(Email {
        display: s.to_owned(),
        key: s.to_ascii_lowercase(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_ordinary_addresses_and_normalises_case() {
        let e = parse(&format!("  {} ", at("Ada.Lovelace+kofra", "Example.COM"))).unwrap();
        assert_eq!(e.display, "Ada.Lovelace+kofra@Example.COM");
        assert_eq!(e.key, "ada.lovelace+kofra@example.com");
        assert!(parse("a@example.com").is_some());
        assert!(parse(&at("o'brien", "mail.example.org")).is_some());
    }

    fn at(local: &str, domain: &str) -> String {
        format!("{local}{}{domain}", '@')
    }

    #[test]
    fn only_the_exact_fixture_domain_is_marked() {
        let fixture = parse(&at("smoke-1", FIXTURE_DOMAIN)).unwrap();
        assert!(is_fixture(&fixture.key));
        assert!(is_fixture(&at("Smoke", "Fixtures.Kofra.INVALID")));
        for other in [
            at("a", "example.com"),
            at("a", &format!("x.{FIXTURE_DOMAIN}")),
            at("a", &format!("{FIXTURE_DOMAIN}.example.com")),
            at("a", "fixtures.kofra.invalid.x"),
            at(&at("a", FIXTURE_DOMAIN), "example.com"),
            at("", FIXTURE_DOMAIN),
            FIXTURE_DOMAIN.to_owned(),
        ] {
            assert!(!is_fixture(&other), "{other:?} is not a fixture address");
        }
    }

    #[test]
    fn a_journey_fixture_is_a_marked_fixture_with_the_prefix() {
        let journey = parse(&at("journey-0a1b", FIXTURE_DOMAIN)).unwrap();
        assert!(is_journey(&journey.key));
        assert!(is_journey(&at("Journey-X", "Fixtures.Kofra.INVALID")));
        for other in [
            at("journey-0a1b", "example.com"),
            at("smoke-0a1b", FIXTURE_DOMAIN),
            at("journey-", FIXTURE_DOMAIN),
            at("xjourney-1", FIXTURE_DOMAIN),
            at("journey", FIXTURE_DOMAIN),
        ] {
            assert!(!is_journey(&other), "{other:?} is not a journey fixture");
        }
    }

    #[test]
    fn refuses_what_is_not_an_address() {
        let bad = [
            String::new(),
            "plain".to_owned(),
            at("", "example.com"),
            at("a", ""),
            at("a", "localhost"),
            at("a", "example..com"),
            at("a..b", "example.com"),
            at(".a", "example.com"),
            at("a.", "example.com"),
            at("a b", "example.com"),
            at("a", "-example.com"),
            at("a", "example-.com"),
            at("a", "1.2.3.4"),
            at("\u{fc}", "example.com"),
            at("a", "ex\u{e4}mple.com"),
            at(&at("a", "b"), "example.com"),
            at(&"a".repeat(65), "example.com"),
        ];
        for b in &bad {
            assert!(parse(b).is_none(), "{b:?} should be refused");
        }
    }
}
