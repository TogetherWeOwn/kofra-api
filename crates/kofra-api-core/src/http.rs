use std::net::IpAddr;

/// Where a request entered the API. The shell sets it from the entry point
/// that received the request; it is never taken from the request itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ingress {
    /// The public hostname. Only API tokens are accepted.
    Public,
    /// The console's private service binding (a named entry point with no
    /// route). Console session assertions are accepted here and nowhere else.
    Console,
}

pub const READ_HEADERS: [&str; 4] = [
    "Authorization",
    crate::idempotency::HEADER,
    "User-Agent",
    "Content-Type",
];

#[derive(Debug, Clone)]
pub struct Request {
    /// Method in capitals.
    pub method: String,
    /// The path, still percent-encoded, without the query.
    pub path: String,
    /// The query string without the leading `?`, still percent-encoded.
    pub query: String,
    /// Header names in any case; repeated headers appear more than once.
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
    /// The client address as the platform reports it (never from a header
    /// the client controls).
    pub client_ip: Option<IpAddr>,
    pub ingress: Ingress,
}

impl Request {
    pub fn new(method: &str, path: &str) -> Self {
        Self {
            method: method.to_owned(),
            path: path.to_owned(),
            query: String::new(),
            headers: Vec::new(),
            body: Vec::new(),
            client_ip: None,
            ingress: Ingress::Public,
        }
    }

    pub fn header_values<'a>(&'a self, name: &'a str) -> impl Iterator<Item = &'a str> + 'a {
        debug_assert!(
            READ_HEADERS.iter().any(|h| h.eq_ignore_ascii_case(name)),
            "header {name} is not in READ_HEADERS, so the Worker does not pass it on"
        );
        self.headers
            .iter()
            .filter(move |(n, _)| n.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }

    pub fn header<'a>(&'a self, name: &'a str) -> Result<Option<&'a str>, Repeated> {
        let mut values = self.header_values(name);
        let first = values.next();
        if values.next().is_some() {
            return Err(Repeated);
        }
        Ok(first)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Repeated;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Response {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl Response {
    pub fn json(status: u16, value: &impl serde::Serialize) -> Self {
        Self {
            status,
            headers: vec![("Content-Type".into(), "application/json".into())],
            body: serde_json::to_vec(value).unwrap_or_default(),
        }
    }

    pub fn empty(status: u16) -> Self {
        Self {
            status,
            headers: Vec::new(),
            body: Vec::new(),
        }
    }

    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(n, _)| n.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }

    pub fn set_header(&mut self, name: &str, value: impl Into<String>) {
        self.headers.retain(|(n, _)| !n.eq_ignore_ascii_case(name));
        self.headers.push((name.to_owned(), value.into()));
    }

    pub fn json_body(&self) -> serde_json::Value {
        serde_json::from_slice(&self.body).unwrap_or(serde_json::Value::Null)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_listed_headers_are_read_in_any_case() {
        let mut r = Request::new("GET", "/v1/account");
        r.headers
            .push(("authorization".into(), "Bearer kofra_tok_x".into()));
        for name in READ_HEADERS {
            assert!(r.header(&name.to_ascii_uppercase()).is_ok());
        }
        assert_eq!(r.header("Authorization"), Ok(Some("Bearer kofra_tok_x")));
    }

    #[test]
    #[cfg(debug_assertions)]
    #[should_panic(expected = "not in READ_HEADERS")]
    fn a_header_the_shell_does_not_pass_on_cannot_be_read() {
        let _ = Request::new("GET", "/v1/account").header("Cookie");
    }
}
