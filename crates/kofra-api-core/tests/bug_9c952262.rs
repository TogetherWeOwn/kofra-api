mod common;

use kofra_api_core::http::Response;
use serde_json::json;

fn rename_and_read_back(body: &str) -> (Response, String) {
    let h = common::setup();
    let owner = h.owner();
    let created = h.call(
        "POST",
        "/v1/keys",
        &owner,
        Some(json!({
            "name": "original",
            "grants": [{"bucket": "photos", "access": "read"}]
        })),
    );
    assert_eq!(created.status, 201);
    let key = created.json_body();
    let id = key["id"].as_str().expect("created key ID");

    let mut request = h.req("PATCH", &format!("/v1/keys/{id}"), Some(&owner));
    request
        .headers
        .push(("Content-Type".into(), "application/json".into()));
    request.body = body.into();
    let response = h.send(request);

    let list = h.call("GET", "/v1/keys", &owner, None);
    assert_eq!(list.status, 200);
    let keys = list.json_body();
    let saved = &keys["data"][0];
    assert_eq!(saved["id"], id);
    let name = saved["name"].as_str().expect("key name");
    (response, name.to_owned())
}

#[test]
fn a_single_name_renames_the_key() {
    let (response, saved) = rename_and_read_back(r#"{"name":"nightly"}"#);
    assert_eq!(response.status, 200);
    assert_eq!(response.json_body()["name"], "nightly");
    assert_eq!(saved, "nightly");
}

/// bug 9c952262: A repeated name field should be rejected without renaming the key.
#[test]
fn bug_9c952262_repeated_name_is_rejected_without_renaming_the_key() {
    let (response, saved) = rename_and_read_back(r#"{"name":"daily","name":"nightly"}"#);
    let code = common::code(&response);
    let actual = (response.status, code.as_str(), saved.as_str());
    let expected = (400, "validation_failed", "original");
    if actual != expected {
        assert_eq!(actual, (200, "", "nightly"), "unexpected rename outcome");
    }
    assert_eq!(actual, expected, "bug 9c952262");
}
