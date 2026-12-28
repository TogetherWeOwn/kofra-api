use std::collections::{BTreeMap, btree_map::Entry};

use serde::de::DeserializeOwned;

use crate::{
    http::Request,
    problem::{FieldError, Problem},
    router::percent_decode,
};

pub const MAX_BODY: usize = 64 * 1024;

pub const DEFAULT_LIMIT: usize = 50;
pub const MAX_LIMIT: usize = 200;

fn bad_query(name: &str, detail: &str) -> Problem {
    Problem::new("validation_failed")
        .detail(format!("The query parameter \"{name}\" is not valid."))
        .errors(vec![FieldError::new(
            format!("#query/{name}"),
            "invalid_value",
            detail,
        )])
}

#[derive(Debug, Clone, Default)]
pub struct Query(BTreeMap<String, String>);

impl Query {
    pub fn parse(raw: &str, declared: &[&str]) -> Result<Self, Problem> {
        let mut unknown: Vec<String> = Vec::new();
        let mut repeated: Vec<String> = Vec::new();
        let mut map = BTreeMap::new();
        for part in raw.split('&').filter(|p| !p.is_empty()) {
            let (name, value) = part.split_once('=').unwrap_or((part, ""));
            let Some(name) = percent_decode(name, true) else {
                if !unknown.contains(&String::new()) {
                    unknown.push(String::new());
                }
                continue;
            };
            if !declared.contains(&name.as_str()) {
                if !unknown.contains(&name) {
                    unknown.push(name);
                }
                continue;
            }
            let Some(value) = percent_decode(value, true) else {
                return Err(Problem::new("validation_failed")
                    .detail("The query has an invalid percent-encoding.")
                    .errors(vec![FieldError::new(
                        "#query",
                        "invalid_encoding",
                        "Not valid percent-encoding.",
                    )]));
            };
            match map.entry(name) {
                Entry::Vacant(entry) => {
                    entry.insert(value);
                }
                Entry::Occupied(entry) => {
                    let name = entry.key();
                    if !repeated.contains(name) {
                        repeated.push(name.clone());
                    }
                }
            }
        }
        if let Some(first) = unknown.first() {
            return Err(Problem::new("unknown_field")
                .detail(format!(
                    "The query parameter \"{first}\" is not accepted by this operation."
                ))
                .errors(
                    unknown
                        .iter()
                        .map(|n| {
                            FieldError::new(
                                format!("#query/{n}"),
                                "unknown_field",
                                "This parameter is not accepted.",
                            )
                        })
                        .collect(),
                ));
        }
        if let Some(first) = repeated.first() {
            return Err(Problem::new("validation_failed")
                .detail(format!("The query parameter \"{first}\" is repeated."))
                .errors(
                    repeated
                        .iter()
                        .map(|n| {
                            FieldError::new(
                                format!("#query/{n}"),
                                "repeated",
                                "Give this parameter once.",
                            )
                        })
                        .collect(),
                ));
        }
        Ok(Self(map))
    }

    pub fn get(&self, name: &str) -> Option<&str> {
        self.0.get(name).map(String::as_str)
    }

    pub fn limit(&self) -> Result<usize, Problem> {
        match self.get("limit") {
            None => Ok(DEFAULT_LIMIT),
            Some(v) => match v.parse::<usize>() {
                Ok(n) if (1..=MAX_LIMIT).contains(&n) && !v.starts_with('+') => Ok(n),
                _ => Err(bad_query("limit", "Use a whole number from 1 to 200.")),
            },
        }
    }

    pub fn dry_run(&self) -> Result<bool, Problem> {
        match self.get("dry_run") {
            None | Some("false") => Ok(false),
            Some("true") => Ok(true),
            Some(_) => Err(bad_query("dry_run", "Use true or false.")),
        }
    }

    pub fn cursor(&self) -> Result<Option<&str>, Problem> {
        match self.get("cursor") {
            None => Ok(None),
            Some(c) if (1..=crate::cursor::MAX_LEN).contains(&c.len()) => Ok(Some(c)),
            Some(_) => Err(bad_query(
                "cursor",
                "Use a next_cursor value the API returned.",
            )),
        }
    }

    pub fn timestamp(&self, name: &str) -> Result<Option<u64>, Problem> {
        match self.get(name) {
            None => Ok(None),
            Some(v) => crate::timefmt::parse(v).map(Some).ok_or_else(|| {
                bad_query(
                    name,
                    "Use an RFC 3339 timestamp, for example 2026-11-19T10:00:00Z.",
                )
            }),
        }
    }

    pub fn matching(
        &self,
        name: &str,
        ok: impl Fn(&str) -> bool,
        detail: &str,
    ) -> Result<Option<String>, Problem> {
        match self.get(name) {
            None => Ok(None),
            Some(v) if ok(v) => Ok(Some(v.to_owned())),
            Some(_) => Err(bad_query(name, detail)),
        }
    }

    pub fn fingerprint_form(&self) -> String {
        self.0
            .iter()
            .filter(|(n, v)| !(n.as_str() == "dry_run" && v.as_str() == "false"))
            .map(|(n, v)| format!("{}={}", encode(n), encode(v)))
            .collect::<Vec<_>>()
            .join("&")
    }

    pub fn canonical(&self, names: &[&str]) -> String {
        names
            .iter()
            .filter_map(|n| self.get(n).map(|v| format!("{n}={}", encode(v))))
            .collect::<Vec<_>>()
            .join("&")
    }
}

pub fn encode(v: &str) -> String {
    let mut out = String::with_capacity(v.len());
    push_encoded(&mut out, v);
    out
}

pub(crate) fn push_encoded(out: &mut String, value: &str) {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    for b in value.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~') {
            out.push(char::from(b));
        } else {
            out.push('%');
            out.push(char::from(HEX[usize::from(b >> 4)]));
            out.push(char::from(HEX[usize::from(b & 0x0f)]));
        }
    }
}

/// Escapes a JSON pointer token (RFC 6901).
fn escape(token: &str) -> String {
    token.replace('~', "~0").replace('/', "~1")
}

fn pointer(path: &serde_path_to_error::Path) -> String {
    use serde_path_to_error::Segment;
    let mut out = String::new();
    for seg in path.iter() {
        match seg {
            Segment::Seq { index } => out.push_str(&format!("/{index}")),
            Segment::Map { key } => out.push_str(&format!("/{}", escape(key))),
            Segment::Enum { variant } => out.push_str(&format!("/{}", escape(variant))),
            Segment::Unknown => {}
        }
    }
    out
}

fn between_backticks(msg: &str) -> Option<&str> {
    let start = msg.find('`')? + 1;
    let len = msg[start..].find('`')?;
    Some(&msg[start..start + len])
}

pub fn check_body_envelope(req: &Request) -> Result<(), Problem> {
    let content_type = req.header("Content-Type").ok().flatten().unwrap_or("");
    if content_type.contains(',') {
        return Err(
            Problem::new("unsupported_media_type").detail("Give the Content-Type header once.")
        );
    }
    let media = content_type
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    if media != "application/json" {
        let shown = if media.is_empty() {
            "no content type".to_owned()
        } else {
            media
        };
        return Err(
            Problem::new("unsupported_media_type").detail(format!("The body was sent as {shown}."))
        );
    }
    if req.body.len() > MAX_BODY {
        return Err(Problem::new("payload_too_large"));
    }
    Ok(())
}

pub fn json_body<T: DeserializeOwned>(req: &Request) -> Result<T, Problem> {
    check_body_envelope(req)?;
    // Only the syntax of the whole body. A parsed `Value` keeps the last of two
    // equal fields, so the type is read from the bytes.
    serde_json::from_slice::<serde_json::Value>(&req.body).map_err(|_| {
        Problem::new("validation_failed")
            .detail("The body is not valid JSON.")
            .errors(vec![FieldError::new(
                "",
                "invalid_json",
                "The body is not valid JSON.",
            )])
    })?;
    let mut json = serde_json::Deserializer::from_slice(&req.body);
    let mut track = serde_path_to_error::Track::new();
    T::deserialize(serde_path_to_error::Deserializer::new(
        &mut json, &mut track,
    ))
    .map_err(|e| {
        let at = pointer(&track.path());
        let msg = e.to_string();
        if msg.starts_with("unknown field") {
            let field = between_backticks(&msg).unwrap_or_default();
            let ptr = if at.ends_with(&format!("/{}", escape(field))) {
                at.clone()
            } else {
                format!("{at}/{}", escape(field))
            };
            Problem::new("unknown_field")
                .detail(format!(
                    "The field \"{ptr}\" is not accepted by this operation."
                ))
                .errors(vec![FieldError::new(
                    ptr,
                    "unknown_field",
                    "This field is not accepted.",
                )])
        } else if msg.starts_with("duplicate field") {
            let field = between_backticks(&msg).unwrap_or_default();
            Problem::new("validation_failed")
                .detail("The request has 1 invalid field(s).")
                .errors(vec![FieldError::new(
                    format!("{at}/{}", escape(field)),
                    "repeated",
                    "Send this field once.",
                )])
        } else if msg.starts_with("missing field") {
            let field = between_backticks(&msg).unwrap_or_default();
            let ptr = format!("{at}/{}", escape(field));
            Problem::new("validation_failed")
                .detail("The request has 1 invalid field(s).")
                .errors(vec![FieldError::new(
                    ptr,
                    "missing",
                    "This field is required.",
                )])
        } else {
            Problem::new("validation_failed")
                .detail("The request has 1 invalid field(s).")
                .errors(vec![FieldError::new(
                    at.clone(),
                    "invalid_value",
                    invalid_value_hint(&at),
                )])
        }
    })
}

fn invalid_value_hint(pointer: &str) -> String {
    use kofra_api_types::bounded::PresignLifetime;
    match pointer {
        "/expires_in_seconds" => format!(
            "Use a whole number from {} to {} seconds, or omit expires_in_seconds to use {} seconds.",
            PresignLifetime::MIN,
            PresignLifetime::MAX,
            PresignLifetime::DEFAULT_SECONDS,
        ),
        _ => "This value does not fit the field.".to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kofra_api_types::{AccessKeyCreate, ApiTokenCreate, BucketCreate};

    fn body(json: &str) -> Request {
        let mut r = Request::new("POST", "/v1/buckets");
        r.headers.push((
            "content-type".into(),
            "application/json; charset=utf-8".into(),
        ));
        r.body = json.as_bytes().to_vec();
        r
    }

    #[test]
    fn queries_refuse_unknown_and_repeated_parameters() {
        let q = Query::parse("limit=5&cursor=abc", &["limit", "cursor"]).expect("ok");
        assert_eq!(q.limit().expect("limit"), 5);
        let e = Query::parse("limit=5&nope=1&nope=2", &["limit"]).expect_err("unknown");
        assert_eq!(e.code, "unknown_field");
        assert_eq!(e.errors.len(), 1);
        assert_eq!(e.errors[0].pointer, "#query/nope");
        let e = Query::parse("limit=5&limit=6", &["limit"]).expect_err("repeated");
        assert_eq!(e.code, "validation_failed");
        for bad in ["0", "201", "+5", "x", ""] {
            let q = Query::parse(&format!("limit={bad}"), &["limit"]).expect("parses");
            assert!(q.limit().is_err(), "{bad}");
        }
        let q = Query::parse("dry_run=yes", &["dry_run"]).expect("parses");
        assert!(q.dry_run().is_err());
        assert_eq!(
            Query::parse("a=%zz", &["a"]).map_err(|p| p.code).err(),
            Some("validation_failed")
        );
        assert_eq!(
            Query::parse("%zz=1", &["a"]).map_err(|p| p.code).err(),
            Some("unknown_field")
        );
    }

    #[test]
    fn query_duplicate_detection_preserves_error_precedence_and_order() {
        let declared = &["limit", "cursor"];
        let repeated = Query::parse(
            "limit=5&cursor=abc&%63ursor=def&%6Cimit=6&cursor=ghi",
            declared,
        )
        .unwrap_err();
        assert_eq!(repeated.code, "validation_failed");
        assert_eq!(repeated.errors.len(), 2);
        assert_eq!(repeated.errors[0].pointer, "#query/cursor");
        assert_eq!(repeated.errors[1].pointer, "#query/limit");
        assert!(repeated.errors.iter().all(|err| err.code == "repeated"));

        let unknown = Query::parse("limit=5&limit=6&other=1", declared).unwrap_err();
        assert_eq!(unknown.code, "unknown_field");
        assert_eq!(unknown.errors[0].pointer, "#query/other");

        let malformed = Query::parse("limit=5&other=1&%6Cimit=%zz", declared).unwrap_err();
        assert_eq!(malformed.code, "validation_failed");
        assert_eq!(malformed.errors[0].code, "invalid_encoding");
    }

    #[test]
    fn bodies_answer_with_pointers() {
        let ok: BucketCreate = json_body(&body(r#"{"name":"backups"}"#)).expect("ok");
        assert_eq!(ok.name.as_str(), "backups");
        let e = json_body::<BucketCreate>(&body(r#"{"name":"backups","nmae":1}"#)).expect_err("x");
        assert_eq!(e.code, "unknown_field");
        assert_eq!(e.errors[0].pointer, "/nmae");
        let e = json_body::<BucketCreate>(&body(r#"{}"#)).expect_err("x");
        assert_eq!(
            (e.code, e.errors[0].pointer.as_str()),
            ("validation_failed", "/name")
        );
        let e = json_body::<BucketCreate>(&body(r#"{"name":"A_B"}"#)).expect_err("x");
        assert_eq!(
            (e.code, e.errors[0].pointer.as_str()),
            ("validation_failed", "/name")
        );
        let e = json_body::<ApiTokenCreate>(&body(
            r#"{"name":"x","scopes":["buckets:read","buckets:read"]}"#,
        ))
        .expect_err("repeated scope");
        assert_eq!(
            (e.code, e.errors[0].pointer.as_str()),
            ("validation_failed", "/scopes")
        );
        let e = json_body::<BucketCreate>(&body("{")).expect_err("x");
        assert_eq!(e.errors[0].code, "invalid_json");
        let e = json_body::<BucketCreate>(&body(r#"{"name":"A_B""#)).expect_err("x");
        assert_eq!(e.errors[0].code, "invalid_json", "syntax comes first");
        for (json, at) in [
            (r#"{"name":"a","name":"b","grants":[]}"#, "/name"),
            (
                r#"{"grants":[{"bucket":"photos","access":"read","access":"read_write"}]}"#,
                "/grants/0/access",
            ),
        ] {
            let e = json_body::<AccessKeyCreate>(&body(json)).expect_err("repeated field");
            assert_eq!(e.code, "validation_failed");
            assert_eq!(e.errors[0].code, "repeated");
            assert_eq!(e.errors[0].pointer, at);
        }
        let mut r = body(r#"{"name":"backups"}"#);
        r.headers.clear();
        assert_eq!(
            json_body::<BucketCreate>(&r).expect_err("x").code,
            "unsupported_media_type"
        );
        let r = body(&format!(r#"{{"name":"{}"}}"#, "a".repeat(MAX_BODY)));
        assert_eq!(
            json_body::<BucketCreate>(&r).expect_err("x").code,
            "payload_too_large"
        );
    }
}
