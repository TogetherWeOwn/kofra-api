use std::{borrow::Cow, collections::HashMap, sync::OnceLock};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::http::Response;

pub const PROBLEM_HEADER: &str = "Kofra-Problem";

pub fn stored_code(status: u16, body: &[u8]) -> Option<&'static str> {
    if status < 400 {
        return None;
    }
    let value: Value = serde_json::from_slice(body).ok()?;
    let code = value.get("code")?.as_str()?;
    catalogue().get(code).map(|e| e.code.as_str())
}

#[derive(Debug, Clone, Deserialize)]
pub struct Entry {
    pub code: String,
    pub status: u16,
    pub title: String,
    pub retryable: bool,
    pub hint: String,
    #[serde(rename = "type")]
    pub type_uri: String,
    pub docs_url: String,
}

#[derive(Deserialize)]
struct Catalogue {
    errors: Vec<Entry>,
}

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

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct FieldError {
    pub code: String,
    pub detail: String,
    pub pointer: String,
}

impl FieldError {
    pub fn new(pointer: impl Into<String>, code: &str, detail: impl Into<String>) -> Self {
        Self {
            pointer: pointer.into(),
            code: code.to_owned(),
            detail: detail.into(),
        }
    }
}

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

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Problem {
    pub code: &'static str,
    pub detail: Option<String>,
    pub errors: Vec<FieldError>,
    pub retry_after: Option<u32>,
    pub headers: Vec<(String, String)>,
    /// On a 401: a token was sent but cannot be used (RFC 6750
    /// `error="invalid_token"`), as opposed to no bearer token at all.
    pub invalid_token: bool,
}

impl Problem {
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

    #[must_use]
    pub fn invalid_token(mut self) -> Self {
        self.invalid_token = true;
        self
    }

    #[must_use]
    pub fn detail(mut self, detail: impl Into<String>) -> Self {
        self.detail = Some(detail.into());
        self
    }

    #[must_use]
    pub fn errors(mut self, errors: Vec<FieldError>) -> Self {
        self.errors = errors;
        self
    }

    #[must_use]
    pub fn retry_after(mut self, seconds: u32) -> Self {
        self.retry_after = Some(seconds.max(1));
        self
    }

    #[must_use]
    pub fn header(mut self, name: &str, value: impl Into<String>) -> Self {
        self.headers.push((name.to_owned(), value.into()));
        self
    }

    pub fn status(&self) -> u16 {
        catalogue().get(self.code).map_or(500, |e| e.status)
    }

    pub fn render(&self, request_id: &str) -> Response {
        let cat = catalogue();
        let Some(entry) = cat.get(self.code).or_else(|| cat.get("internal_error")) else {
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
