//! Rules of the `verify-usage-totals` catalog that are false today. Each test
//! states the rule and passes only while it fails, so a fix turns the test red:
//! drop `should_panic` then, and mark the rule proven.

mod common;

use common::*;
use serde_json::json;

/// D8a, issue 235.
#[test]
#[should_panic(expected = "a token limited to photos sees what backups stores")]
fn a_bucket_limited_token_never_sees_what_other_buckets_store() {
    let h = setup();
    let (limited, _) = h.token(Tok {
        buckets: Some(&["photos"]),
        ..Tok::default()
    });
    let photos = h.call("GET", "/v1/usage/buckets", &limited, None);
    let photos = photos.json_body()["data"][0]["stored_bytes"].clone();
    let total = h.call("GET", "/v1/usage", &limited, None);
    assert_eq!(total.status, 200);
    assert_eq!(
        total.json_body()["stored_bytes"],
        photos,
        "a token limited to photos sees what backups stores"
    );
}

/// A17b, issue 235.
#[test]
#[should_panic(expected = "a scope the token reports cannot be passed on")]
fn a_token_can_pass_on_every_scope_it_reports() {
    let h = setup();
    let (parent, _) = h.token(Tok {
        scopes: &["tokens:write"],
        ..Tok::default()
    });
    let held = h.call("GET", "/v1/tokens/verify", &parent, None);
    let held = held.json_body()["scopes"].clone();
    assert_eq!(held, json!(["tokens:read", "tokens:write"]));
    let child = h.call(
        "POST",
        "/v1/tokens",
        &parent,
        Some(json!({ "name": "child", "scopes": held })),
    );
    assert_eq!(
        child.status, 201,
        "a scope the token reports cannot be passed on"
    );
}

/// A17c, issue 235. The contract says a revoked key "disappears from the list,
/// so a second revoke answers `key_not_found`".
#[test]
#[should_panic(expected = "the second revoke answers 204")]
fn a_second_revoke_answers_key_not_found() {
    let h = setup();
    let owner = h.owner();
    let grants = json!({ "grants": [{ "bucket": "photos", "access": "read" }] });
    let key = h.call("POST", "/v1/keys", &owner, Some(grants)).json_body();
    let path = format!("/v1/keys/{}", key["id"].as_str().expect("id"));
    assert_eq!(h.call("DELETE", &path, &owner, None).status, 204);
    let second = h.call("DELETE", &path, &owner, None).status;
    assert_eq!(second, 404, "the second revoke answers {second}");
}
