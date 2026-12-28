mod common;

use common::*;
use kofra_api_core::{
    audit::{ActorType, AuditRecord, Outcome},
    handlers,
    ports::{AuditStore, PortError, StorageError, WorkspaceState},
    ratelimit,
};
use kofra_api_types as t;
use serde_json::{Value, json};

#[test]
fn unknown_paths_and_methods_are_problems_with_a_request_id() {
    let h = setup();
    let owner = h.owner();
    let r = h.call("GET", "/v1/nope", &owner, None);
    assert_eq!((r.status, code(&r).as_str()), (404, "not_found"));
    let r = h.call("PUT", "/v1/buckets", &owner, None);
    assert_eq!((r.status, r.header("Allow")), (405, Some("GET, POST")));
}

#[test]
fn upstream_failures_never_leak_and_busy_answers_say_when() {
    let h = setup();
    let owner = h.owner();
    h.api
        .ports
        .storage
        .fail_next
        .set(Some(StorageError::Upstream));
    let r = h.call("GET", "/v1/usage", &owner, None);
    assert_eq!((r.status, code(&r).as_str()), (500, "internal_error"));
    h.api
        .ports
        .storage
        .fail_next
        .set(Some(StorageError::Busy { retry_after: 9 }));
    let r = h.call("GET", "/v1/usage", &owner, None);
    assert_eq!((r.status, r.header("Retry-After")), (429, Some("9")));
    h.api
        .ports
        .directory
        .fail
        .set(Some(PortError::Unavailable { retry_after: 2 }));
    let r = h.call("GET", "/v1/usage", &owner, None);
    assert_eq!((r.status, code(&r).as_str()), (503, "service_unavailable"));
}

#[test]
fn usage_reports_remaining_storage_and_floors_it_at_zero() {
    let h = setup();
    let owner = h.owner();
    let usage = || {
        let response = h.call("GET", "/v1/usage", &owner, None);
        assert_eq!(response.status, 200);
        serde_json::from_slice::<Value>(&response.body).unwrap()
    };

    assert_eq!(usage()["storage_remaining_bytes"], 777_389_080_576_i64);
    h.api
        .ports
        .storage
        .add_bucket("t_a", "archive", 800_000_000_000, 1);
    assert_eq!(usage()["storage_remaining_bytes"], 0);
}

#[test]
fn rate_limits_answer_429_with_retry_after_and_headers_on_every_answer() {
    let h = setup();
    let owner = h.owner();
    let ok = h.call("GET", "/v1/buckets", &owner, None);
    assert_eq!(
        ok.header("RateLimit-Policy"),
        Some(r#""default";q=50;w=5, "workspace";q=250;w=5"#)
    );
    assert_eq!(ok.header("RateLimit"), Some(r#""default";r=49;t=1"#));
    for _ in 1..50 {
        assert_eq!(h.call("GET", "/v1/buckets", &owner, None).status, 200);
    }
    let r = h.call("GET", "/v1/buckets", &owner, None);
    assert_eq!((r.status, code(&r).as_str()), (429, "rate_limited"));
    assert_eq!(r.header("Retry-After"), Some("1"));
    assert_eq!(h.call("GET", "/v1/buckets", &h.owner(), None).status, 200);
    h.api
        .ports
        .rate
        .fail
        .set(Some(PortError::Unavailable { retry_after: 1 }));
    assert_eq!(h.call("GET", "/v1/buckets", &h.owner(), None).status, 503);
}

#[test]
fn creating_credentials_is_capped_per_workspace_per_hour() {
    let h = setup();
    for i in 0..30 {
        h.api.ports.env.advance(1000);
        let r = h.call(
            "POST",
            "/v1/tokens",
            &h.owner(),
            Some(json!({ "name": format!("t{i}"), "scopes": ["buckets:read"] })),
        );
        assert_eq!(r.status, 201, "{i}");
    }
    let r = h.call(
        "POST",
        "/v1/keys",
        &h.owner(),
        Some(json!({ "grants": [{ "bucket": "photos", "access": "read" }] })),
    );
    assert_eq!(code(&r), "rate_limited");
    let wait: u64 = r
        .header("Retry-After")
        .and_then(|v| v.parse().ok())
        .expect("retry");
    assert!((90..=120).contains(&wait), "{wait}");
    assert_eq!(
        ratelimit::WORKSPACE_CREDENTIALS.quota
            / (ratelimit::WORKSPACE_CREDENTIALS.window_secs / 3600),
        30
    );
}

#[test]
fn every_write_has_an_audit_row_written_before_it_runs() {
    let h = setup();
    let owner = h.owner();
    let mut req = H::with_body(
        h.req("POST", "/v1/buckets", Some(&owner)),
        &json!({ "name": "logs" }),
    );
    req.headers
        .push(("User-Agent".into(), "kofra-cli/1.0\u{1b}[2J".into()));
    let r = h.send(req);
    assert_eq!(r.status, 201);
    h.call("DELETE", "/v1/buckets/logs?dry_run=true", &owner, None);
    h.call("GET", "/v1/buckets", &owner, None);
    let rows = h.api.ports.audit.rows();
    assert_eq!(rows.len(), 2, "reads are not recorded");
    let created = &rows[0];
    assert_eq!(created.operation, "buckets.create");
    assert_eq!(created.target.as_deref(), Some("logs"));
    assert_eq!(
        (created.outcome.as_str(), created.status),
        ("succeeded", Some(201))
    );
    assert_eq!(
        Some(created.request_id.as_str()),
        r.header("Kofra-Request-Id")
    );
    assert_eq!(created.ip.as_deref(), Some(CLIENT));
    assert_eq!(created.user_agent.as_deref(), Some("kofra-cli/1.0[2J"));
    assert!(rows[1].dry_run);

    h.api
        .ports
        .audit
        .fail
        .set(Some(PortError::Unavailable { retry_after: 1 }));
    let r = h.call(
        "POST",
        "/v1/buckets",
        &owner,
        Some(json!({ "name": "unaudited" })),
    );
    assert_eq!(r.status, 503);
    assert!(
        !h.api
            .ports
            .storage
            .bucket_names("t_a")
            .contains(&"unaudited".to_owned())
    );
    h.api.ports.audit.fail.set(None);

    let r = h.call(
        "POST",
        "/v1/keys",
        &owner,
        Some(json!({ "grants": [{ "bucket": "photos", "access": "read" }] })),
    );
    let rows = h.api.ports.audit.rows();
    assert_eq!(
        rows.last().and_then(|r| r.target.clone()),
        r.json_body()["id"].as_str().map(str::to_owned)
    );

    h.api.ports.audit.fail_next.set(Some(PortError::Internal));
    h.api.ports.audit.fail_skip.set(1);
    let r = h.call(
        "POST",
        "/v1/buckets",
        &owner,
        Some(json!({ "name": "unrecorded" })),
    );
    assert_eq!(r.status, 201);
    assert_eq!(
        h.api.ports.audit.rows().last().map(|r| r.outcome.as_str()),
        Some("pending")
    );
}

#[test]
fn audit_page_preserves_the_public_json_bytes() {
    let h = setup();
    let owner = h.owner();
    let row = AuditRecord {
        id: "aud_00000000000000000000000001".into(),
        workspace_id: "ws_a".into(),
        created_at_ms: 1_763_546_400_123,
        actor_type: ActorType::Agent,
        actor_id: Some("usr_owner".into()),
        credential_id: Some("tok_00000000000000000000000001".into()),
        operation: "objects.presign".into(),
        target: Some("photos/été \"sample\".jpg".into()),
        dry_run: false,
        outcome: Outcome::Pending,
        status: None,
        code: None,
        request_id: "req_example".into(),
        ip: None,
        user_agent: Some("Example/1".into()),
    };
    pollster::block_on(h.api.ports.audit.begin(&row)).unwrap();

    let reply = h.call("GET", "/v1/audit", &owner, None);
    assert_eq!(reply.status, 200);
    assert_eq!(reply.header("Content-Type"), Some("application/json"));
    assert_eq!(reply.header("Link"), None);
    let expected = json!({
        "data": [{
            "actor_id": "usr_owner",
            "actor_type": "agent",
            "code": null,
            "created_at": "2025-11-19T10:00:00Z",
            "credential_id": "tok_00000000000000000000000001",
            "dry_run": false,
            "id": "aud_00000000000000000000000001",
            "ip": null,
            "operation": "objects.presign",
            "outcome": "pending",
            "request_id": "req_example",
            "status": null,
            "target": "photos/été \"sample\".jpg",
            "user_agent": "Example/1",
        }],
        "next_cursor": null,
    });
    assert_eq!(reply.body, serde_json::to_vec(&expected).unwrap());
}

#[test]
fn the_audit_log_pages_newest_first_and_filters() {
    let h = setup();
    let (owner, owner_tok) = h.token(Tok::default());
    let member = h.with_role("usr_member");
    for i in 0..3 {
        h.api.ports.env.advance(1000);
        h.call(
            "POST",
            "/v1/buckets",
            &owner,
            Some(json!({ "name": format!("o-{i}") })),
        );
        h.api.ports.env.advance(1000);
        h.call(
            "POST",
            "/v1/buckets",
            &member,
            Some(json!({ "name": format!("m-{i}") })),
        );
    }
    let collect = |first: &str| -> Vec<String> {
        let mut out = Vec::new();
        let mut target = first.to_owned();
        loop {
            let body = h.call("GET", &target, &owner, None).json_body();
            out.extend(
                body["data"]
                    .as_array()
                    .expect("data")
                    .iter()
                    .map(|r| r["target"].as_str().unwrap_or_default().to_owned()),
            );
            match body["next_cursor"].as_str() {
                Some(c) => target = format!("{first}&cursor={c}"),
                None => return out,
            }
        }
    };
    assert_eq!(
        collect("/v1/audit?limit=4"),
        ["m-2", "o-2", "m-1", "o-1", "m-0", "o-0"]
    );
    assert_eq!(
        collect("/v1/audit?limit=1&actor=usr_member"),
        ["m-2", "m-1", "m-0"]
    );
    assert_eq!(
        collect(&format!("/v1/audit?limit=2&actor={owner_tok}")),
        ["o-2", "o-1", "o-0"]
    );
    assert_eq!(
        collect("/v1/audit?operation=buckets.delete&limit=5"),
        Vec::<String>::new()
    );
    let since = "2026-11-19T10:00:04Z";
    assert_eq!(
        collect(&format!("/v1/audit?limit=5&since={since}")),
        ["m-2", "o-2", "m-1"]
    );

    let c = h.call("GET", "/v1/audit?limit=1", &owner, None).json_body()["next_cursor"]
        .as_str()
        .expect("cursor")
        .to_owned();
    let r = h.call(
        "GET",
        &format!("/v1/audit?limit=1&actor=usr_owner&cursor={c}"),
        &owner,
        None,
    );
    assert_eq!(code(&r), "invalid_cursor");
    let other = h
        .token(Tok {
            ws: "ws_b",
            user: "usr_other",
            ..Tok::default()
        })
        .0;
    let r = h.call(
        "GET",
        &format!("/v1/audit?limit=1&cursor={c}"),
        &other,
        None,
    );
    assert_eq!(code(&r), "invalid_cursor");
    assert_eq!(
        code(&h.call("GET", "/v1/audit", &member, None)),
        "role_forbidden"
    );
    for bad in ["actor=acct_1", "operation=Buckets", "since=yesterday"] {
        let r = h.call("GET", &format!("/v1/audit?{bad}"), &owner, None);
        assert_eq!(code(&r), "validation_failed", "{bad}");
    }
}

#[test]
fn lists_refuse_bad_queries_and_follow_cursors() {
    let h = setup();
    let owner = h.owner();
    let r = h.call("GET", "/v1/buckets?limit=1", &owner, None);
    let body = r.json_body();
    assert_eq!(body["data"][0]["name"], "backups");
    let c = body["next_cursor"].as_str().expect("cursor").to_owned();
    assert_eq!(
        r.header("Link"),
        Some(format!("</v1/buckets?cursor={c}&limit=1>; rel=\"next\"").as_str())
    );
    let r = h.call(
        "GET",
        &format!("/v1/buckets?limit=1&cursor={c}"),
        &owner,
        None,
    );
    assert_eq!(r.json_body()["data"][0]["name"], "photos");
    assert!(r.json_body()["next_cursor"].is_null());
    let r = h.call("GET", &format!("/v1/keys?cursor={c}"), &owner, None);
    assert_eq!(code(&r), "invalid_cursor");
    for (q, want) in [
        ("limit=0", "validation_failed"),
        ("limit=201", "validation_failed"),
        ("limit=1&limit=2", "validation_failed"),
        ("color=red", "unknown_field"),
        ("cursor=AAAA", "invalid_cursor"),
    ] {
        assert_eq!(
            code(&h.call("GET", &format!("/v1/buckets?{q}"), &owner, None)),
            want,
            "{q}"
        );
    }
    let r = h.call(
        "POST",
        "/v1/buckets",
        &owner,
        Some(json!({ "name": "x-y", "region": "eu" })),
    );
    assert_eq!(code(&r), "unknown_field");
    assert_eq!(r.json_body()["errors"][0]["pointer"], "/region");
    let r = h.call(
        "POST",
        "/v1/buckets",
        &owner,
        Some(json!({ "name": "Bad_Name" })),
    );
    assert_eq!(code(&r), "invalid_bucket_name");
    let r = h.call("DELETE", "/v1/buckets/photos?dry_run=maybe", &owner, None);
    assert_eq!(code(&r), "validation_failed");
}

#[test]
fn access_key_pages_preserve_the_filtered_response_and_cursor() {
    let h = setup();
    let owner = h.owner();
    let (reader, _) = h.token(Tok {
        buckets: Some(&["photos"]),
        ..Tok::default()
    });
    let mut visible = Vec::new();
    for (bucket, name) in [
        ("backups", None),
        ("photos", Some("Café")),
        ("photos", None),
    ] {
        let mut body = json!({ "grants": [{ "bucket": bucket, "access": "read" }] });
        if let Some(name) = name {
            body["name"] = json!(name);
        }
        let response = h.call("POST", "/v1/keys", &owner, Some(body));
        assert_eq!(response.status, 201);
        let created = response.json_body();
        if bucket == "photos" {
            visible.push(json!({
                "id": created["id"],
                "name": name,
                "created_at": created["created_at"],
                "last_used_at": null,
                "grants": [{ "bucket": "photos", "access": "read" }],
            }));
        }
    }

    let first = h.call("GET", "/v1/keys?limit=1", &reader, None);
    assert_eq!(first.status, 200);
    let body = first.json_body();
    let cursor = body["next_cursor"].as_str().expect("cursor");
    assert_eq!(
        body,
        json!({ "data": [&visible[0]], "next_cursor": cursor })
    );
    let path = format!("/v1/keys?cursor={cursor}&limit=1");
    assert_eq!(
        first.header("Link"),
        Some(format!("<{path}>; rel=\"next\"").as_str())
    );

    let last = h.call("GET", &path, &reader, None);
    assert_eq!(last.status, 200);
    assert_eq!(
        last.json_body(),
        json!({ "data": [&visible[1]], "next_cursor": null })
    );
    assert_eq!(last.header("Link"), None);
}

#[test]
fn the_account_state_gates_operations() {
    let h = setup();
    let owner = h.owner();
    h.api.ports.storage.set_access(
        "t_a",
        t::AccountState::Suspended,
        t::AccountAccess::ReadOnly,
    );
    assert_eq!(
        code(&h.call(
            "POST",
            "/v1/buckets",
            &owner,
            Some(json!({ "name": "x-y" }))
        )),
        "account_read_only"
    );
    assert_eq!(h.call("GET", "/v1/buckets", &owner, None).status, 200);
    assert_eq!(
        h.console_call("DELETE", "/v1/buckets/photos", "usr_owner", None)
            .status,
        204
    );

    h.api
        .ports
        .storage
        .set_access("t_a", t::AccountState::Suspended, t::AccountAccess::None);
    assert_eq!(
        code(&h.call("GET", "/v1/buckets", &owner, None)),
        "account_unavailable"
    );
    assert_eq!(h.call("GET", "/v1/account", &owner, None).status, 200);
    assert_eq!(h.call("GET", "/v1/tokens", &owner, None).status, 200);
    let r = h.call(
        "POST",
        "/v1/tokens",
        &owner,
        Some(json!({ "name": "n", "scopes": ["usage:read"] })),
    );
    assert_eq!(code(&r), "account_unavailable");

    h.api
        .ports
        .directory
        .add_workspace("ws_a", None, WorkspaceState::SettingUp);
    let r = h.call("GET", "/v1/buckets", &owner, None);
    assert_eq!((r.status, code(&r).as_str()), (503, "service_unavailable"));
    assert_eq!(h.call("GET", "/v1/audit", &owner, None).status, 200);
}

#[test]
fn deleting_the_workspace_waits_for_a_console_confirmation() {
    let h = setup();
    let owner = h.owner();
    let plan = h
        .call("DELETE", "/v1/account?dry_run=true", &owner, None)
        .json_body();
    assert_eq!(plan["totals"]["buckets"], 2);
    let r = h.call("DELETE", "/v1/account", &owner, None);
    assert_eq!(r.status, 202);
    let d = r.json_body();
    assert_eq!(d["status"], "pending_confirmation");
    assert!(
        d["confirm_url"]
            .as_str()
            .unwrap_or_default()
            .starts_with("https://console.kofra.app/confirm/del_")
    );
    assert_eq!(d["confirm_by"], "2026-11-19T10:15:00Z");
    assert_eq!(
        code(&h.call("DELETE", "/v1/account", &owner, None)),
        "deletion_already_requested"
    );
    assert_eq!(
        h.call("GET", "/v1/account", &owner, None).json_body()["deletion"],
        d
    );
    assert_eq!(h.call("GET", "/v1/buckets", &owner, None).status, 200);
    let r = h.call("POST", "/v1/account/deletion/cancel", &owner, None);
    assert_eq!(r.status, 200);
    assert!(r.json_body()["deletion"].is_null());
    assert_eq!(
        code(&h.call("POST", "/v1/account/deletion/cancel", &owner, None)),
        "deletion_not_requested"
    );
    h.call("DELETE", "/v1/account", &owner, None);
    h.api.ports.env.advance(15 * 60 * 1000);
    assert!(h.call("GET", "/v1/account", &owner, None).json_body()["deletion"].is_null());
}

#[test]
fn every_operation_is_served_and_answers_in_its_contract_shape() {
    let h = setup();
    let owner = h.owner();
    let key = h.call(
        "POST",
        "/v1/keys",
        &owner,
        Some(json!({ "name": "k", "grants": [{ "bucket": "backups", "access": "read" }] })),
    );
    let key_id = key.json_body()["id"].as_str().expect("id").to_owned();
    let (_, tok_id) = h.token(Tok::default());
    let calls: Vec<(&str, String, Option<Value>, u16)> = vec![
        ("GET", "/v1/account".into(), None, 200),
        ("DELETE", "/v1/account?dry_run=true".into(), None, 200),
        ("GET", "/v1/buckets".into(), None, 200),
        (
            "POST",
            "/v1/buckets".into(),
            Some(json!({ "name": "fresh" })),
            201,
        ),
        ("GET", "/v1/buckets/fresh".into(), None, 200),
        ("DELETE", "/v1/buckets/fresh?dry_run=true".into(), None, 200),
        ("DELETE", "/v1/buckets/fresh".into(), None, 204),
        ("GET", "/v1/keys".into(), None, 200),
        (
            "PATCH",
            format!("/v1/keys/{key_id}"),
            Some(json!({ "grants": [{ "bucket": "photos", "access": "read" }] })),
            200,
        ),
        (
            "DELETE",
            format!("/v1/keys/{key_id}?dry_run=true"),
            None,
            200,
        ),
        ("POST", format!("/v1/keys/{key_id}/rotate"), None, 201),
        ("DELETE", format!("/v1/keys/{key_id}"), None, 204),
        ("GET", "/v1/usage".into(), None, 200),
        ("GET", "/v1/usage/days?after=2026-11-01".into(), None, 200),
        ("GET", "/v1/usage/buckets".into(), None, 200),
        ("GET", "/v1/events".into(), None, 200),
        (
            "GET",
            "/v1/buckets/backups/objects?delimiter=/".into(),
            None,
            200,
        ),
        (
            "POST",
            "/v1/objects/presign".into(),
            Some(
                json!({ "bucket": "backups", "key": "a/b.txt", "method": "GET", "expires_in_seconds": 600 }),
            ),
            200,
        ),
        (
            "POST",
            "/v1/objects/presign-write".into(),
            Some(json!({ "bucket": "backups", "op": "put", "key": "a/b.txt" })),
            200,
        ),
        ("GET", "/v1/tokens".into(), None, 200),
        ("GET", "/v1/tokens/verify".into(), None, 200),
        (
            "POST",
            "/v1/tokens".into(),
            Some(json!({ "name": "n", "scopes": ["usage:read"] })),
            201,
        ),
        (
            "DELETE",
            format!("/v1/tokens/{tok_id}?dry_run=true"),
            None,
            200,
        ),
        ("DELETE", format!("/v1/tokens/{tok_id}"), None, 204),
        ("POST", format!("/v1/tokens/{tok_id}/roll"), None, 404),
        ("GET", "/v1/audit".into(), None, 200),
        ("DELETE", "/v1/account".into(), None, 202),
        ("POST", "/v1/account/deletion/cancel".into(), None, 200),
    ];
    let mut seen = std::collections::BTreeSet::from(["keys.create"]);
    for (method, target, body, want) in calls {
        h.api.ports.env.advance(1000);
        let confirmed = (method == "DELETE" && target == "/v1/buckets/fresh")
            || method == "PATCH"
            || target == "/v1/objects/presign-write";
        let r = if confirmed {
            h.console_call(method, &target, "usr_owner", body)
        } else {
            h.call(method, &target, &owner, body)
        };
        assert_eq!(r.status, want, "{method} {target}: {}", r.json_body());
        let path = target.split('?').next().unwrap_or_default().to_owned();
        if let Ok(m) = kofra_api_core::router::route(method, &path) {
            seen.insert(m.op.id);
        }
    }
    let all: std::collections::BTreeSet<&str> =
        t::routes::OPERATIONS.iter().map(|o| o.id).collect();
    assert_eq!(seen, all, "every operation of the contract is exercised");
    let events = h.call("GET", "/v1/events", &owner, None).json_body();
    assert!(events["next_cursor"].is_string());
    assert!(!events["data"].as_array().expect("data").is_empty());
}

/// A console request for a write link, one second after the last (writes
/// are limited to 2 per second).
fn write_link(h: &H, user: &str, body: Value) -> kofra_api_core::http::Response {
    h.api.ports.env.advance(1000);
    h.console_call("POST", "/v1/objects/presign-write", user, Some(body))
}

#[test]
fn a_write_link_is_for_console_members_who_may_write_objects() {
    let h = setup();
    let put = || json!({ "bucket": "photos", "op": "put", "key": "docs/" });
    let call = |user: &str, body: Value| write_link(&h, user, body);
    for user in ["usr_owner", "usr_admin", "usr_member"] {
        let r = call(user, put());
        assert_eq!(r.status, 200, "{user}: {}", r.json_body());
        assert_eq!(r.json_body()["method"], "PUT");
        assert_eq!(r.header("Cache-Control"), Some("no-store"));
    }
    for user in ["usr_viewer", "usr_billing"] {
        assert_eq!(code(&call(user, put())), "role_forbidden", "{user}");
    }
    let bad_bucket = call(
        "usr_owner",
        json!({ "bucket": "nope", "op": "delete_objects" }),
    );
    assert_eq!(code(&bad_bucket), "bucket_not_found");
}

#[test]
fn a_read_only_account_gets_links_that_free_storage_but_none_that_add_data() {
    let h = setup();
    h.api.ports.storage.set_access(
        "t_a",
        t::AccountState::Suspended,
        t::AccountAccess::ReadOnly,
    );
    let call = |body: Value| write_link(&h, "usr_owner", body);
    for op in ["put", "multipart_create"] {
        let r = call(json!({ "bucket": "photos", "op": op, "key": "a" }));
        assert_eq!(code(&r), "account_read_only", "{op}");
    }
    assert_eq!(
        call(json!({ "bucket": "photos", "op": "delete_objects" })).status,
        200
    );
}

#[test]
fn a_write_link_has_the_method_of_its_op_and_only_the_fields_of_its_op() {
    let h = setup();
    let call = |body: Value| write_link(&h, "usr_owner", body);
    for (body, method) in [
        (json!({ "op": "put", "key": "a" }), "PUT"),
        (json!({ "op": "multipart_create", "key": "a" }), "POST"),
        (
            json!({ "op": "multipart_part", "key": "a", "upload_id": "u-1", "part_number": 10000 }),
            "PUT",
        ),
        (
            json!({ "op": "multipart_complete", "key": "a", "upload_id": "u-1" }),
            "POST",
        ),
        (
            json!({ "op": "multipart_abort", "key": "a", "upload_id": "u-1" }),
            "DELETE",
        ),
        (json!({ "op": "delete_objects" }), "POST"),
    ] {
        let mut body = body;
        body["bucket"] = json!("photos");
        let r = call(body.clone());
        assert_eq!(r.status, 200, "{body}: {}", r.json_body());
        assert_eq!(r.json_body()["method"], method, "{body}");
    }
    for (body, pointer) in [
        (json!({ "op": "put" }), "/key"),
        (json!({ "op": "put", "key": "" }), "/key"),
        (json!({ "op": "put", "key": "é".repeat(513) }), "/key"),
        (json!({ "op": "delete_objects", "key": "a" }), "/key"),
        (
            json!({ "op": "put", "key": "a", "upload_id": "u" }),
            "/upload_id",
        ),
        (
            json!({ "op": "multipart_part", "key": "a", "part_number": 1 }),
            "/upload_id",
        ),
        (
            json!({ "op": "multipart_complete", "key": "a", "upload_id": "a&b" }),
            "/upload_id",
        ),
        (
            json!({ "op": "multipart_part", "key": "a", "upload_id": "u" }),
            "/part_number",
        ),
        (
            json!({ "op": "multipart_part", "key": "a", "upload_id": "u", "part_number": 10001 }),
            "/part_number",
        ),
        (
            json!({ "op": "multipart_abort", "key": "a", "upload_id": "u", "part_number": 1 }),
            "/part_number",
        ),
        (json!({ "op": "copy", "key": "a" }), "/op"),
    ] {
        let mut body = body;
        body["bucket"] = json!("photos");
        let r = call(body.clone());
        assert_eq!(code(&r), "validation_failed", "{body}");
        let errors = r.json_body()["errors"].clone();
        assert!(
            errors
                .as_array()
                .expect("errors")
                .iter()
                .any(|e| e["pointer"] == pointer),
            "{body}: {errors}"
        );
    }
}

fn contract() -> Value {
    serde_json::from_str(t::OPENAPI_JSON).expect("contract")
}

fn each_operation(f: impl Fn(&str, &Value)) {
    let spec = contract();
    for item in spec["paths"].as_object().expect("paths").values() {
        for op in item.as_object().expect("item").values() {
            if let Some(id) = op.get("operationId").and_then(Value::as_str) {
                f(id, op);
            }
        }
    }
}

#[test]
fn the_handlers_accept_exactly_the_contract_query_parameters() {
    let spec = contract();
    each_operation(|id, op| {
        let mut want: Vec<String> = op["parameters"]
            .as_array()
            .map(|ps| {
                ps.iter()
                    .filter_map(|p| {
                        let p = match p.get("$ref").and_then(Value::as_str) {
                            Some(r) => spec.pointer(r.trim_start_matches('#')).expect("ref"),
                            None => p,
                        };
                        (p["in"] == "query")
                            .then(|| p["name"].as_str().unwrap_or_default().to_owned())
                    })
                    .collect()
            })
            .unwrap_or_default();
        want.sort();
        let mut got: Vec<String> = handlers::declared_query(id)
            .iter()
            .map(|s| (*s).to_owned())
            .collect();
        got.sort();
        assert_eq!(got, want, "{id}");
    });
}

#[test]
fn read_only_refusals_and_tenant_needs_match_the_contract() {
    each_operation(|id, op| {
        let declares = op["x-kofra-errors"]
            .as_array()
            .is_some_and(|e| e.iter().any(|c| c == "account_read_only"));
        // Its handler refuses only the links that add data.
        let by_handler = id == "objects.presign_write";
        assert_eq!(
            handlers::refused_when_read_only(id),
            declares && !by_handler,
            "{id}"
        );
        let unavailable = op["responses"]["403"]["content"]["application/problem+json"]["examples"]
            .get("account_unavailable")
            .is_some();
        assert_eq!(!handlers::works_when_unavailable(id), unavailable, "{id}");
    });
}

#[test]
fn a_refused_dry_run_is_recorded_as_one() {
    let h = setup();
    let viewer = h.with_role("usr_viewer");
    h.call("DELETE", "/v1/buckets/photos?dry_run=true", &viewer, None);
    let rows = h.api.ports.audit.rows();
    assert_eq!(rows.len(), 1);
    assert!(rows[0].dry_run);
    assert_eq!(rows[0].outcome.as_str(), "refused");
}

#[test]
fn dry_run_false_is_the_same_request_as_no_dry_run() {
    let h = setup();
    let mut r = h.console_req("DELETE", "/v1/buckets/photos?dry_run=false", "usr_owner");
    r.headers.push(("Idempotency-Key".into(), "d1".into()));
    assert_eq!(h.send(r).status, 204);
    let mut r = h.console_req("DELETE", "/v1/buckets/photos", "usr_owner");
    r.headers.push(("Idempotency-Key".into(), "d1".into()));
    let again = h.send(r);
    assert_eq!(
        (again.status, again.header("Idempotent-Replayed")),
        (204, Some("true"))
    );
}

#[test]
fn the_feed_has_no_next_link_at_its_end_and_lists_keep_theirs() {
    let h = setup();
    let owner = h.owner();
    let r = h.call("GET", "/v1/events", &owner, None);
    assert!(r.json_body()["next_cursor"].is_string());
    assert!(r.header("Link").is_none());
    h.call(
        "POST",
        "/v1/buckets",
        &owner,
        Some(json!({ "name": "e-1" })),
    );
    let r = h.call("GET", "/v1/events?limit=1", &owner, None);
    assert!(r.header("Link").is_some());
}

#[test]
fn a_bucket_limited_cursor_does_not_show_hidden_buckets() {
    use base64::Engine;
    let h = setup();
    h.api.ports.storage.add_bucket("t_a", "zz-hidden", 0, 0);
    h.api.ports.storage.add_bucket("t_a", "zzz-last", 0, 0);
    let (tok, _) = h.token(Tok {
        buckets: Some(&["photos", "zzz-last"]),
        ..Tok::default()
    });
    let r = h.call("GET", "/v1/buckets?limit=3", &tok, None);
    let c = r.json_body()["next_cursor"]
        .as_str()
        .expect("cursor")
        .to_owned();
    let raw = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(&c)
        .expect("b64");
    assert!(!raw.windows(9).any(|w| w == b"zz-hidden"));
    let r = h.call(
        "GET",
        &format!("/v1/buckets?limit=3&cursor={c}"),
        &tok,
        None,
    );
    assert_eq!(r.json_body()["data"][0]["name"], "zzz-last");
}

#[test]
fn keys_rotate_and_tokens_roll_record_the_new_credential_id_in_audit() {
    let h = setup();
    let owner = h.owner();
    let key = h
        .call(
            "POST",
            "/v1/keys",
            &owner,
            Some(json!({ "grants": [{ "bucket": "photos", "access": "read" }] })),
        )
        .json_body();
    let old_key = key["id"].as_str().expect("id").to_owned();
    let rotated = h
        .call("POST", &format!("/v1/keys/{old_key}/rotate"), &owner, None)
        .json_body();
    let new_key = rotated["id"].as_str().expect("new id").to_owned();
    assert_ne!(old_key, new_key);
    let rows = h.api.ports.audit.rows();
    let rotate_row = rows
        .iter()
        .rev()
        .find(|row| row.operation == "keys.rotate")
        .expect("keys.rotate audit row");
    assert_eq!(rotate_row.target.as_deref(), Some(new_key.as_str()));

    let tok = h
        .call(
            "POST",
            "/v1/tokens",
            &owner,
            Some(json!({ "name": "roll-audit", "scopes": ["usage:read"] })),
        )
        .json_body();
    let old_tok = tok["id"].as_str().expect("id").to_owned();
    let rolled = h
        .call("POST", &format!("/v1/tokens/{old_tok}/roll"), &owner, None)
        .json_body();
    let new_tok = rolled["id"].as_str().expect("new id").to_owned();
    assert_ne!(old_tok, new_tok);
    let rows = h.api.ports.audit.rows();
    let roll_row = rows
        .iter()
        .rev()
        .find(|row| row.operation == "tokens.roll")
        .expect("tokens.roll audit row");
    assert_eq!(roll_row.target.as_deref(), Some(new_tok.as_str()));

    h.api.ports.audit.fail_skip.set(1);
    h.api
        .ports
        .audit
        .fail_next
        .set(Some(kofra_api_core::ports::PortError::Unavailable {
            retry_after: 1,
        }));
    let r2 = h.call("POST", &format!("/v1/keys/{new_key}/rotate"), &owner, None);
    assert_eq!(r2.status, 201);
    let rows = h.api.ports.audit.rows();
    let pending_rotate = rows
        .iter()
        .rev()
        .find(|row| row.operation == "keys.rotate")
        .expect("pending keys.rotate row");
    assert_eq!(
        pending_rotate.target.as_deref(),
        Some(new_key.as_str()),
        "pending keys.rotate row must keep source ID when audit finish fails"
    );

    h.api.ports.audit.fail_skip.set(1);
    h.api
        .ports
        .audit
        .fail_next
        .set(Some(kofra_api_core::ports::PortError::Unavailable {
            retry_after: 1,
        }));
    let r3 = h.call("POST", &format!("/v1/tokens/{new_tok}/roll"), &owner, None);
    assert_eq!(r3.status, 201);
    let rows = h.api.ports.audit.rows();
    let pending_roll = rows
        .iter()
        .rev()
        .find(|row| row.operation == "tokens.roll")
        .expect("pending tokens.roll row");
    assert_eq!(
        pending_roll.target.as_deref(),
        Some(new_tok.as_str()),
        "pending tokens.roll row must keep source ID when audit finish fails"
    );
}
