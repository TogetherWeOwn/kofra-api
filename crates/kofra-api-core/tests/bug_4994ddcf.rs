mod common;

use serde_json::{Value, json};

fn token_request() -> Value {
    json!({ "name": "ci", "scopes": ["buckets:read"] })
}

#[test]
fn token_creation_allows_omitted_bucket_and_ip_restrictions() {
    let h = common::setup();
    let owner = h.owner();
    let response = h.call("POST", "/v1/tokens", &owner, Some(token_request()));
    assert_eq!(response.status, 201);
    let body = response.json_body();
    assert!(body["token"].is_string());
    assert_eq!(body.get("buckets"), Some(&Value::Null));
    assert_eq!(body.get("allowed_ips"), Some(&Value::Null));
}

/// bug 4994ddcf: Token creation rejects explicit null bucket or IP restrictions.
#[test]
fn bug_4994ddcf_token_creation_rejects_null_bucket_or_ip_restrictions() {
    let h = common::setup();
    let owner = h.owner();
    let statuses = ["buckets", "allowed_ips"].map(|field| {
        let mut request = token_request();
        request[field] = Value::Null;
        let response = h.call("POST", "/v1/tokens", &owner, Some(request));
        let body = response.json_body();
        match response.status {
            201 => {
                assert!(body["token"].is_string());
                assert_eq!(body.get(field), Some(&Value::Null));
            }
            400 => {
                assert_eq!(body["code"], "validation_failed");
                assert_eq!(body["errors"][0]["pointer"], format!("/{field}"));
                assert_eq!(body["errors"][0]["code"], "invalid_value");
            }
            status => panic!("unexpected status {status} for {field}"),
        }
        (field, response.status)
    });
    assert_eq!(
        statuses,
        [("buckets", 400), ("allowed_ips", 400)],
        "bug 4994ddcf"
    );
}
