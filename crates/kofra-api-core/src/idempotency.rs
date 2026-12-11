//! `Idempotency-Key` (draft-ietf-httpapi-idempotency-key-header).

use sha2::{Digest, Sha256};

use crate::problem::{FieldError, Problem};

pub const TTL_MS: u64 = 24 * 3600 * 1000;

/// The longest a handler runs before the shell answers `503`: the Workers
/// default CPU limit (30 s), applied to wall time.
pub const HANDLER_DEADLINE_MS: u64 = 30_000;

pub const LEASE_MS: u64 = 2 * HANDLER_DEADLINE_MS;
const _: () = assert!(
    LEASE_MS >= 2 * HANDLER_DEADLINE_MS,
    "a claim outlives two handler deadlines"
);

pub const HEADER: &str = "Idempotency-Key";

pub const RERUN_MARK: &str = "Kofra-Idempotency-Rerun";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stored {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Begin {
    Started {
        /// The claim time, Unix ms (the `now_ms` of the claim).
        claimed_at_ms: u64,
    },
    InFlight,
    Mismatch,
    Done(Stored),
}

pub fn parse_key(value: &str) -> Result<&str, Problem> {
    if (1..=255).contains(&value.len()) && value.bytes().all(|b| (0x21..=0x7e).contains(&b)) {
        Ok(value)
    } else {
        Err(Problem::new("validation_failed")
            .detail("The Idempotency-Key header is not valid.")
            .errors(vec![FieldError::new(
                "#header/Idempotency-Key",
                "invalid_value",
                "Use 1 to 255 printable ASCII characters.",
            )]))
    }
}

pub fn fingerprint(
    credential: &str,
    method: &str,
    path: &str,
    query: &str,
    body: &[u8],
) -> [u8; 32] {
    let mut h = Sha256::new();
    for part in [
        credential.as_bytes(),
        method.as_bytes(),
        path.as_bytes(),
        query.as_bytes(),
    ] {
        h.update((part.len() as u64).to_be_bytes());
        h.update(part);
    }
    h.update((body.len() as u64).to_be_bytes());
    h.update(body);
    h.finalize().into()
}

pub fn refusal(begin: &Begin) -> Option<Problem> {
    match begin {
        Begin::InFlight => Some(Problem::new("idempotency_key_in_use").retry_after(1)),
        Begin::Mismatch => Some(Problem::new("idempotency_key_reused")),
        Begin::Started { .. } | Begin::Done(_) => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_fingerprint_binds_every_part() {
        let base = fingerprint("tok_a", "POST", "/v1/buckets", "", b"{}");
        assert_ne!(base, fingerprint("tok_b", "POST", "/v1/buckets", "", b"{}"));
        assert_ne!(
            base,
            fingerprint("tok_a", "DELETE", "/v1/buckets", "", b"{}")
        );
        assert_ne!(
            base,
            fingerprint("tok_a", "POST", "/v1/buckets", "dry_run=true", b"{}")
        );
        assert_ne!(
            base,
            fingerprint("tok_a", "POST", "/v1/buckets", "", b"{ }")
        );
        assert_ne!(
            fingerprint("ab", "c", "", "", b""),
            fingerprint("a", "bc", "", "", b"")
        );
    }

    #[test]
    fn keys_are_printable_ascii_up_to_255() {
        assert!(parse_key("6f1c2d3e-4b5a").is_ok());
        assert!(parse_key("").is_err());
        assert!(parse_key("has space").is_err());
        assert!(parse_key(&"k".repeat(256)).is_err());
        assert!(parse_key("caf\u{e9}").is_err());
    }
}
