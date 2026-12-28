mod common;

use std::collections::{BTreeMap, BTreeSet};

use common::*;
use kofra_api_core::{
    cursor,
    http::{Request, Response},
    idempotency, ids,
    memory::MAX_BUCKETS,
    ports::{IdempotencyStore, PortError, StorageError},
};
use kofra_api_types as t;
use serde::Deserialize;
use serde_json::{Value, json};

#[derive(Deserialize)]
struct CatalogueFile {
    errors: Vec<CatalogueError>,
}

#[derive(Deserialize)]
struct CatalogueError {
    code: String,
    status: u16,
    title: String,
    retryable: bool,
    hint: String,
    #[serde(rename = "type")]
    type_uri: String,
    docs_url: String,
}

struct Contract {
    catalogue: BTreeMap<String, CatalogueError>,
    operations: BTreeMap<String, ContractOp>,
    path_methods: BTreeMap<String, BTreeSet<String>>,
}

struct ContractOp {
    id: String,
    method: String,
    path: String,
    declared_errors: BTreeSet<String>,
    responses: BTreeMap<u16, ContractErrorResponse>,
    params: BTreeSet<(String, String)>,
}

struct ContractErrorResponse {
    example_codes: BTreeSet<String>,
    headers: BTreeSet<String>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Challenge {
    None,
    RealmOnly,
    InvalidToken,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RateLimitExpect {
    Required,
    PreAdmitAbsent,
}

#[derive(Clone, Copy)]
struct Expect<'a> {
    challenge: Challenge,
    rate_limit: RateLimitExpect,
    allow_methods: Option<&'a BTreeSet<String>>,
    caller_secret: Option<&'a str>,
}

impl Default for Expect<'_> {
    fn default() -> Self {
        Self {
            challenge: Challenge::None,
            rate_limit: RateLimitExpect::Required,
            allow_methods: None,
            caller_secret: None,
        }
    }
}

const UNREACHABLE_OP_ERRORS: &[(&str, &str)] = &[
    ("tokens.verify", "insufficient_scope"),
    ("account.get", "role_forbidden"),
    ("usage.get", "role_forbidden"),
    ("usage.days", "role_forbidden"),
    ("usage.buckets", "role_forbidden"),
    ("tokens.list", "role_forbidden"),
    ("tokens.verify", "role_forbidden"),
    ("tokens.revoke", "role_forbidden"),
    ("tokens.roll", "role_forbidden"),
    ("tokens.list", "account_unavailable"),
    ("tokens.revoke", "account_unavailable"),
    ("audit.list", "account_unavailable"),
    ("account.cancel_deletion", "deletion_final"),
];

const ROUTING_CATALOGUE_ERRORS: &[&str] = &["not_found", "method_not_allowed"];
const UNMAPPED_CATALOGUE_ERRORS: &[&str] = &["upload_limit_reached"];
const FIELD_ERROR_CODES: &[&str] = &["validation_failed", "unknown_field", "invalid_bucket_name"];
const PROBLEM_REQUIRED_KEYS: &[&str] = &[
    "code",
    "detail",
    "docs_url",
    "hint",
    "request_id",
    "retryable",
    "status",
    "title",
    "type",
];

fn load_contract() -> Contract {
    let cat: CatalogueFile = serde_json::from_str(t::ERRORS_JSON).expect("errors.json");
    let mut catalogue = BTreeMap::new();
    for entry in cat.errors {
        let prev = catalogue.insert(entry.code.clone(), entry);
        assert!(prev.is_none(), "duplicate code in errors.json");
    }

    let spec: Value = serde_json::from_str(t::OPENAPI_JSON).expect("openapi.json");
    let mut operations = BTreeMap::new();
    let mut path_methods: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();

    for (path, item) in spec["paths"].as_object().expect("paths") {
        for method in ["get", "post", "put", "patch", "delete"] {
            let Some(op) = item.get(method) else {
                continue;
            };
            let id = op["operationId"].as_str().expect("operationId").to_owned();
            let method_upper = method.to_ascii_uppercase();
            path_methods
                .entry(path.clone())
                .or_default()
                .insert(method_upper.clone());

            let declared_errors: BTreeSet<String> = op["x-kofra-errors"]
                .as_array()
                .expect("x-kofra-errors")
                .iter()
                .map(|v| v.as_str().expect("error code").to_owned())
                .collect();

            let mut responses = BTreeMap::new();
            let mut example_union = BTreeSet::new();
            for (status_str, resp) in op["responses"].as_object().expect("responses") {
                let status: u16 = status_str.parse().expect("status number");
                if status < 400 {
                    continue;
                }
                let examples = resp["content"]["application/problem+json"]["examples"]
                    .as_object()
                    .expect("problem examples");
                let mut example_codes = BTreeSet::new();
                for (name, ex) in examples {
                    assert_eq!(
                        ex["value"]["code"].as_str(),
                        Some(name.as_str()),
                        "{id} {status} example key mismatch"
                    );
                    assert_eq!(
                        ex["value"]["status"].as_u64(),
                        Some(u64::from(status)),
                        "{id} {status} {name} example status mismatch"
                    );
                    example_codes.insert(name.clone());
                    example_union.insert(name.clone());
                }
                let headers: BTreeSet<String> = resp["headers"]
                    .as_object()
                    .expect("response headers")
                    .keys()
                    .cloned()
                    .collect();
                responses.insert(
                    status,
                    ContractErrorResponse {
                        example_codes,
                        headers,
                    },
                );
            }
            assert_eq!(
                declared_errors, example_union,
                "{id}: x-kofra-errors diverges from response examples"
            );
            let mut params = BTreeSet::new();
            for list in [item.get("parameters"), op.get("parameters")] {
                if let Some(arr) = list.and_then(Value::as_array) {
                    for raw in arr {
                        let resolved = match raw.get("$ref").and_then(Value::as_str) {
                            Some(r) => spec.pointer(r.trim_start_matches('#')).expect("param ref"),
                            None => raw,
                        };
                        let loc = resolved["in"].as_str().expect("param in").to_owned();
                        let name = resolved["name"]
                            .as_str()
                            .expect("param name")
                            .to_ascii_lowercase();
                        params.insert((loc, name));
                    }
                }
            }
            let prev = operations.insert(
                id.clone(),
                ContractOp {
                    id,
                    method: method_upper,
                    path: path.clone(),
                    declared_errors,
                    responses,
                    params,
                },
            );
            assert!(prev.is_none(), "duplicate operationId");
        }
    }

    Contract {
        catalogue,
        operations,
        path_methods,
    }
}

fn header_values<'a>(resp: &'a Response, name: &str) -> Vec<&'a str> {
    resp.headers
        .iter()
        .filter(|(n, _)| n.eq_ignore_ascii_case(name))
        .map(|(_, v)| v.as_str())
        .collect()
}

fn valid_rate_limit_header(value: &str) -> Option<(&str, u32, u32)> {
    let mut parts = value.split(';');
    let name = parts.next()?.strip_prefix('"')?.strip_suffix('"')?;
    if name.is_empty() {
        return None;
    }
    let rem = parts.next()?.strip_prefix("r=")?.parse::<u32>().ok()?;
    let reset = parts.next()?.strip_prefix("t=")?.parse::<u32>().ok()?;
    if parts.next().is_some() {
        return None;
    }
    Some((name, rem, reset))
}

fn valid_rate_limit_policy_header(value: &str) -> bool {
    let items: Vec<&str> = value.split(", ").collect();
    !items.is_empty()
        && items.iter().all(|item| {
            let mut parts = item.split(';');
            let Some(name) = parts
                .next()
                .and_then(|s| s.strip_prefix('"'))
                .and_then(|s| s.strip_suffix('"'))
            else {
                return false;
            };
            let q = parts
                .next()
                .and_then(|s| s.strip_prefix("q="))
                .and_then(|s| s.parse::<u32>().ok());
            let w = parts
                .next()
                .and_then(|s| s.strip_prefix("w="))
                .and_then(|s| s.parse::<u32>().ok());
            !name.is_empty()
                && q.is_some_and(|v| v >= 1)
                && w.is_some_and(|v| v >= 1)
                && parts.next().is_none()
        })
}

fn valid_pointer(pointer: &str) -> bool {
    pointer.is_empty()
        || pointer.starts_with('/')
        || pointer.starts_with("#query/")
        || pointer.starts_with("#path/")
        || pointer.starts_with("#header/")
}

fn assert_error_response(
    contract: &Contract,
    op: Option<&ContractOp>,
    expected_code: &str,
    expect: Expect<'_>,
    resp: &Response,
) {
    let ctx = match op {
        Some(op) => format!("{} ({} {}) -> {expected_code}", op.id, op.method, op.path),
        None => format!("routing -> {expected_code}"),
    };
    let entry = contract
        .catalogue
        .get(expected_code)
        .unwrap_or_else(|| panic!("{ctx}: missing from errors.json"));

    assert_eq!(resp.status, entry.status, "{ctx}: HTTP status");
    if let Some(op) = op {
        assert!(
            op.declared_errors.contains(expected_code),
            "{ctx}: not in x-kofra-errors"
        );
        let declared = op
            .responses
            .get(&resp.status)
            .unwrap_or_else(|| panic!("{ctx}: status {} not declared in OpenAPI", resp.status));
        assert!(
            declared.example_codes.contains(expected_code),
            "{ctx}: code not in OpenAPI status {} examples",
            resp.status
        );
        if entry.retryable {
            assert!(
                declared.headers.contains("Retry-After"),
                "{ctx}: retryable error missing Retry-After in OpenAPI"
            );
        }
        if entry.status == 401 {
            assert!(
                declared.headers.contains("WWW-Authenticate"),
                "{ctx}: 401 missing WWW-Authenticate in OpenAPI"
            );
        }
    }

    assert_eq!(
        header_values(resp, "Content-Type"),
        vec!["application/problem+json"],
        "{ctx}: Content-Type"
    );
    let rids = header_values(resp, "Kofra-Request-Id");
    assert_eq!(rids.len(), 1, "{ctx}: Kofra-Request-Id count");
    let rid = rids[0];
    assert!(ids::is_id(rid, "req"), "{ctx}: Kofra-Request-Id {rid}");
    assert_eq!(
        header_values(resp, "Cache-Control"),
        vec!["no-store"],
        "{ctx}: Cache-Control"
    );
    assert_eq!(
        header_values(resp, "X-Content-Type-Options"),
        vec!["nosniff"],
        "{ctx}: X-Content-Type-Options"
    );

    if entry.retryable {
        let ra = header_values(resp, "Retry-After");
        assert_eq!(ra.len(), 1, "{ctx}: Retry-After required");
        let parsed: u32 = ra[0]
            .parse()
            .unwrap_or_else(|_| panic!("{ctx}: non-integer Retry-After {:?}", ra[0]));
        assert!(
            parsed >= 1 && ra[0] == parsed.to_string(),
            "{ctx}: invalid Retry-After {:?}",
            ra[0]
        );
    } else {
        assert!(
            header_values(resp, "Retry-After").is_empty(),
            "{ctx}: unexpected Retry-After on non-retryable error"
        );
    }

    match expect.challenge {
        Challenge::None => {
            assert_ne!(entry.status, 401, "{ctx}: 401 must expect a challenge");
            assert!(
                header_values(resp, "WWW-Authenticate").is_empty(),
                "{ctx}: unexpected WWW-Authenticate"
            );
        }
        Challenge::RealmOnly => {
            assert_eq!(
                header_values(resp, "WWW-Authenticate"),
                vec![r#"Bearer realm="kofra""#],
                "{ctx}: WWW-Authenticate realm-only"
            );
        }
        Challenge::InvalidToken => {
            assert_eq!(
                header_values(resp, "WWW-Authenticate"),
                vec![r#"Bearer realm="kofra", error="invalid_token""#],
                "{ctx}: WWW-Authenticate invalid_token"
            );
        }
    }

    if let Some(expected_allow) = expect.allow_methods {
        let allow = header_values(resp, "Allow");
        assert_eq!(allow.len(), 1, "{ctx}: Allow header required");
        let got: BTreeSet<String> = allow[0]
            .split(',')
            .map(|m| m.trim().to_owned())
            .filter(|m| !m.is_empty())
            .collect();
        assert_eq!(
            &got, expected_allow,
            "{ctx}: Allow header methods (got={got:?} expected={expected_allow:?})"
        );
    } else {
        assert!(
            header_values(resp, "Allow").is_empty(),
            "{ctx}: unexpected Allow header"
        );
    }

    match expect.rate_limit {
        RateLimitExpect::Required => {
            let rl = header_values(resp, "RateLimit");
            let rlp = header_values(resp, "RateLimit-Policy");
            assert_eq!(rl.len(), 1, "{ctx}: RateLimit header required");
            assert_eq!(rlp.len(), 1, "{ctx}: RateLimit-Policy header required");
            let (_, rem, reset) = valid_rate_limit_header(rl[0])
                .unwrap_or_else(|| panic!("{ctx}: invalid RateLimit {:?}", rl[0]));
            assert!(
                valid_rate_limit_policy_header(rlp[0]),
                "{ctx}: invalid RateLimit-Policy {:?}",
                rlp[0]
            );
            if expected_code == "rate_limited" {
                assert_eq!(rem, 0, "{ctx}: rate_limited must report r=0");
                assert!(reset >= 1, "{ctx}: rate_limited must report t>=1");
            }
        }
        RateLimitExpect::PreAdmitAbsent => {
            assert!(
                header_values(resp, "RateLimit").is_empty(),
                "{ctx}: unexpected RateLimit before admission"
            );
            if let Some(policy) = resp.header("RateLimit-Policy") {
                assert!(
                    valid_rate_limit_policy_header(policy),
                    "{ctx}: invalid RateLimit-Policy {policy:?}"
                );
            }
        }
    }

    let body: Value = serde_json::from_slice(&resp.body)
        .unwrap_or_else(|e| panic!("{ctx}: invalid JSON body: {e}"));
    let obj = body
        .as_object()
        .unwrap_or_else(|| panic!("{ctx}: body is not a JSON object"));
    let typed: t::Problem = serde_json::from_value(body.clone())
        .unwrap_or_else(|e| panic!("{ctx}: body failed Problem schema: {e}\n{body:#}"));
    let back = serde_json::to_value(&typed).expect("serialize Problem");
    assert_eq!(back, body, "{ctx}: Problem body has unexpected fields");

    for key in PROBLEM_REQUIRED_KEYS {
        assert!(obj.contains_key(*key), "{ctx}: missing field {key}");
    }
    for key in obj.keys() {
        assert!(
            PROBLEM_REQUIRED_KEYS.contains(&key.as_str()) || key == "errors",
            "{ctx}: extra Problem key {key}"
        );
    }

    assert_eq!(
        body["code"].as_str(),
        Some(entry.code.as_str()),
        "{ctx}: code"
    );
    assert_eq!(
        body["status"].as_u64(),
        Some(u64::from(entry.status)),
        "{ctx}: body.status"
    );
    assert_eq!(
        body["title"].as_str(),
        Some(entry.title.as_str()),
        "{ctx}: title"
    );
    assert_eq!(
        body["hint"].as_str(),
        Some(entry.hint.as_str()),
        "{ctx}: hint"
    );
    assert_eq!(
        body["type"].as_str(),
        Some(entry.type_uri.as_str()),
        "{ctx}: type"
    );
    assert_eq!(
        body["docs_url"].as_str(),
        Some(entry.docs_url.as_str()),
        "{ctx}: docs_url"
    );
    assert_eq!(
        body["retryable"].as_bool(),
        Some(entry.retryable),
        "{ctx}: retryable"
    );
    assert_eq!(
        body["request_id"].as_str(),
        Some(rid),
        "{ctx}: body.request_id must match Kofra-Request-Id"
    );
    assert!(
        body["detail"].as_str().is_some_and(|d| !d.is_empty()),
        "{ctx}: detail must be non-empty"
    );

    if FIELD_ERROR_CODES.contains(&expected_code) {
        let errs = body["errors"]
            .as_array()
            .unwrap_or_else(|| panic!("{ctx}: expected non-empty errors array\n{body:#}"));
        assert!(!errs.is_empty(), "{ctx}: errors array must not be empty");
        for fe in errs {
            let fe_obj = fe.as_object().expect("FieldError object");
            assert_eq!(fe_obj.len(), 3, "{ctx}: FieldError must have 3 fields");
            let ptr = fe_obj["pointer"].as_str().expect("pointer");
            let fe_code = fe_obj["code"].as_str().expect("field code");
            let fe_detail = fe_obj["detail"].as_str().expect("field detail");
            assert!(valid_pointer(ptr), "{ctx}: bad pointer {ptr:?}");
            assert!(!fe_code.is_empty(), "{ctx}: empty field error code");
            assert!(!fe_detail.is_empty(), "{ctx}: empty field error detail");
            if expected_code == "unknown_field" {
                assert_eq!(fe_code, "unknown_field", "{ctx}: FieldError code");
            }
            if let Some(op) = op
                && let Some(rest) = ptr.strip_prefix('#')
                && let Some((loc, name)) = rest.split_once('/')
            {
                let declared = op
                    .params
                    .contains(&(loc.to_owned(), name.to_ascii_lowercase()));
                if expected_code == "unknown_field" {
                    assert!(
                        !declared,
                        "{ctx}: unknown_field pointer {ptr:?} names a declared parameter"
                    );
                } else if expected_code == "validation_failed" {
                    assert!(
                        declared,
                        "{ctx}: validation_failed pointer {ptr:?} does not name a declared parameter"
                    );
                }
            }
        }
        if expected_code == "invalid_bucket_name" {
            assert!(
                errs.iter()
                    .any(|fe| fe["pointer"] == "/name" && fe["code"] == "invalid_bucket_name"),
                "{ctx}: missing /name invalid_bucket_name pointer"
            );
        }
    } else {
        assert!(
            body.get("errors").is_none(),
            "{ctx}: non-field error must not include errors"
        );
    }

    if let Some(secret) = expect.caller_secret {
        let raw_body = String::from_utf8_lossy(&resp.body);
        assert!(!raw_body.contains(secret), "{ctx}: leaked secret in body");
        for (n, v) in &resp.headers {
            assert!(!v.contains(secret), "{ctx}: leaked secret in header {n}");
        }
    }
}

struct FixtureIds {
    read_key: String,
    write_key: String,
    target_token: String,
}

fn seed_fixture() -> (H, String, FixtureIds) {
    let h = setup();
    let owner = h.owner();
    let rk = h.call(
        "POST",
        "/v1/keys",
        &owner,
        Some(json!({
            "name": "ro-key",
            "grants": [{ "bucket": "photos", "access": "read" }]
        })),
    );
    assert_eq!(rk.status, 201);
    let read_key = rk.json_body()["id"]
        .as_str()
        .expect("read key id")
        .to_owned();

    let wk = h.console_call(
        "POST",
        "/v1/keys",
        "usr_owner",
        Some(json!({
            "name": "rw-key",
            "grants": [{ "bucket": "photos", "access": "read_write" }]
        })),
    );
    assert_eq!(wk.status, 201);
    let write_key = wk.json_body()["id"]
        .as_str()
        .expect("write key id")
        .to_owned();

    let (_, target_token) = h.token(Tok {
        scopes: &["buckets:read"],
        ..Tok::default()
    });
    h.api.ports.env.advance(10_000);
    (
        h,
        owner,
        FixtureIds {
            read_key,
            write_key,
            target_token,
        },
    )
}

fn concrete_path(op: &ContractOp, ids: &FixtureIds) -> String {
    op.path
        .replace("{bucket}", "photos")
        .replace("{key_id}", &ids.read_key)
        .replace("{token_id}", &ids.target_token)
}

fn valid_body(op_id: &str) -> Option<Value> {
    match op_id {
        "buckets.create" => Some(json!({ "name": "fresh-bucket" })),
        "keys.create" => Some(json!({
            "name": "k1",
            "grants": [{ "bucket": "photos", "access": "read" }]
        })),
        "keys.update" => Some(json!({ "name": "renamed-key" })),
        "tokens.create" => Some(json!({
            "name": "tok-new",
            "scopes": ["buckets:read"]
        })),
        "objects.presign" => Some(json!({ "bucket": "photos", "key": "a.txt", "method": "GET" })),
        "objects.presign_write" => Some(json!({
            "bucket": "photos",
            "op": "put",
            "key": "a.txt"
        })),
        _ => None,
    }
}

fn required_scope(op_id: &str) -> Option<&'static str> {
    t::routes::OPERATIONS
        .iter()
        .find(|o| o.id == op_id)
        .and_then(|o| o.scopes.first().copied())
}

fn forbidden_role_user(op_id: &str) -> Option<&'static str> {
    match op_id {
        "account.delete" | "account.cancel_deletion" => Some("usr_admin"),
        "buckets.list"
        | "buckets.create"
        | "buckets.get"
        | "buckets.delete"
        | "objects.list"
        | "keys.list"
        | "keys.create"
        | "keys.update"
        | "keys.revoke"
        | "keys.rotate"
        | "events.list"
        | "audit.list"
        | "objects.presign"
        | "objects.presign_write" => Some("usr_billing"),
        "tokens.create" => Some("usr_viewer"),
        _ => None,
    }
}

fn build_request(
    h: &H,
    method: &str,
    target: &str,
    bearer: Option<&str>,
    body: Option<Value>,
) -> Request {
    let mut r = h.req(method, target, bearer);
    if let Some(b) = body {
        r = H::with_body(r, &b);
    }
    r
}

fn build_console_request(
    h: &H,
    method: &str,
    target: &str,
    user: &str,
    body: Option<Value>,
) -> Request {
    let mut r = h.console_req(method, target, user);
    if let Some(b) = body {
        r = H::with_body(r, &b);
    }
    r
}

fn send_raw(h: &H, req: Request) -> Response {
    pollster::block_on(h.api.handle(req))
}

fn execute_op_error(op: &ContractOp, code: &str) -> (Response, Expect<'static>, Option<String>) {
    let (h, owner, ids) = seed_fixture();
    let path = concrete_path(op, &ids);
    let body = valid_body(&op.id);

    match code {
        "unauthenticated" => {
            let r = build_request(&h, &op.method, &path, None, body);
            (
                send_raw(&h, r),
                Expect {
                    challenge: Challenge::RealmOnly,
                    rate_limit: RateLimitExpect::PreAdmitAbsent,
                    ..Expect::default()
                },
                None,
            )
        }
        "token_expired" => {
            let (tok, _) = h.token(Tok {
                expires_in: 1_000,
                ..Tok::default()
            });
            h.api.ports.env.advance(2_000);
            let r = build_request(&h, &op.method, &path, Some(&tok), body);
            (
                send_raw(&h, r),
                Expect {
                    challenge: Challenge::InvalidToken,
                    rate_limit: RateLimitExpect::PreAdmitAbsent,
                    ..Expect::default()
                },
                Some(tok),
            )
        }
        "insufficient_scope" => {
            let needed = required_scope(&op.id).expect("reachable op has required scope");
            let scopes: Vec<&str> = Tok::default()
                .scopes
                .iter()
                .copied()
                .filter(|s| *s != needed && !(needed == "tokens:read" && *s == "tokens:write"))
                .collect();
            let (tok, _) = h.token(Tok {
                scopes: &scopes,
                ..Tok::default()
            });
            let r = build_request(&h, &op.method, &path, Some(&tok), body);
            (send_raw(&h, r), Expect::default(), Some(tok))
        }
        "role_forbidden" => {
            let user = forbidden_role_user(&op.id).expect("reachable op has forbidden role");
            let req = if op.id == "tokens.create" {
                build_console_request(
                    &h,
                    &op.method,
                    &path,
                    user,
                    Some(json!({ "name": "forbidden", "scopes": ["buckets:write"] })),
                )
            } else {
                build_console_request(&h, &op.method, &path, user, body)
            };
            (send_raw(&h, req), Expect::default(), None)
        }
        "ip_not_allowed" => {
            let (tok, _) = h.token(Tok {
                ips: Some(&["198.51.100.0/24"]),
                ..Tok::default()
            });
            let r = build_request(&h, &op.method, &path, Some(&tok), body);
            (send_raw(&h, r), Expect::default(), Some(tok))
        }
        "unknown_field" => {
            let target = format!("{path}?undeclared_param=1");
            let r = build_request(&h, &op.method, &target, Some(&owner), body);
            (send_raw(&h, r), Expect::default(), Some(owner))
        }
        "validation_failed" => {
            let r = match op.id.as_str() {
                "buckets.create" | "keys.create" | "keys.update" | "tokens.create"
                | "objects.presign" => {
                    build_request(&h, &op.method, &path, Some(&owner), Some(json!({})))
                }
                "objects.presign_write" => build_console_request(
                    &h,
                    &op.method,
                    &path,
                    "usr_owner",
                    Some(json!({ "bucket": "photos", "op": "put" })),
                ),
                "account.delete" | "account.cancel_deletion" => {
                    let mut r = build_request(&h, &op.method, &path, Some(&owner), None);
                    r.headers.push(("Idempotency-Key".into(), "bad key".into()));
                    r
                }
                "buckets.list" | "objects.list" | "keys.list" | "usage.days" | "usage.buckets"
                | "events.list" | "tokens.list" | "audit.list" => {
                    let target = format!("{path}?limit=0");
                    build_request(&h, &op.method, &target, Some(&owner), None)
                }
                "buckets.get" | "buckets.delete" => {
                    build_request(&h, &op.method, "/v1/buckets/BAD_BUCKET", Some(&owner), None)
                }
                "keys.revoke" | "keys.rotate" => {
                    let bad_path = op.path.replace("{key_id}", "bad_key");
                    build_request(&h, &op.method, &bad_path, Some(&owner), None)
                }
                "tokens.revoke" | "tokens.roll" => {
                    let bad_path = op.path.replace("{token_id}", "bad_tok");
                    build_request(&h, &op.method, &bad_path, Some(&owner), None)
                }
                other => panic!("unhandled validation_failed op {other}"),
            };
            (send_raw(&h, r), Expect::default(), Some(owner))
        }
        "invalid_bucket_name" => {
            let r = build_request(
                &h,
                &op.method,
                &path,
                Some(&owner),
                Some(json!({ "name": "My_Photos" })),
            );
            (send_raw(&h, r), Expect::default(), Some(owner))
        }
        "invalid_cursor" => {
            let target = format!("{path}?cursor=c_not_a_valid_cursor");
            let r = build_request(&h, &op.method, &target, Some(&owner), None);
            (send_raw(&h, r), Expect::default(), Some(owner))
        }
        "payload_too_large" => {
            let mut r = h.req(&op.method, &path, Some(&owner));
            r.headers
                .push(("Content-Type".into(), "application/json".into()));
            r.body = format!(r#"{{"name":"{}"}}"#, "a".repeat(65 * 1024)).into_bytes();
            (send_raw(&h, r), Expect::default(), Some(owner))
        }
        "unsupported_media_type" => {
            let mut r = h.req(&op.method, &path, Some(&owner));
            r.headers.push(("Content-Type".into(), "text/plain".into()));
            r.body = b"{}".to_vec();
            (send_raw(&h, r), Expect::default(), Some(owner))
        }
        "bucket_not_allowed" => {
            if matches!(op.id.as_str(), "keys.update" | "objects.presign_write") {
                h.api.ports.storage.fail_skip.set(1);
                h.api
                    .ports
                    .storage
                    .fail_next
                    .set(Some(StorageError::GrantNotHeld));
                let body = if op.id == "keys.update" {
                    Some(json!({ "grants": [{ "bucket": "photos", "access": "read" }] }))
                } else {
                    body
                };
                let r = build_console_request(&h, &op.method, &path, "usr_owner", body);
                (send_raw(&h, r), Expect::default(), None)
            } else {
                let (tok, _) = h.token(Tok {
                    buckets: Some(&["backups"]),
                    ..Tok::default()
                });
                let body = match op.id.as_str() {
                    "buckets.create" => Some(json!({ "name": "photos" })),
                    "tokens.create" => Some(json!({
                        "name": "wider",
                        "scopes": ["buckets:read"],
                        "buckets": ["photos"]
                    })),
                    _ => body,
                };
                let r = build_request(&h, &op.method, &path, Some(&tok), body);
                (send_raw(&h, r), Expect::default(), Some(tok))
            }
        }
        "confirmation_required" => {
            let (target, req_body) = match op.id.as_str() {
                "buckets.delete" => (path, None),
                "keys.create" => (
                    path,
                    Some(json!({
                        "name": "rw",
                        "grants": [{ "bucket": "photos", "access": "read_write" }]
                    })),
                ),
                "keys.update" => (
                    path,
                    Some(json!({
                        "grants": [{ "bucket": "photos", "access": "read" }]
                    })),
                ),
                "keys.rotate" => (op.path.replace("{key_id}", &ids.write_key), None),
                "objects.presign_write" => (path, body),
                other => panic!("unhandled confirmation_required op {other}"),
            };
            let r = build_request(&h, &op.method, &target, Some(&owner), req_body);
            (send_raw(&h, r), Expect::default(), Some(owner))
        }
        "account_read_only" => {
            h.api.ports.storage.set_access(
                "t_a",
                t::AccountState::Suspended,
                t::AccountAccess::ReadOnly,
            );
            let r = if op.id == "objects.presign_write" {
                build_console_request(&h, &op.method, &path, "usr_owner", body)
            } else {
                build_request(&h, &op.method, &path, Some(&owner), body)
            };
            (send_raw(&h, r), Expect::default(), Some(owner))
        }
        "account_unavailable" => {
            h.api.ports.storage.set_access(
                "t_a",
                t::AccountState::Suspended,
                t::AccountAccess::None,
            );
            let r = build_request(&h, &op.method, &path, Some(&owner), body);
            (send_raw(&h, r), Expect::default(), Some(owner))
        }
        "bucket_not_found" => {
            let r = match op.id.as_str() {
                "buckets.get" | "objects.list" => {
                    let missing = op.path.replace("{bucket}", "missing-bucket");
                    build_request(&h, &op.method, &missing, Some(&owner), None)
                }
                "buckets.delete" => {
                    let missing = op.path.replace("{bucket}", "missing-bucket");
                    build_console_request(&h, &op.method, &missing, "usr_owner", None)
                }
                "keys.create" => build_request(
                    &h,
                    &op.method,
                    &path,
                    Some(&owner),
                    Some(json!({
                        "name": "k",
                        "grants": [{ "bucket": "missing-bucket", "access": "read" }]
                    })),
                ),
                "keys.update" => build_console_request(
                    &h,
                    &op.method,
                    &path,
                    "usr_owner",
                    Some(json!({
                        "grants": [{ "bucket": "missing-bucket", "access": "read" }]
                    })),
                ),
                "keys.rotate" => {
                    h.api.ports.storage.fail_skip.set(2);
                    h.api
                        .ports
                        .storage
                        .fail_next
                        .set(Some(StorageError::BucketNotFound));
                    build_request(&h, &op.method, &path, Some(&owner), None)
                }
                "objects.presign" => build_request(
                    &h,
                    &op.method,
                    &path,
                    Some(&owner),
                    Some(json!({ "bucket": "missing-bucket", "key": "a.txt", "method": "GET" })),
                ),
                "objects.presign_write" => build_console_request(
                    &h,
                    &op.method,
                    &path,
                    "usr_owner",
                    Some(json!({
                        "bucket": "missing-bucket",
                        "op": "put",
                        "key": "a.txt"
                    })),
                ),
                other => panic!("unhandled bucket_not_found op {other}"),
            };
            (send_raw(&h, r), Expect::default(), Some(owner))
        }
        "key_not_found" => {
            let missing = op.path.replace("{key_id}", "KF00000000000000");
            let r = build_request(&h, &op.method, &missing, Some(&owner), body);
            (send_raw(&h, r), Expect::default(), Some(owner))
        }
        "token_not_found" => {
            let missing = op
                .path
                .replace("{token_id}", "tok_01jd3p5d9v1n6z8r0t2v4x6y8a");
            let r = build_request(&h, &op.method, &missing, Some(&owner), None);
            (send_raw(&h, r), Expect::default(), Some(owner))
        }
        "bucket_already_exists" => {
            let r = build_request(
                &h,
                &op.method,
                &path,
                Some(&owner),
                Some(json!({ "name": "photos" })),
            );
            (send_raw(&h, r), Expect::default(), Some(owner))
        }
        "bucket_not_empty" => {
            let target = op.path.replace("{bucket}", "backups");
            let r = build_console_request(&h, &op.method, &target, "usr_owner", None);
            (send_raw(&h, r), Expect::default(), None)
        }
        "key_limit_reached" => {
            for i in 0..18 {
                h.api.ports.env.advance(1_000);
                let created = h.call(
                    "POST",
                    "/v1/keys",
                    &owner,
                    Some(json!({
                        "name": format!("fill-{i}"),
                        "grants": [{ "bucket": "photos", "access": "read" }]
                    })),
                );
                assert_eq!(created.status, 201);
            }
            h.api.ports.env.advance(1_000);
            let r = build_request(&h, &op.method, &path, Some(&owner), body);
            (send_raw(&h, r), Expect::default(), Some(owner))
        }
        "bucket_limit_reached" => {
            for i in 2..MAX_BUCKETS {
                h.api
                    .ports
                    .storage
                    .add_bucket("t_a", &format!("b-{i:05}"), 0, 0);
            }
            let r = build_request(&h, &op.method, &path, Some(&owner), body);
            (send_raw(&h, r), Expect::default(), Some(owner))
        }
        "grant_narrowing_refused" => {
            let target = op.path.replace("{key_id}", &ids.write_key);
            let r = build_console_request(
                &h,
                &op.method,
                &target,
                "usr_owner",
                Some(json!({
                    "grants": [{ "bucket": "photos", "access": "read" }]
                })),
            );
            (send_raw(&h, r), Expect::default(), None)
        }
        "grant_limit_reached" => {
            let mut initial_grants = Vec::with_capacity(t::bounded::Grants::MAX);
            for i in 0..=t::bounded::Grants::MAX {
                let name = format!("g-bucket-{i:02}");
                h.api.ports.storage.add_bucket("t_a", &name, 0, 0);
                if i < t::bounded::Grants::MAX {
                    initial_grants.push(json!({ "bucket": name, "access": "read" }));
                }
            }
            let full = h.call(
                "POST",
                "/v1/keys",
                &owner,
                Some(json!({ "name": "full", "grants": initial_grants })),
            );
            assert_eq!(full.status, 201);
            let full_id = full.json_body()["id"].as_str().expect("id").to_owned();
            let target = op.path.replace("{key_id}", &full_id);
            let r = build_console_request(
                &h,
                &op.method,
                &target,
                "usr_owner",
                Some(json!({
                    "grants": [{
                        "bucket": format!("g-bucket-{:02}", t::bounded::Grants::MAX),
                        "access": "read"
                    }]
                })),
            );
            (send_raw(&h, r), Expect::default(), None)
        }
        "deletion_already_requested" => {
            assert_eq!(h.call("DELETE", "/v1/account", &owner, None).status, 202);
            let r = build_request(&h, &op.method, &path, Some(&owner), None);
            (send_raw(&h, r), Expect::default(), Some(owner))
        }
        "deletion_not_requested" => {
            let r = build_request(&h, &op.method, &path, Some(&owner), None);
            (send_raw(&h, r), Expect::default(), Some(owner))
        }
        "deletion_not_cancellable" => {
            h.api.ports.storage.schedule_billing_deletion("t_a");
            let r = build_request(&h, &op.method, &path, Some(&owner), None);
            (send_raw(&h, r), Expect::default(), Some(owner))
        }
        "feed_reset" => {
            let binding = cursor::Binding {
                workspace: "ws_a",
                operation: "events.list",
                filters: "/v1/events?",
            };
            let future =
                cursor::seal(&h.api.config.cursor_key, &binding, "e999").expect("seal cursor");
            let target = format!("{path}?cursor={future}");
            let r = build_request(&h, &op.method, &target, Some(&owner), None);
            (send_raw(&h, r), Expect::default(), Some(owner))
        }
        "idempotency_key_in_use" => {
            let (tok, tok_id) = h.token(Tok::default());
            let mut r = build_request(&h, &op.method, &path, Some(&tok), body);
            r.headers
                .push((idempotency::HEADER.into(), "idem-in-use".into()));
            let fp = idempotency::fingerprint(&tok_id, &r.method, &r.path, "", &r.body);
            pollster::block_on(h.api.ports.idempotency.begin(
                "ws_a",
                "idem-in-use",
                &fp,
                h.now(),
                idempotency::LEASE_MS,
                idempotency::TTL_MS,
            ))
            .expect("claim in-flight");
            (send_raw(&h, r), Expect::default(), Some(tok))
        }
        "idempotency_key_reused" => {
            let mut seed = build_request(
                &h,
                "POST",
                "/v1/buckets",
                Some(&owner),
                Some(json!({ "name": "idem-seed-bucket" })),
            );
            seed.headers
                .push((idempotency::HEADER.into(), "idem-reused".into()));
            assert_eq!(send_raw(&h, seed).status, 201);
            let mut r = build_request(&h, &op.method, &path, Some(&owner), body);
            r.headers
                .push((idempotency::HEADER.into(), "idem-reused".into()));
            (send_raw(&h, r), Expect::default(), Some(owner))
        }
        "rate_limited" => {
            for _ in 0..50 {
                let ok = send_raw(
                    &h,
                    build_request(&h, "GET", "/v1/account", Some(&owner), None),
                );
                assert_eq!(ok.status, 200);
            }
            let r = build_request(&h, &op.method, &path, Some(&owner), body);
            (send_raw(&h, r), Expect::default(), Some(owner))
        }
        "internal_error" => trigger_port_fault(&h, op, &path, &owner, body, false),
        "service_unavailable" => trigger_port_fault(&h, op, &path, &owner, body, true),
        other => panic!("unhandled documented error {} -> {other}", op.id),
    }
}

fn trigger_port_fault(
    h: &H,
    op: &ContractOp,
    path: &str,
    owner: &str,
    body: Option<Value>,
    unavailable: bool,
) -> (Response, Expect<'static>, Option<String>) {
    let port_err = if unavailable {
        PortError::Unavailable { retry_after: 5 }
    } else {
        PortError::Internal
    };
    let storage_err = if unavailable {
        StorageError::Unavailable { retry_after: 5 }
    } else {
        StorageError::Upstream
    };
    let (expect, req) = match op.id.as_str() {
        "tokens.list" | "tokens.verify" => {
            h.api.ports.directory.fail.set(Some(port_err));
            (
                Expect {
                    rate_limit: RateLimitExpect::PreAdmitAbsent,
                    ..Expect::default()
                },
                build_request(h, &op.method, path, Some(owner), body),
            )
        }
        "audit.list" | "tokens.revoke" => {
            h.api.ports.audit.fail.set(Some(port_err));
            (
                Expect::default(),
                build_request(h, &op.method, path, Some(owner), body),
            )
        }
        _ => {
            h.api.ports.storage.fail_next.set(Some(storage_err));
            (
                Expect::default(),
                build_request(h, &op.method, path, Some(owner), body),
            )
        }
    };
    (send_raw(h, req), expect, Some(owner.to_owned()))
}

#[test]
fn every_documented_operation_error_is_accounted_for_and_verified() {
    let contract = load_contract();
    let unreachable: BTreeSet<(&str, &str)> = UNREACHABLE_OP_ERRORS.iter().copied().collect();
    assert_eq!(
        unreachable.len(),
        UNREACHABLE_OP_ERRORS.len(),
        "duplicate entry in UNREACHABLE_OP_ERRORS"
    );

    let mut declared_pairs = BTreeSet::new();
    let mut executed = 0usize;
    let mut skipped_unreachable = 0usize;

    for op in contract.operations.values() {
        for err_code in &op.declared_errors {
            declared_pairs.insert((op.id.as_str(), err_code.as_str()));
            if unreachable.contains(&(op.id.as_str(), err_code.as_str())) {
                skipped_unreachable += 1;
                continue;
            }
            let (resp, mut expect, secret) = execute_op_error(op, err_code);
            expect.caller_secret = secret.as_deref();
            assert_error_response(&contract, Some(op), err_code, expect, &resp);
            executed += 1;
        }
    }

    for &(op_id, err_code) in &unreachable {
        assert!(
            declared_pairs.contains(&(op_id, err_code)),
            "stale UNREACHABLE_OP_ERRORS entry: {op_id} -> {err_code}"
        );
    }

    assert_eq!(declared_pairs.len(), executed + skipped_unreachable);
    assert_eq!(executed, 347);
    assert_eq!(skipped_unreachable, 13);
}

#[test]
fn every_routing_and_catalogue_error_matches_the_contract() {
    let contract = load_contract();
    let mut op_codes = BTreeSet::new();
    for op in contract.operations.values() {
        op_codes.extend(op.declared_errors.iter().cloned());
    }
    let routing: BTreeSet<String> = ROUTING_CATALOGUE_ERRORS
        .iter()
        .map(|s| (*s).to_owned())
        .collect();
    let unmapped: BTreeSet<String> = UNMAPPED_CATALOGUE_ERRORS
        .iter()
        .map(|s| (*s).to_owned())
        .collect();

    for code in contract.catalogue.keys() {
        let count = usize::from(op_codes.contains(code))
            + usize::from(routing.contains(code))
            + usize::from(unmapped.contains(code));
        assert_eq!(
            count, 1,
            "catalogue code {code} must belong to exactly one partition"
        );
    }
    assert_eq!(contract.catalogue.len(), 37);

    let (h, owner, ids) = seed_fixture();
    for path in ["/v1/no-such-endpoint", "/v1/buckets/", "/buckets"] {
        let resp = send_raw(&h, build_request(&h, "GET", path, Some(&owner), None));
        assert_error_response(
            &contract,
            None,
            "not_found",
            Expect {
                rate_limit: RateLimitExpect::PreAdmitAbsent,
                caller_secret: Some(&owner),
                ..Expect::default()
            },
            &resp,
        );
    }

    let mut checked_paths = 0usize;
    for (template, allowed) in &contract.path_methods {
        let concrete = template
            .replace("{bucket}", "photos")
            .replace("{key_id}", &ids.read_key)
            .replace("{token_id}", &ids.target_token);
        let mut expected_allow = allowed.clone();
        if template == "/v1/tokens/verify" {
            expected_allow.insert("DELETE".into());
        }
        let disallowed = ["PUT", "PATCH", "DELETE", "POST", "GET"]
            .into_iter()
            .find(|m| !expected_allow.contains(*m))
            .expect("disallowed method");
        let resp = send_raw(
            &h,
            build_request(&h, disallowed, &concrete, Some(&owner), None),
        );
        assert_error_response(
            &contract,
            None,
            "method_not_allowed",
            Expect {
                rate_limit: RateLimitExpect::PreAdmitAbsent,
                allow_methods: Some(&expected_allow),
                caller_secret: Some(&owner),
                ..Expect::default()
            },
            &resp,
        );
        checked_paths += 1;
    }
    assert_eq!(checked_paths, 19);
}

#[test]
fn error_variants_cover_dual_channels_and_ingresses() {
    let contract = load_contract();

    for op in contract.operations.values() {
        let (h, _, ids) = seed_fixture();
        let path = concrete_path(op, &ids);
        let bad = "kofra_tok_bad_token_value";
        let resp = send_raw(
            &h,
            build_request(&h, &op.method, &path, Some(bad), valid_body(&op.id)),
        );
        assert_error_response(
            &contract,
            Some(op),
            "unauthenticated",
            Expect {
                challenge: Challenge::InvalidToken,
                rate_limit: RateLimitExpect::PreAdmitAbsent,
                caller_secret: Some(bad),
                ..Expect::default()
            },
            &resp,
        );
    }

    {
        let (h, _, _) = seed_fixture();
        let op = &contract.operations["tokens.verify"];
        let resp = send_raw(
            &h,
            build_console_request(&h, "GET", "/v1/tokens/verify", "usr_owner", None),
        );
        assert_error_response(
            &contract,
            Some(op),
            "unauthenticated",
            Expect {
                challenge: Challenge::RealmOnly,
                rate_limit: RateLimitExpect::Required,
                ..Expect::default()
            },
            &resp,
        );
    }

    for op_id in [
        "buckets.create",
        "keys.create",
        "keys.update",
        "tokens.create",
        "objects.presign",
        "objects.presign_write",
    ] {
        let (h, owner, ids) = seed_fixture();
        let op = &contract.operations[op_id];
        let path = concrete_path(op, &ids);
        let mut body = valid_body(op_id).expect("body op");
        body.as_object_mut()
            .expect("json object")
            .insert("unknown_extra_field".into(), json!(true));
        let resp = send_raw(
            &h,
            build_request(&h, &op.method, &path, Some(&owner), Some(body)),
        );
        assert_error_response(
            &contract,
            Some(op),
            "unknown_field",
            Expect {
                caller_secret: Some(&owner),
                ..Expect::default()
            },
            &resp,
        );
        let errs = resp.json_body()["errors"]
            .as_array()
            .expect("errors")
            .clone();
        assert!(
            errs.iter()
                .any(|fe| fe["pointer"] == "/unknown_extra_field"),
            "{op_id}: missing body unknown_field pointer"
        );
    }

    {
        let (h, owner, _) = seed_fixture();
        let op = &contract.operations["buckets.delete"];
        let resp = send_raw(
            &h,
            build_request(
                &h,
                "DELETE",
                "/v1/buckets/backups?dry_run=true",
                Some(&owner),
                None,
            ),
        );
        assert_error_response(
            &contract,
            Some(op),
            "bucket_not_empty",
            Expect {
                caller_secret: Some(&owner),
                ..Expect::default()
            },
            &resp,
        );
    }

    {
        let (h, owner, _) = seed_fixture();
        let op = &contract.operations["buckets.create"];
        for i in 0..10 {
            let r = send_raw(
                &h,
                build_request(
                    &h,
                    "POST",
                    "/v1/buckets",
                    Some(&owner),
                    Some(json!({ "name": format!("rl-write-{i}") })),
                ),
            );
            assert_eq!(r.status, 201);
        }
        let resp = send_raw(
            &h,
            build_request(
                &h,
                "POST",
                "/v1/buckets",
                Some(&owner),
                Some(json!({ "name": "rl-write-over" })),
            ),
        );
        assert_error_response(
            &contract,
            Some(op),
            "rate_limited",
            Expect {
                caller_secret: Some(&owner),
                ..Expect::default()
            },
            &resp,
        );
        assert!(
            resp.header("RateLimit")
                .is_some_and(|v| v.starts_with(r#""writes";r=0;"#)),
            "write burst must report writes policy exhaustion"
        );
    }

    {
        let (h, owner, _) = seed_fixture();
        let op = &contract.operations["account.get"];
        let mut r_missing = h.req("GET", "/v1/account", None);
        r_missing.ingress = kofra_api_core::http::Ingress::Console;
        let resp_missing = send_raw(&h, r_missing);
        assert_error_response(
            &contract,
            Some(op),
            "unauthenticated",
            Expect {
                challenge: Challenge::RealmOnly,
                rate_limit: RateLimitExpect::PreAdmitAbsent,
                ..Expect::default()
            },
            &resp_missing,
        );

        let mut r_tok_on_console = h.req("GET", "/v1/account", Some(&owner));
        r_tok_on_console.ingress = kofra_api_core::http::Ingress::Console;
        let resp_tok = send_raw(&h, r_tok_on_console);
        assert_error_response(
            &contract,
            Some(op),
            "unauthenticated",
            Expect {
                challenge: Challenge::InvalidToken,
                rate_limit: RateLimitExpect::PreAdmitAbsent,
                caller_secret: Some(&owner),
                ..Expect::default()
            },
            &resp_tok,
        );

        let assertion = h.console("usr_owner", "ws_a");
        let r_console_on_public = h.req("GET", "/v1/account", Some(&assertion));
        let resp_pub = send_raw(&h, r_console_on_public);
        assert_error_response(
            &contract,
            Some(op),
            "unauthenticated",
            Expect {
                challenge: Challenge::InvalidToken,
                rate_limit: RateLimitExpect::PreAdmitAbsent,
                caller_secret: Some(&assertion),
                ..Expect::default()
            },
            &resp_pub,
        );
    }

    {
        let (h, owner, _) = seed_fixture();
        let op = &contract.operations["buckets.create"];
        let mut r = h.req("POST", "/v1/buckets", Some(&owner));
        r.headers
            .push(("Content-Type".into(), "application/json".into()));
        r.body = b"{not-json".to_vec();
        let resp = send_raw(&h, r);
        assert_error_response(
            &contract,
            Some(op),
            "validation_failed",
            Expect {
                caller_secret: Some(&owner),
                ..Expect::default()
            },
            &resp,
        );
        let errs = resp.json_body()["errors"]
            .as_array()
            .expect("errors")
            .clone();
        assert!(
            errs.iter()
                .any(|fe| fe["pointer"] == "" && fe["code"] == "invalid_json"),
            "malformed JSON must point at root"
        );
    }

    {
        let (h, owner, _) = seed_fixture();
        let mut r1 = build_request(
            &h,
            "POST",
            "/v1/buckets",
            Some(&owner),
            Some(json!({ "name": "photos" })),
        );
        r1.headers
            .push((idempotency::HEADER.into(), "idem-err-replay".into()));
        let first = send_raw(&h, r1);
        assert_eq!(first.status, 409);
        let first_rid = first
            .header("Kofra-Request-Id")
            .expect("first request id")
            .to_owned();

        let mut r2 = build_request(
            &h,
            "POST",
            "/v1/buckets",
            Some(&owner),
            Some(json!({ "name": "photos" })),
        );
        r2.headers
            .push((idempotency::HEADER.into(), "idem-err-replay".into()));
        let replay = send_raw(&h, r2);
        assert_eq!(replay.status, 409);
        assert_eq!(replay.header("Idempotent-Replayed"), Some("true"));
        let replay_rid = replay
            .header("Kofra-Request-Id")
            .expect("replay request id");
        assert_ne!(replay_rid, first_rid);
        assert_eq!(
            replay.json_body()["request_id"].as_str(),
            Some(first_rid.as_str())
        );
        assert_eq!(replay.body, first.body);
    }

    for (err, expected) in [
        (PortError::Internal, "internal_error"),
        (
            PortError::Unavailable { retry_after: 4 },
            "service_unavailable",
        ),
    ] {
        for (op_id, policy) in [
            (
                "tokens.verify",
                r#""default";q=50;w=5, "workspace";q=250;w=5"#,
            ),
            (
                "buckets.create",
                r#""default";q=50;w=5, "writes";q=10;w=5, "workspace";q=250;w=5, "workspace-writes";q=50;w=5"#,
            ),
        ] {
            let (h, owner, _) = seed_fixture();
            let op = &contract.operations[op_id];
            h.api.ports.rate.fail.set(Some(err));
            let resp = send_raw(
                &h,
                build_request(&h, &op.method, &op.path, Some(&owner), valid_body(op_id)),
            );
            assert_error_response(
                &contract,
                Some(op),
                expected,
                Expect {
                    rate_limit: RateLimitExpect::PreAdmitAbsent,
                    caller_secret: Some(&owner),
                    ..Expect::default()
                },
                &resp,
            );
            assert_eq!(
                header_values(&resp, "RateLimit-Policy"),
                [policy],
                "{op_id} -> {expected}"
            );
        }
    }
}

#[test]
fn documented_but_unreachable_contract_errors_are_explicitly_verified() {
    let contract = load_contract();

    {
        let (h, _, _) = seed_fixture();
        for user in [
            "usr_owner",
            "usr_admin",
            "usr_billing",
            "usr_member",
            "usr_viewer",
        ] {
            let (tok, _) = h.token(Tok {
                user,
                scopes: &["account:read"],
                ..Tok::default()
            });
            let r = send_raw(
                &h,
                build_request(&h, "GET", "/v1/tokens/verify", Some(&tok), None),
            );
            assert_eq!(r.status, 200, "tokens.verify must accept {user}");
        }
    }

    for op_id in [
        "account.get",
        "usage.get",
        "usage.days",
        "usage.buckets",
        "tokens.list",
        "tokens.revoke",
        "tokens.roll",
    ] {
        let op = &contract.operations[op_id];
        for user in [
            "usr_owner",
            "usr_admin",
            "usr_billing",
            "usr_member",
            "usr_viewer",
        ] {
            let (h, _, _) = seed_fixture();
            let (_, own_tok) = h.token(Tok {
                user,
                scopes: &["account:read"],
                ..Tok::default()
            });
            let path = op.path.replace("{token_id}", &own_tok);
            let r = send_raw(&h, build_console_request(&h, &op.method, &path, user, None));
            assert_ne!(
                code(&r),
                "role_forbidden",
                "{op_id} unexpectedly returned role_forbidden for {user}"
            );
            assert!(
                r.status < 300,
                "{op_id} failed for {user}: {} {}",
                r.status,
                String::from_utf8_lossy(&r.body)
            );
        }
    }

    for op_id in ["tokens.list", "tokens.revoke", "audit.list"] {
        let (h, owner, ids) = seed_fixture();
        let op = &contract.operations[op_id];
        h.api
            .ports
            .storage
            .set_access("t_a", t::AccountState::Suspended, t::AccountAccess::None);
        let path = concrete_path(op, &ids);
        let r = send_raw(&h, build_request(&h, &op.method, &path, Some(&owner), None));
        assert!(
            r.status < 300,
            "{op_id} unexpectedly refused when account_unavailable: {} {}",
            r.status,
            code(&r)
        );
    }

    {
        let (h, _, _) = seed_fixture();
        h.api.ports.storage.schedule_billing_deletion("t_a");
        h.api.ports.env.advance(365 * DAY);
        let fresh_owner = h.owner();
        let r = send_raw(
            &h,
            build_request(
                &h,
                "POST",
                "/v1/account/deletion/cancel",
                Some(&fresh_owner),
                None,
            ),
        );
        assert_eq!(r.status, 409);
        assert_eq!(code(&r), "deletion_not_cancellable");
    }

    {
        let (h, owner, _) = seed_fixture();
        let put = send_raw(
            &h,
            build_request(&h, "PUT", "/v1/tokens/verify", Some(&owner), None),
        );
        assert_eq!(put.status, 405);
        assert_eq!(put.header("Allow"), Some("GET, DELETE"));
        let del = send_raw(
            &h,
            build_request(&h, "DELETE", "/v1/tokens/verify", Some(&owner), None),
        );
        assert_eq!(del.status, 400);
        assert_eq!(code(&del), "validation_failed");
    }

    {
        let (h, _, ids) = seed_fixture();
        let (tok, _) = h.token(Tok {
            buckets: Some(&["backups"]),
            ..Tok::default()
        });
        let r_update = send_raw(
            &h,
            build_request(
                &h,
                "PATCH",
                &format!("/v1/keys/{}", ids.read_key),
                Some(&tok),
                Some(json!({ "grants": [{ "bucket": "photos", "access": "read" }] })),
            ),
        );
        assert_eq!(code(&r_update), "confirmation_required");
        let r_write = send_raw(
            &h,
            build_request(
                &h,
                "POST",
                "/v1/objects/presign-write",
                Some(&tok),
                Some(json!({ "bucket": "photos", "op": "put", "key": "a.txt" })),
            ),
        );
        assert_eq!(code(&r_write), "confirmation_required");
    }

    assert!(contract.catalogue.contains_key("upload_limit_reached"));
    assert!(
        contract
            .operations
            .values()
            .all(|op| !op.declared_errors.contains("upload_limit_reached"))
    );
}
