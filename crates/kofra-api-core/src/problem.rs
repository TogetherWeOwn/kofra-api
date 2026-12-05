//! RFC 9457 problem details built from the error catalogue.
//!
//! Every error answer is made here, from a code in `generated/errors.json`.
//! A code that is not in the catalogue is a bug: it is answered as
//! `internal_error`, so no text that the catalogue does not hold can reach a
//! client. Upstream errors become a catalogue code before they reach this
//! module ([`crate::ports::StorageError`]).

use std::{borrow::Cow, collections::HashMap, sync::OnceLock};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::http::Response;

/// Internal response header with the problem's catalogue code, for the
/// Worker's request log line. The Worker's `entry.mjs` removes it before
/// the answer leaves, so it is not part of the contract.
pub const PROBLEM_HEADER: &str = "Kofra-Problem";

/// The catalogue code of a stored problem answer (an idempotent replay),
/// for [`PROBLEM_HEADER`]; `None` unless the body names a catalogue code.
pub fn stored_code(status: u16, body: &[u8]) -> Option<&'static str> {
    if status < 400 {
        return None;
    }
    let value: Value = serde_json::from_slice(body).ok()?;
    let code = value.get("code")?.as_str()?;
    catalogue().get(code).map(|e| e.code.as_str())
}

/// One entry of the error catalogue.
#[derive(Debug, Clone, Deserialize)]
pub struct Entry {
    /// The stable machine name.
    pub code: String,
    /// HTTP status.
    pub status: u16,
    /// Short title.
    pub title: String,
    /// Whether the same request may be sent again.
    pub retryable: bool,
    /// What to do next, in one sentence.
    pub hint: String,
    /// The `type` URI.
    #[serde(rename = "type")]
    pub type_uri: String,
    /// The Markdown documentation page.
    pub docs_url: String,
}

#[derive(Deserialize)]
struct Catalogue {
    errors: Vec<Entry>,
}

/// The error catalogue, by code.
pub fn catalogue() -> &'static HashMap<String, Entry> {
    static CAT: OnceLock<HashMap<String, Entry>> = OnceLock::new();
    CAT.get_or_init(|| {
        let cat: Catalogue = serde_json::from_str(kofra_api_types::ERRORS_JSON)
            .unwrap_or(Catalogue { errors: Vec::new() });
        cat.errors
            .into_iter()
            .map(|e| (e.code.clone(), e))
            .collect()
    })
}

/// One field-level error (`errors[]` in the problem body).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct FieldError {
    /// Machine name of the field error.
    pub code: String,
    /// One sentence for people.
    pub detail: String,
    /// JSON pointer, or `#query/<name>`, `#path/<name>`, `#header/<name>`.
    pub pointer: String,
}

impl FieldError {
    /// A field error.
    pub fn new(pointer: impl Into<String>, code: &str, detail: impl Into<String>) -> Self {
        Self {
            pointer: pointer.into(),
            code: code.to_owned(),
            detail: detail.into(),
        }
    }
}

// Keep the field order of the previous JSON object, including in FieldError.
#[derive(Serialize)]
struct ProblemBody<'a> {
    code: &'a str,
    detail: &'a str,
    docs_url: &'a str,
    #[serde(skip_serializing_if = "<[FieldError]>::is_empty")]
    errors: &'a [FieldError],
    hint: &'a str,
    request_id: &'a str,
    retryable: bool,
    status: u16,
    title: &'a str,
    #[serde(rename = "type")]
    type_uri: &'a str,
}

/// An error answer, before it is rendered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Problem {
    /// A code of the error catalogue.
    pub code: &'static str,
    /// The `detail` sentence; the catalogue title when `None`.
    pub detail: Option<String>,
    /// Field errors.
    pub errors: Vec<FieldError>,
    /// Seconds for `Retry-After` (retryable codes only; 1 when not given).
    pub retry_after: Option<u32>,
    /// Extra headers (`Allow` on 405).
    pub headers: Vec<(String, String)>,
    /// On a 401: a token was sent but cannot be used (RFC 6750
    /// `error="invalid_token"`), as opposed to no bearer token at all.
    pub invalid_token: bool,
}

impl Problem {
    /// The problem `code` with the catalogue's title as detail.
    pub fn new(code: &'static str) -> Self {
        Self {
            code,
            detail: None,
            errors: Vec::new(),
            retry_after: None,
            headers: Vec::new(),
            invalid_token: false,
        }
    }

    /// Marks a 401 as "a token was sent but cannot be used".
    #[must_use]
    pub fn invalid_token(mut self) -> Self {
        self.invalid_token = true;
        self
    }

    /// Sets the detail sentence.
    #[must_use]
    pub fn detail(mut self, detail: impl Into<String>) -> Self {
        self.detail = Some(detail.into());
        self
    }

    /// Adds field errors.
    #[must_use]
    pub fn errors(mut self, errors: Vec<FieldError>) -> Self {
        self.errors = errors;
        self
    }

    /// Sets `Retry-After`.
    #[must_use]
    pub fn retry_after(mut self, seconds: u32) -> Self {
        self.retry_after = Some(seconds.max(1));
        self
    }

    /// Adds a header.
    #[must_use]
    pub fn header(mut self, name: &str, value: impl Into<String>) -> Self {
        self.headers.push((name.to_owned(), value.into()));
        self
    }

    /// The HTTP status of this problem.
    pub fn status(&self) -> u16 {
        catalogue().get(self.code).map_or(500, |e| e.status)
    }

    /// The problem as a response carrying `request_id`, with its code in
    /// [`PROBLEM_HEADER`].
    pub fn render(&self, request_id: &str) -> Response {
        let cat = catalogue();
        let Some(entry) = cat.get(self.code).or_else(|| cat.get("internal_error")) else {
            // The catalogue is compiled in; this is unreachable unless
            // the build is broken. Answer without any body text.
            return Response::empty(500);
        };
        let known_code = entry.code == self.code;
        let detail = match (known_code, self.detail.as_deref()) {
            (true, Some(detail)) => Cow::Borrowed(detail),
            _ => Cow::Owned(format!("{}.", entry.title)),
        };
        let body = ProblemBody {
            code: &entry.code,
            detail: &detail,
            docs_url: &entry.docs_url,
            errors: if known_code { &self.errors } else { &[] },
            hint: &entry.hint,
            request_id,
            retryable: entry.retryable,
            status: entry.status,
            title: &entry.title,
            type_uri: &entry.type_uri,
        };
        let mut resp = Response::json(entry.status, &body);
        resp.set_header("Content-Type", "application/problem+json");
        // For the request log line only: `entry.mjs` reads and removes it.
        resp.set_header(PROBLEM_HEADER, entry.code.as_str());
        if entry.retryable {
            resp.set_header("Retry-After", self.retry_after.unwrap_or(1).to_string());
        }
        if entry.status == 401 {
            let challenge = if entry.code == "unauthenticated" && !self.invalid_token {
                r#"Bearer realm="kofra""#
            } else {
                r#"Bearer realm="kofra", error="invalid_token""#
            };
            resp.set_header("WWW-Authenticate", challenge);
        }
        if known_code {
            for (n, v) in &self.headers {
                resp.set_header(n, v.clone());
            }
        }
        resp
    }
}

impl From<crate::ports::PortError> for Problem {
    fn from(e: crate::ports::PortError) -> Self {
        match e {
            crate::ports::PortError::Unavailable { retry_after } => {
                Problem::new("service_unavailable").retry_after(retry_after)
            }
            crate::ports::PortError::Internal => Problem::new("internal_error"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_code_outside_the_catalogue_becomes_internal_error() {
        let r = Problem::new("no_such_code")
            .detail("raw upstream text")
            .errors(vec![FieldError::new(
                "/x",
                "invalid_value",
                "raw field text",
            )])
            .header("X-Extra", "raw header text")
            .render("req_x");
        let body = r.json_body();
        assert_eq!(r.status, 500);
        assert_eq!(body["code"], "internal_error");
        assert!(!String::from_utf8_lossy(&r.body).contains("raw upstream text"));
        assert!(body.get("errors").is_none());
        assert_eq!(r.header("X-Extra"), None);
        // The log line's error class is the code the client got.
        assert_eq!(r.header(PROBLEM_HEADER), Some("internal_error"));
        let r = Problem::new("not_found").render("req_x");
        assert_eq!(r.header(PROBLEM_HEADER), Some("not_found"));
    }

    #[test]
    fn a_validation_problem_preserves_wire_bytes() {
        use serde_json::json;

        let code = "validation_failed";
        let request_id = "req_test";
        let detail = "Use a valid \"café\" name.\n";
        let errors = vec![
            FieldError::new("/name", "invalid_value", "Use one line.\n"),
            FieldError::new("/region", "required", "Choose a region."),
        ];
        let response = Problem::new(code)
            .detail(detail)
            .errors(errors)
            .render(request_id);
        let entry = &catalogue()[code];
        let expected = json!({
            "code": code,
            "detail": detail,
            "docs_url": entry.docs_url,
            "errors": [
                {"code": "invalid_value", "detail": "Use one line.\n", "pointer": "/name"},
                {"code": "required", "detail": "Choose a region.", "pointer": "/region"},
            ],
            "hint": entry.hint,
            "request_id": request_id,
            "retryable": entry.retryable,
            "status": entry.status,
            "title": entry.title,
            "type": entry.type_uri,
        });
        assert_eq!(response.body, serde_json::to_vec(&expected).unwrap());
        let response = Problem::new(code).render(request_id);
        assert!(response.json_body().get("errors").is_none());
    }

    #[test]
    fn retryable_codes_carry_retry_after_and_401_a_challenge() {
        let r = Problem::new("rate_limited").retry_after(7).render("req_x");
        assert_eq!(r.status, 429);
        assert_eq!(r.header("Retry-After"), Some("7"));
        assert_eq!(r.header("Content-Type"), Some("application/problem+json"));
        let r = Problem::new("unauthenticated").render("req_x");
        assert_eq!(
            r.header("WWW-Authenticate"),
            Some(r#"Bearer realm="kofra""#)
        );
        let r = Problem::new("token_expired").render("req_x");
        assert_eq!(
            r.header("WWW-Authenticate"),
            Some(r#"Bearer realm="kofra", error="invalid_token""#)
        );
    }
}
