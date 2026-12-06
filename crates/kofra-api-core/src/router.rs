//! Matches a request to an operation of the contract.
//!
//! The route table is `kofra_api_types::routes::OPERATIONS`, generated from
//! the contract, so a path the contract does not have cannot be served.

use kofra_api_types::routes::{OPERATIONS, Operation};

use crate::problem::{FieldError, Problem};

/// A matched operation and its decoded path parameters.
#[derive(Debug, Clone)]
pub struct Matched {
    /// The operation.
    pub op: &'static Operation,
    /// Path parameters in template order: (name, decoded value).
    pub params: Vec<(&'static str, String)>,
}

impl Matched {
    /// The path parameter `name`.
    pub fn param(&self, name: &str) -> Option<&str> {
        self.params
            .iter()
            .find(|(n, _)| *n == name)
            .map(|(_, v)| v.as_str())
    }
}

/// Decodes `%XX` escapes; `None` for a bad escape or bytes that are not UTF-8.
pub fn percent_decode(s: &str, plus_is_space: bool) -> Option<String> {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'%' => {
                let hex = bytes.get(i + 1..i + 3)?;
                let hex = std::str::from_utf8(hex).ok()?;
                out.push(u8::from_str_radix(hex, 16).ok()?);
                i += 3;
            }
            b'+' if plus_is_space => {
                out.push(b' ');
                i += 1;
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8(out).ok()
}

fn match_template<'p>(
    template: &'static str,
    path: &'p str,
) -> Option<Vec<(&'static str, &'p str)>> {
    let Some(parameter) = template.find("/{") else {
        return (template == path).then(Vec::new);
    };
    // Match the literal prefix, including the slash before the parameter.
    let (prefix, suffix) = template.split_at(parameter + 1);
    let mut t = suffix.split('/');
    let mut p = path.strip_prefix(prefix)?.split('/');
    let mut params = Vec::new();
    loop {
        match (t.next(), p.next()) {
            (None, None) => return Some(params),
            (Some(ts), Some(ps)) => {
                if let Some(name) = ts.strip_prefix('{').and_then(|r| r.strip_suffix('}')) {
                    if ps.is_empty() {
                        return None;
                    }
                    params.push((name, ps));
                } else if ts != ps {
                    return None;
                }
            }
            _ => return None,
        }
    }
}

/// The operation for `method` and `path` (still percent-encoded).
pub fn route(method: &str, path: &str) -> Result<Matched, Problem> {
    let mut allowed: Vec<&'static str> = Vec::new();
    for op in OPERATIONS {
        let Some(raw) = match_template(op.path, path) else {
            continue;
        };
        if op.method != method {
            allowed.push(op.method);
            continue;
        }
        let mut params = Vec::with_capacity(raw.len());
        for (name, value) in raw {
            let Some(decoded) = percent_decode(value, false) else {
                return Err(Problem::new("validation_failed")
                    .detail("The path has an invalid percent-encoding.")
                    .errors(vec![FieldError::new(
                        "#path",
                        "invalid_encoding",
                        "Not valid percent-encoding.",
                    )]));
            };
            params.push((name, decoded));
        }
        return Ok(Matched { op, params });
    }
    if allowed.is_empty() {
        return Err(not_found(method, path));
    }
    Err(Problem::new("method_not_allowed")
        .detail(format!(
            "{method} is not allowed on this path. Use {}.",
            join_or(&allowed)
        ))
        .header("Allow", allowed.join(", ")))
}

/// "GET", "GET or POST", "GET, POST or PUT".
fn join_or(list: &[&str]) -> String {
    match list {
        [] => String::new(),
        [only] => (*only).to_owned(),
        [head @ .., last] => format!("{} or {last}", head.join(", ")),
    }
}

/// The methods the contract gives `path`.
fn methods(path: &str) -> Vec<&'static str> {
    OPERATIONS
        .iter()
        .filter(|op| match_template(op.path, path).is_some())
        .map(|op| op.method)
        .collect()
}

/// The slip, and the methods of the operation the corrected path reaches.
fn near_miss(path: &str) -> Option<(&'static str, Vec<&'static str>)> {
    if let Some(trimmed) = path.strip_suffix('/') {
        let takes = methods(trimmed);
        if !takes.is_empty() {
            return Some(("Remove the trailing slash.", takes));
        }
    }
    if !path.starts_with("/v1") {
        let takes = methods(&format!("/v1{path}"));
        if !takes.is_empty() {
            return Some(("Paths in this API start with `/v1`.", takes));
        }
    }
    None
}

/// The refusal for a path that names no operation. Two slips are common
/// enough to name: a trailing slash and a missing `/v1`. Each is named only
/// when the corrected path is an operation of the contract, with the methods
/// to use when `method` is not one of them. The answer never repeats the
/// request's path.
///
/// The Worker answers paths outside `/v1` without calling [`route`], so it
/// uses this for the paths it leaves unrouted.
pub fn not_found(method: &str, path: &str) -> Problem {
    let problem = Problem::new("not_found");
    let Some((advice, takes)) = near_miss(path) else {
        return problem;
    };
    if takes.contains(&method) {
        problem.detail(format!("No such endpoint. {advice}"))
    } else {
        problem.detail(format!(
            "No such endpoint. {advice} That path takes {}.",
            join_or(&takes)
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_match_their_operation() {
        let m = route("GET", "/v1/buckets/backups").expect("matches");
        assert_eq!(m.op.id, "buckets.get");
        assert_eq!(m.param("bucket"), Some("backups"));
        assert_eq!(
            route("DELETE", "/v1/tokens/tok_x").expect("matches").op.id,
            "tokens.revoke"
        );
        assert_eq!(
            route("GET", "/v1/buckets/").map_err(|p| p.code).err(),
            Some("not_found")
        );
        assert_eq!(
            route("GET", "/v2/buckets").map_err(|p| p.code).err(),
            Some("not_found")
        );
        let p = route("PUT", "/v1/buckets").expect_err("405");
        assert_eq!(p.code, "method_not_allowed");
        assert_eq!(
            p.detail.as_deref(),
            Some("PUT is not allowed on this path. Use GET or POST.")
        );
        assert_eq!(
            p.headers,
            vec![("Allow".to_owned(), "GET, POST".to_owned())]
        );
        assert_eq!(
            route("GET", "/v1/buckets/a%zz").map_err(|p| p.code).err(),
            Some("validation_failed")
        );
        assert_eq!(
            route("GET", "/v1/buckets/a%2Fb")
                .expect("decodes")
                .param("bucket"),
            Some("a/b")
        );
    }

    #[test]
    fn matches_parameter_paths_only_after_the_complete_literal_prefix() {
        let m = route("GET", "/v1/buckets/backups/objects").expect("matches");
        assert_eq!(m.op.id, "objects.list");
        assert_eq!(m.param("bucket"), Some("backups"));

        for path in [
            "/v1/bucketsx/backups/objects",
            "/v1/buckets//objects",
            "/v1/buckets/backups/objects/",
            "/v1/buckets/backups/objects/extra",
        ] {
            assert_eq!(
                route("GET", path).expect_err("unmatched path").code,
                "not_found"
            );
        }
    }

    #[test]
    fn a_missing_method_names_the_methods_the_path_takes() {
        let detail = |method: &str, path: &str| route(method, path).expect_err("405").detail;
        assert_eq!(
            detail("GET", "/v1/objects/presign").as_deref(),
            Some("GET is not allowed on this path. Use POST.")
        );
        assert_eq!(
            detail("PATCH", "/v1/buckets/backups").as_deref(),
            Some("PATCH is not allowed on this path. Use GET or DELETE.")
        );
    }

    #[test]
    fn a_missing_path_names_a_trailing_slash_or_a_missing_version_only_when_that_fixes_it() {
        let detail = |path: &str| route("GET", path).expect_err("404").detail;
        let other = |method: &str, path: &str| route(method, path).expect_err("404").detail;
        let slash = Some("No such endpoint. Remove the trailing slash.".to_owned());
        let version = Some("No such endpoint. Paths in this API start with `/v1`.".to_owned());
        assert_eq!(detail("/v1/buckets/"), slash);
        assert_eq!(detail("/v1/buckets/backups/objects/"), slash);
        assert_eq!(detail("/buckets"), version);
        assert_eq!(detail("/buckets/backups/objects"), version);
        // A method the corrected path does not take is named too.
        assert_eq!(
            detail("/v1/objects/presign/").as_deref(),
            Some("No such endpoint. Remove the trailing slash. That path takes POST.")
        );
        assert_eq!(
            other("POST", "/objects/presign").as_deref(),
            Some("No such endpoint. Paths in this API start with `/v1`.")
        );
        assert_eq!(
            other("GET", "/objects/presign").as_deref(),
            Some("No such endpoint. Paths in this API start with `/v1`. That path takes POST.")
        );
        // Nothing to suggest: neither slip would reach an operation.
        for path in [
            "/",
            "/v1",
            "/v1/",
            "/v2/buckets",
            "/v1/bucket",
            "/bucket",
            "//",
            "/v1/buckets//objects",
        ] {
            assert_eq!(detail(path), None, "{path}");
        }
    }
}
