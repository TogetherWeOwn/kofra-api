#![allow(async_fn_in_trait)]

use std::fmt;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Method {
    Get,
    Post,
    Patch,
    Delete,
}

impl Method {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Get => "GET",
            Self::Post => "POST",
            Self::Patch => "PATCH",
            Self::Delete => "DELETE",
        }
    }
}

#[derive(Clone, PartialEq, Eq)]
pub struct Request {
    pub method: Method,
    pub path: String,
    pub headers: Vec<(&'static str, String)>,
    pub body: Option<Vec<u8>>,
}

impl Request {
    pub fn is_deferred(&self) -> bool {
        let path = self.path.split('?').next().unwrap_or_default();
        mgmt_types::paths::NOT_SERVED
            .iter()
            .any(|(method, template)| {
                *method == self.method.as_str()
                    && template.split_once("{t}").is_some_and(|(prefix, suffix)| {
                        path.strip_prefix(prefix)
                            .and_then(|tail| tail.strip_suffix(suffix))
                            .is_some_and(|id| {
                                mgmt_types::ids::valid_tenant_id(id)
                                    || mgmt_types::ids::valid_smoke_tenant_id(id)
                            })
                    })
            })
    }

    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(n, _)| n.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }
}

impl fmt::Debug for Request {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let headers: Vec<(&str, &str)> = self
            .headers
            .iter()
            .map(|(n, v)| {
                if n.eq_ignore_ascii_case("Authorization") {
                    (*n, "<redacted>")
                } else {
                    (*n, v.as_str())
                }
            })
            .collect();
        f.debug_struct("Request")
            .field("method", &self.method)
            .field("path", &self.path)
            .field("headers", &headers)
            .field("body_bytes", &self.body.as_ref().map(Vec::len))
            .finish()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Response {
    pub status: u16,
    pub retry_after: Option<String>,
    pub body: Vec<u8>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransportError {
    Unreachable,
    Local,
}

pub trait Transport {
    async fn send(&self, request: &Request) -> Result<Response, TransportError>;
}

impl<T: Transport> Transport for &T {
    async fn send(&self, request: &Request) -> Result<Response, TransportError> {
        (*self).send(request).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mgmt_types::examples::EXAMPLES;

    #[test]
    fn rollout_checks_method_and_path_but_not_the_query() {
        let deferred = [
            "Tenancy::create_principal",
            "tenant_reach",
            "delete_tenant",
            "restore_tenant",
            "events",
        ];
        for e in EXAMPLES {
            let method = match e.method {
                "DELETE" => Method::Delete,
                "GET" => Method::Get,
                "PATCH" => Method::Patch,
                "POST" => Method::Post,
                _ => panic!("unexpected fixture method"),
            };
            let request = Request {
                method,
                path: e.path.into(),
                headers: vec![],
                body: None,
            };
            assert_eq!(
                request.is_deferred(),
                deferred.contains(&e.call),
                "{}",
                e.call
            );
        }
    }
}
