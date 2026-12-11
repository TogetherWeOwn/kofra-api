use std::fmt;

use kofra_api_core::{
    confirm::{self, Need},
    ports::{Confirmation, StorageError},
};
pub use mgmt_types::idem::TokenClass;
use mgmt_types::{headers, ids::valid_smoke_tenant_ref, paths, wire::SmokeTenantErase};

use crate::transport::{Method, Request};

#[derive(Clone)]
pub struct Tokens {
    standard: String,
    confirmed: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Pass(TokenClass);

impl Pass {
    pub(crate) const STANDARD: Pass = Pass(TokenClass::Standard);

    pub fn class(self) -> TokenClass {
        self.0
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BadToken {
    Standard,
    Confirmed,
}

pub fn well_formed(v: &str) -> bool {
    (16..=4096).contains(&v.len()) && v.bytes().all(|b| b.is_ascii_graphic())
}

impl Tokens {
    pub fn new(
        standard: impl Into<String>,
        confirmed: impl Into<String>,
    ) -> Result<Self, BadToken> {
        let (standard, confirmed) = (standard.into(), confirmed.into());
        if !well_formed(&standard) {
            return Err(BadToken::Standard);
        }
        if !well_formed(&confirmed) || confirmed == standard {
            return Err(BadToken::Confirmed);
        }
        Ok(Self {
            standard,
            confirmed,
        })
    }

    pub(crate) fn pass(
        &self,
        confirmation: Option<Confirmation<'_>>,
        need: Need,
    ) -> Result<Pass, StorageError> {
        confirm::check(confirmation, need)?;
        Ok(match need {
            Need::Nothing => Pass::STANDARD,
            Need::Confirmation | Need::Record => Pass(TokenClass::Confirmed),
        })
    }

    pub(crate) fn signup_pass(&self) -> Pass {
        Pass(TokenClass::Confirmed)
    }

    pub(crate) fn smoke_erase_request(&self, reference: String) -> Result<Request, StorageError> {
        if !valid_smoke_tenant_ref(&reference) {
            return Err(StorageError::Upstream);
        }
        let body = serde_json::to_vec(&SmokeTenantErase {
            external_ref: reference.clone(),
        })
        .map_err(|_| StorageError::Upstream)?;
        Ok(Request {
            method: Method::Post,
            path: paths::SMOKE_TENANT_ERASE.to_owned(),
            headers: vec![
                (headers::AUTHORIZATION, format!("Bearer {}", self.confirmed)),
                (headers::IDEMPOTENCY_KEY, reference),
                ("Content-Type", headers::JSON.to_owned()),
            ],
            body: Some(body),
        })
    }

    pub(crate) fn token(&self, pass: Pass) -> &str {
        match pass.0 {
            TokenClass::Standard => &self.standard,
            TokenClass::Confirmed => &self.confirmed,
        }
    }
}

impl fmt::Debug for Tokens {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Tokens")
            .field("standard", &"<secret>")
            .field("confirmed", &"<secret>")
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_confirmed_token_needs_the_confirmation_its_call_needs() {
        let t = Tokens::new("standard-token-0123456789", "confirmed-token-0123456789").unwrap();
        let console = Some(kofra_api_core::confirm::testing::CONSOLE);
        let record = Some(kofra_api_core::confirm::testing::record("cnf_1"));
        for c in [None, console, record] {
            let p = t.pass(c, Need::Nothing).unwrap();
            assert_eq!(t.token(p), "standard-token-0123456789");
        }
        let refused = Err(StorageError::ConfirmationRequired);
        assert_eq!(t.pass(None, Need::Confirmation), refused);
        assert_eq!(t.pass(None, Need::Record), refused);
        assert_eq!(t.pass(console, Need::Record), refused);
        for (c, need) in [
            (console, Need::Confirmation),
            (record, Need::Confirmation),
            (record, Need::Record),
        ] {
            let p = t.pass(c, need).unwrap();
            assert_eq!(p.class(), TokenClass::Confirmed);
            assert_eq!(t.token(p), "confirmed-token-0123456789");
        }
        assert_eq!(t.token(t.signup_pass()), "confirmed-token-0123456789");
        let shown = format!("{t:?}");
        assert!(!shown.contains("0123456789"), "{shown}");
    }

    #[test]
    fn fixture_erase_authentication_is_bound_to_the_exact_smoke_request() {
        let tokens =
            Tokens::new("standard-token-0123456789", "confirmed-token-0123456789").unwrap();
        assert!(tokens.smoke_erase_request("ws_ordinary".into()).is_err());
        let reference = "smoke-ws_0123456789abcdefghjkmnpqrs";
        let request = tokens.smoke_erase_request(reference.into()).unwrap();
        assert_eq!(request.method, Method::Post);
        assert_eq!(request.path, paths::SMOKE_TENANT_ERASE);
        assert_eq!(request.header(headers::IDEMPOTENCY_KEY), Some(reference));
        assert_eq!(
            request.header(headers::AUTHORIZATION),
            Some("Bearer confirmed-token-0123456789")
        );
        let body: SmokeTenantErase =
            serde_json::from_slice(request.body.as_deref().unwrap()).unwrap();
        assert_eq!(body.external_ref, reference);
    }

    #[test]
    fn both_tokens_must_be_well_formed_and_differ() {
        let ok = "standard-token-0123456789";
        for (s, c, want) in [
            ("short", "confirmed-token-0123456789", BadToken::Standard),
            (
                "has a space in it, sixteen+",
                "confirmed-token-0123456789",
                BadToken::Standard,
            ),
            (ok, "short", BadToken::Confirmed),
            (ok, "tab\tin-the-confirmed-token", BadToken::Confirmed),
            (ok, ok, BadToken::Confirmed),
        ] {
            assert_eq!(Tokens::new(s, c).err(), Some(want), "{s} {c}");
        }
        let long = "x".repeat(4097);
        assert_eq!(Tokens::new(ok, long).err(), Some(BadToken::Confirmed));
    }
}
