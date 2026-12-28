mod common;

use common::*;
use kofra_api_core::{
    idempotency::{self, LEASE_MS},
    ports::{IdempotencyStore, StorageError},
};
use serde_json::json;

#[test]
fn daily_usage_keeps_the_date_filter_and_null_terminal_cursor() {
    let h = setup();
    let owner = h.owner();
    for (day, status) in [
        ("2026-11-01", "final"),
        ("2026-11-02", "under_review"),
        ("2026-11-03", "provisional"),
    ] {
        let usage = json!({
            "day": day,
            "downloaded_bytes": 9,
            "peak_stored_bytes": 9007199254740993_i64,
            "requests_approx": 4,
            "status": status,
            "uploaded_bytes": 17,
        });
        h.api
            .ports
            .storage
            .add_usage_day("t_a", serde_json::from_value(usage).expect("usage day"));
    }

    let first = h.call(
        "GET",
        "/v1/usage/days?after=2026-11-01&limit=1",
        &owner,
        None,
    );
    let body = first.json_body();
    let cursor = body["next_cursor"].as_str().expect("cursor");
    assert_eq!(body["data"][0]["day"], "2026-11-02");
    assert_eq!(body["data"][0]["status"], "under_review");
    assert_eq!(body["data"][0]["peak_stored_bytes"], 9007199254740993_i64);
    let next = format!("/v1/usage/days?cursor={cursor}&after=2026-11-01&limit=1");
    assert_eq!(
        first.header("Link"),
        Some(format!("<{next}>; rel=\"next\"").as_str())
    );

    let last = h.call("GET", &next, &owner, None);
    assert_eq!(last.header("Link"), None);
    assert_eq!(
        last.json_body(),
        json!({"data": [{
            "day": "2026-11-03",
            "downloaded_bytes": 9,
            "peak_stored_bytes": 9007199254740993_i64,
            "requests_approx": 4,
            "status": "provisional",
            "uploaded_bytes": 17,
        }], "next_cursor": null})
    );
}

#[test]
fn one_busy_credential_does_not_lock_out_the_workspace() {
    let h = setup();
    let viewer = h.with_role("usr_viewer");
    for _ in 0..400 {
        h.call("GET", "/v1/buckets", &viewer, None);
    }
    assert_eq!(h.call("GET", "/v1/buckets", &h.owner(), None).status, 200);
    let read_only = h
        .token(Tok {
            scopes: &["buckets:read"],
            ..Tok::default()
        })
        .0;
    let mut answers = std::collections::BTreeMap::new();
    for _ in 0..100 {
        let r = h.call(
            "POST",
            "/v1/buckets",
            &read_only,
            Some(json!({ "name": "nope" })),
        );
        *answers.entry(code(&r)).or_insert(0) += 1;
    }
    assert_eq!(answers.get("insufficient_scope"), Some(&10));
    assert_eq!(answers.get("rate_limited"), Some(&90));
    assert_eq!(h.api.ports.audit.rows().len(), 10);

    h.api.ports.env.advance(5_000);
    let mut refused = 0;
    for _ in 0..6 {
        let owner = h.owner();
        for _ in 0..50 {
            refused += usize::from(h.call("GET", "/v1/buckets", &owner, None).status == 429);
        }
    }
    assert_eq!(
        refused, 50,
        "the workspace total binds its credentials together"
    );
}

#[test]
fn rejected_creations_do_not_use_up_the_shared_creation_allowance() {
    let h = setup();
    let owner = h.owner();
    for _ in 0..40 {
        h.call("POST", "/v1/tokens", &owner, Some(json!({ "name": "" })));
    }
    let (limited, _) = h.token(Tok {
        ips: Some(&["203.0.113.0/24"]),
        ..Tok::default()
    });
    for _ in 0..30 {
        h.api.ports.env.advance(500);
        h.call(
            "POST",
            "/v1/keys",
            &limited,
            Some(json!({ "grants": [{ "bucket": "photos", "access": "read" }] })),
        );
    }
    let r = h.call(
        "POST",
        "/v1/tokens",
        &h.owner(),
        Some(json!({ "name": "ok", "scopes": ["usage:read"] })),
    );
    assert_eq!(r.status, 201);
}

#[test]
fn a_replay_is_not_charged_to_the_creation_allowance() {
    let h = setup();
    let mut first = None;
    for i in 0..30 {
        h.api.ports.env.advance(1000);
        let mut r = H::with_body(
            h.req("POST", "/v1/tokens", Some(&h.owner())),
            &json!({ "name": format!("t{i}"), "scopes": ["usage:read"] }),
        );
        if i == 0 {
            let tok = h.owner();
            r = H::with_body(
                h.req("POST", "/v1/tokens", Some(&tok)),
                &json!({ "name": "t0", "scopes": ["usage:read"] }),
            );
            r.headers.push(("Idempotency-Key".into(), "r1".into()));
            first = Some(tok);
        }
        assert_eq!(h.send(r).status, 201);
    }
    let tok = first.expect("first");
    let mut r = H::with_body(
        h.req("POST", "/v1/tokens", Some(&tok)),
        &json!({ "name": "t0", "scopes": ["usage:read"] }),
    );
    r.headers.push(("Idempotency-Key".into(), "r1".into()));
    let again = h.send(r);
    assert_eq!(
        (again.status, again.header("Idempotent-Replayed")),
        (201, Some("true"))
    );
}

#[test]
fn a_busy_answer_from_storage_is_not_stored_for_replay() {
    let h = setup();
    let owner = h.owner();
    h.api
        .ports
        .storage
        .fail_next
        .set(Some(StorageError::Busy { retry_after: 4 }));
    h.api.ports.storage.fail_skip.set(1);
    let send = || {
        let mut r = H::with_body(
            h.req("POST", "/v1/buckets", Some(&owner)),
            &json!({ "name": "busy" }),
        );
        r.headers.push(("Idempotency-Key".into(), "b1".into()));
        h.send(r)
    };
    let r = send();
    assert_eq!((r.status, r.header("Retry-After")), (429, Some("4")));
    assert_eq!(send().status, 201);
}

#[test]
fn a_takeover_finds_the_token_instead_of_making_a_second_one() {
    let h = setup();
    let (owner, id) = h.token(Tok::default());
    let body = json!({ "name": "once", "scopes": ["usage:read"] });
    let send = || {
        let mut r = H::with_body(h.req("POST", "/v1/tokens", Some(&owner)), &body);
        r.headers.push(("Idempotency-Key".into(), "t1".into()));
        h.send(r)
    };
    let bytes = serde_json::to_vec(&body).expect("json");
    let fp = idempotency::fingerprint(&id, "POST", "/v1/tokens", "", &bytes);
    let first = send();
    assert_eq!(first.status, 201);
    h.api.ports.idempotency.forget("ws_a", "t1");
    pollster::block_on(h.api.ports.idempotency.begin(
        "ws_a",
        "t1",
        &fp,
        h.now(),
        LEASE_MS,
        idempotency::TTL_MS,
    ))
    .expect("claim");
    h.api.ports.env.advance(LEASE_MS);
    let before = h.api.ports.directory.tokens().len();
    let again = send();
    assert_eq!(again.status, 201);
    assert_eq!(again.json_body()["id"], first.json_body()["id"]);
    assert!(again.json_body()["token"].is_null());
    assert_eq!(h.api.ports.directory.tokens().len(), before);
}

#[test]
fn a_crafted_path_never_reaches_the_audit_log() {
    let h = setup();
    let owner = h.owner();
    let long = format!("%1b%5b2J%0aIGNORE{}", "x".repeat(6000));
    let r = h.call("DELETE", &format!("/v1/buckets/{long}"), &owner, None);
    assert_eq!(code(&r), "validation_failed");
    assert!(h.api.ports.audit.rows().is_empty());
    let viewer = h.with_role("usr_viewer");
    h.call("DELETE", &format!("/v1/buckets/{long}"), &viewer, None);
    let rows = h.api.ports.audit.rows();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].target, None);
}

#[test]
fn operations_without_parameters_answer_unknown_field_for_any_query() {
    let h = setup();
    let owner = h.owner();
    for target in ["/v1/account?%zz", "/v1/usage?%zz=1", "/v1/account?x=%zz"] {
        assert_eq!(
            code(&h.call("GET", target, &owner, None)),
            "unknown_field",
            "{target}"
        );
    }
}

#[test]
fn bucket_limited_tokens_cannot_be_given_workspace_wide_scopes() {
    let h = setup();
    let owner = h.owner();
    for scope in ["audit:read", "account:delete"] {
        let r = h.call(
            "POST",
            "/v1/tokens",
            &owner,
            Some(json!({ "name": "x", "scopes": [scope], "buckets": ["photos"] })),
        );
        assert_eq!(code(&r), "validation_failed", "{scope}");
    }
}

#[test]
fn presigned_urls_are_never_kept_for_replay() {
    let h = setup();
    let owner = h.owner();
    let send = || {
        let mut r = H::with_body(
            h.req("POST", "/v1/objects/presign", Some(&owner)),
            &json!({ "bucket": "backups", "key": "a.txt", "method": "GET" }),
        );
        r.headers.push(("Idempotency-Key".into(), "p1".into()));
        h.send(r)
    };
    assert_eq!(send().status, 200);
    let again = send();
    assert_eq!(
        (again.status, again.header("Idempotent-Replayed")),
        (200, None)
    );
    assert!(again.json_body()["url"].is_string());
    let mut other = H::with_body(
        h.req("POST", "/v1/objects/presign", Some(&owner)),
        &json!({ "bucket": "backups", "key": "b.txt", "method": "GET" }),
    );
    other.headers.push(("Idempotency-Key".into(), "p1".into()));
    assert_eq!(code(&h.send(other)), "idempotency_key_reused");
}

#[test]
fn token_recovery_never_crosses_members_requests_or_the_key_lifetime() {
    let h = setup();
    let owner = h.owner();
    let member = h.with_role("usr_member");
    let make = |tok: &str, name: &str| {
        let mut r = H::with_body(
            h.req("POST", "/v1/tokens", Some(tok)),
            &json!({ "name": name, "scopes": ["usage:read"] }),
        );
        r.headers.push(("Idempotency-Key".into(), "same".into()));
        h.send(r)
    };
    let a = make(&owner, "owner-token");
    h.api.ports.env.advance(idempotency::TTL_MS);
    let c = make(&owner, "owner-token");
    assert_eq!(c.status, 201);
    assert_ne!(c.json_body()["id"], a.json_body()["id"]);
    assert!(c.json_body()["token"].is_string());
    assert_eq!(
        code(&make(&member, "member-token")),
        "idempotency_key_reused"
    );
    h.api.ports.idempotency.forget("ws_a", "same");
    assert_eq!(
        code(&make(&member, "member-token")),
        "idempotency_key_reused"
    );
    let recovered = make(&owner, "owner-token");
    assert_eq!(recovered.status, 201);
    assert_eq!(recovered.json_body()["id"], c.json_body()["id"]);
    assert!(recovered.json_body()["token"].is_null());
    h.api.ports.env.advance(idempotency::TTL_MS);
    let b = make(&member, "member-token");
    assert_eq!(b.status, 201);
    assert_ne!(b.json_body()["id"], c.json_body()["id"]);
    assert!(b.json_body()["token"].is_string());
}

#[test]
fn per_bucket_usage_serialization_keeps_scoped_pages_and_cursors() {
    let h = setup();
    h.api.ports.storage.add_bucket("t_a", "zzz-last", 4096, 2);
    let (tok, _) = h.token(Tok {
        buckets: Some(&["photos", "zzz-last"]),
        ..Tok::default()
    });

    let first = h.call("GET", "/v1/usage/buckets?limit=1", &tok, None);
    assert_eq!(first.status, 200);
    let body = first.json_body();
    assert_eq!(first.body, serde_json::to_vec(&body).unwrap());
    let page: kofra_api_types::BucketUsageList = serde_json::from_value(body).unwrap();
    assert_eq!(page.data.len(), 1);
    assert_eq!(page.data[0].bucket.as_str(), "photos");
    let cursor = page.next_cursor.unwrap();
    let path = format!("/v1/usage/buckets?cursor={}&limit=1", cursor.as_str());
    assert_eq!(
        first.header("Link"),
        Some(format!("<{path}>; rel=\"next\"").as_str())
    );

    let last = h.call("GET", &path, &tok, None);
    assert_eq!(last.status, 200);
    assert_eq!(last.header("Link"), None);
    let body = last.json_body();
    assert_eq!(last.body, serde_json::to_vec(&body).unwrap());
    assert!(body.get("next_cursor").unwrap().is_null());
    let page: kofra_api_types::BucketUsageList = serde_json::from_value(body).unwrap();
    assert_eq!(page.data.len(), 1);
    assert_eq!(page.data[0].bucket.as_str(), "zzz-last");
    assert_eq!(page.data[0].object_count, 2);
    assert_eq!(page.data[0].stored_bytes, 4096);
}

#[test]
fn a_filtered_event_page_keeps_its_next_link() {
    let h = setup();
    let owner = h.owner();
    h.call(
        "POST",
        "/v1/buckets",
        &owner,
        Some(json!({ "name": "hidden-1" })),
    );
    h.call(
        "POST",
        "/v1/buckets",
        &owner,
        Some(json!({ "name": "seen-1" })),
    );
    let (tok, _) = h.token(Tok {
        buckets: Some(&["seen-1"]),
        ..Tok::default()
    });
    let r = h.call("GET", "/v1/events?limit=1", &tok, None);
    assert!(r.json_body()["data"].as_array().expect("data").is_empty());
    assert!(r.header("Link").is_some());
}

#[test]
fn bucket_limited_tokens_see_only_events_about_their_buckets() {
    let h = setup();
    let owner = h.owner();
    h.call(
        "POST",
        "/v1/buckets",
        &owner,
        Some(json!({ "name": "seen" })),
    );
    h.call(
        "POST",
        "/v1/buckets",
        &owner,
        Some(json!({ "name": "unseen" })),
    );
    h.call(
        "POST",
        "/v1/keys",
        &owner,
        Some(json!({ "grants": [{ "bucket": "unseen", "access": "read" }] })),
    );
    let (tok, _) = h.token(Tok {
        buckets: Some(&["seen"]),
        ..Tok::default()
    });
    let body = h.call("GET", "/v1/events", &tok, None).json_body();
    let types: Vec<String> = body["data"]
        .as_array()
        .expect("data")
        .iter()
        .map(|e| {
            format!(
                "{} {}",
                e["type"].as_str().unwrap_or_default(),
                e["data"]["bucket"]
            )
        })
        .collect();
    assert_eq!(types, ["bucket.created \"seen\""]);
}

#[test]
fn a_retry_after_a_lost_record_never_deletes_data() {
    let h = setup();
    let delete = || {
        let mut r = h.console_req("DELETE", "/v1/buckets/photos", "usr_owner");
        r.headers.push(("Idempotency-Key".into(), "del".into()));
        h.send(r)
    };
    assert_eq!(delete().status, 204);
    h.api.ports.idempotency.forget("ws_a", "del");
    let retry = delete();
    assert_eq!(
        (retry.status, code(&retry).as_str()),
        (404, "bucket_not_found")
    );
    h.api.ports.idempotency.forget("ws_a", "del");
    h.api.ports.storage.add_bucket("t_a", "photos", 0, 0);
    h.api.ports.storage.add_object("t_a", "photos", "a.txt", 3);
    let retry = delete();
    assert_eq!(
        (retry.status, code(&retry).as_str()),
        (409, "bucket_not_empty")
    );
    assert!(
        h.api
            .ports
            .storage
            .bucket_names("t_a")
            .contains(&"photos".to_owned())
    );
}

#[test]
fn bucket_delete_conflict_says_that_a_used_bucket_is_kept() {
    let h = setup();
    let owner = h.owner();
    let bucket = h.call("GET", "/v1/buckets/photos", &owner, None);
    assert_eq!(bucket.status, 200);
    assert_eq!(bucket.json_body()["object_count"], 0);

    // Storage can refuse an apparently empty bucket with an unfinished
    // multipart upload or retained history.
    h.api
        .ports
        .storage
        .fail_next
        .set(Some(StorageError::BucketNotEmpty));
    let mut request = h.console_req("DELETE", "/v1/buckets/photos", "usr_owner");
    request
        .headers
        .push(("Idempotency-Key".into(), "delete-photos".into()));
    let response = h.send(request);
    assert_eq!(response.status, 409);
    let problem = response.json_body();
    assert_eq!(problem["code"], "bucket_not_empty");
    assert_eq!(problem["retryable"], false);
    let hint = problem["hint"].as_str().expect("recovery hint");
    for action in [
        "versions and delete markers",
        "abort unfinished multipart uploads",
        "does not make it deletable",
    ] {
        assert!(hint.contains(action), "missing {action:?} in {hint:?}");
    }
}

#[test]
fn known_limit_a_retry_after_a_lost_record_deletes_an_empty_bucket_made_again() {
    let h = setup();
    let delete = || {
        let mut r = h.console_req("DELETE", "/v1/buckets/photos", "usr_owner");
        r.headers.push(("Idempotency-Key".into(), "del".into()));
        h.send(r)
    };
    assert_eq!(delete().status, 204);
    h.api.ports.idempotency.forget("ws_a", "del");
    h.api.ports.storage.add_bucket("t_a", "photos", 0, 0);
    assert_eq!(delete().status, 204);
    assert!(
        !h.api
            .ports
            .storage
            .bucket_names("t_a")
            .contains(&"photos".to_owned())
    );
}

#[test]
fn bucket_limited_tokens_see_only_tokens_inside_their_buckets() {
    let h = setup();
    let (limited, _) = h.token(Tok {
        user: "usr_admin",
        buckets: Some(&["photos"]),
        ..Tok::default()
    });
    h.token(Tok {
        user: "usr_member",
        buckets: Some(&["backups"]),
        ..Tok::default()
    });
    let body = h.call("GET", "/v1/tokens", &limited, None).json_body();
    assert!(
        !serde_json::to_string(&body)
            .expect("json")
            .contains("backups")
    );
    assert_eq!(body["data"].as_array().expect("data").len(), 1);
}

#[test]
fn a_hidden_storage_page_is_read_past() {
    let h = setup();
    for i in 0..30 {
        h.api
            .ports
            .storage
            .add_bucket("t_a", &format!("aa-{i:02}"), 0, 0);
    }
    let (tok, _) = h.token(Tok {
        buckets: Some(&["photos"]),
        ..Tok::default()
    });
    let r = h.call("GET", "/v1/buckets?limit=10", &tok, None);
    assert_eq!(r.json_body()["data"][0]["name"], "photos");
}

#[test]
fn a_repeated_key_header_on_a_read_is_ignored() {
    let h = setup();
    let owner = h.owner();
    let mut r = h.req("GET", "/v1/account", Some(&owner));
    r.headers.push(("Idempotency-Key".into(), "a".into()));
    r.headers.push(("Idempotency-Key".into(), "b".into()));
    assert_eq!(h.send(r).status, 200);
}

#[test]
fn a_leaked_address_limited_token_does_not_slow_its_owner_or_the_workspace() {
    let h = setup();
    let (tok, _) = h.token(Tok {
        ips: Some(&["203.0.113.0/24"]),
        ..Tok::default()
    });
    for _ in 0..300 {
        let mut r = h.req("POST", "/v1/buckets", Some(&tok));
        r.client_ip = Some("198.51.100.9".parse().expect("ip"));
        h.send(H::with_body(r, &json!({ "name": "x-y" })));
    }
    assert_eq!(h.api.ports.audit.rows().len(), 10);
    assert_eq!(h.call("GET", "/v1/buckets", &tok, None).status, 200);
    assert_eq!(h.call("GET", "/v1/buckets", &h.owner(), None).status, 200);
}

#[test]
fn an_encoded_refused_dry_run_is_recorded_as_one() {
    let h = setup();
    let viewer = h.with_role("usr_viewer");
    h.call("DELETE", "/v1/buckets/photos?dry%5Frun=true", &viewer, None);
    assert!(h.api.ports.audit.rows()[0].dry_run);
}

#[test]
fn a_presign_target_is_cleaned_before_it_is_logged() {
    let h = setup();
    let (tok, _) = h.token(Tok {
        scopes: &["objects:read"],
        buckets: Some(&["photos"]),
        ..Tok::default()
    });
    let key = format!("\u{1b}[2J\n{}", "k".repeat(900));
    h.call(
        "POST",
        "/v1/objects/presign",
        &tok,
        Some(json!({ "bucket": "backups", "key": key, "method": "GET" })),
    );
    let rows = h.api.ports.audit.rows();
    let target = rows[0].target.clone().unwrap_or_default();
    assert!(
        target.len() <= 256 && !target.chars().any(char::is_control),
        "{target:?}"
    );
}

#[test]
fn an_address_refused_key_creation_is_in_the_audit_log() {
    let h = setup();
    let (tok, _) = h.token(Tok {
        ips: Some(&["203.0.113.0/24"]),
        ..Tok::default()
    });
    let r = h.call(
        "POST",
        "/v1/keys",
        &tok,
        Some(json!({ "grants": [{ "bucket": "photos", "access": "read" }] })),
    );
    assert_eq!(code(&r), "ip_not_allowed");
    let rows = h.api.ports.audit.rows();
    assert_eq!(rows.len(), 1);
    assert_eq!(
        (rows[0].operation.as_str(), rows[0].outcome.as_str()),
        ("keys.create", "refused")
    );
}

#[test]
fn a_retried_key_change_after_a_lost_record_answers_its_first_result() {
    let h = setup();
    let owner = h.owner();
    let k = h.call(
        "POST",
        "/v1/keys",
        &owner,
        Some(json!({ "grants": [{ "bucket": "photos", "access": "read" }] })),
    );
    let id = k.json_body()["id"].as_str().expect("id").to_owned();
    let widen = || {
        let mut r = H::with_body(
            h.console_req("PATCH", &format!("/v1/keys/{id}"), "usr_owner"),
            &json!({ "grants": [{ "bucket": "backups", "access": "read" }] }),
        );
        r.headers.push(("Idempotency-Key".into(), "uk".into()));
        h.send(r)
    };
    assert_eq!(widen().status, 200);
    let revoke = || {
        let mut r = h.req("DELETE", &format!("/v1/keys/{id}"), Some(&owner));
        r.headers.push(("Idempotency-Key".into(), "rk".into()));
        h.send(r)
    };
    assert_eq!(revoke().status, 204);
    h.api.ports.idempotency.forget("ws_a", "rk");
    assert_eq!(revoke().status, 204);
    h.api.ports.idempotency.forget("ws_a", "uk");
    assert_eq!(widen().status, 200);
}

#[test]
fn hidden_token_pages_are_read_past() {
    let h = setup();
    let (limited, _) = h.token(Tok {
        user: "usr_admin",
        buckets: Some(&["photos"]),
        ..Tok::default()
    });
    for _ in 0..12 {
        h.token(Tok {
            user: "usr_member",
            buckets: Some(&["backups"]),
            ..Tok::default()
        });
    }
    let r = h.call("GET", "/v1/tokens?limit=5", &limited, None);
    assert_eq!(r.json_body()["data"].as_array().expect("data").len(), 1);
    assert!(r.json_body()["next_cursor"].is_null());
}

#[test]
fn many_tokens_of_one_workspace_cannot_flood_its_audit_log() {
    let h = setup();
    let tokens: Vec<String> = (0..30)
        .map(|_| {
            h.token(Tok {
                user: "usr_viewer",
                scopes: &["buckets:read"],
                ..Tok::default()
            })
            .0
        })
        .collect();
    for tok in &tokens {
        for _ in 0..10 {
            h.call("POST", "/v1/buckets", tok, Some(json!({ "name": "nope" })));
        }
    }
    assert_eq!(h.api.ports.audit.rows().len(), 60);
}

#[test]
fn one_credential_cannot_use_up_the_workspace_refusal_rows() {
    let h = setup();
    let (noisy, _) = h.token(Tok {
        user: "usr_viewer",
        scopes: &["buckets:read"],
        ..Tok::default()
    });
    for _ in 0..600 {
        h.api.ports.env.advance(500);
        h.call(
            "POST",
            "/v1/buckets",
            &noisy,
            Some(json!({ "name": "nope" })),
        );
    }
    let before = h.api.ports.audit.rows().len();
    assert!(before <= 10 + 300 / 6 + 1, "{before}");
    let other = h
        .token(Tok {
            scopes: &["buckets:read"],
            ..Tok::default()
        })
        .0;
    h.call(
        "POST",
        "/v1/buckets",
        &other,
        Some(json!({ "name": "nope" })),
    );
    assert_eq!(h.api.ports.audit.rows().len(), before + 1);
}

#[test]
fn same_time_events_are_not_repeated_or_skipped_across_pages() {
    let h = setup();
    let owner = h.owner();
    for name in ["same-time-first", "same-time-second"] {
        let created = h.call("POST", "/v1/buckets", &owner, Some(json!({ "name": name })));
        assert_eq!(created.status, 201);
    }
    let events = h.api.ports.storage.events_of("t_a");
    assert_eq!(events.len(), 2);
    assert_ne!(events[0].id, events[1].id);

    let first = h.call("GET", "/v1/events?limit=1", &owner, None);
    assert_eq!(first.status, 200);
    let first = first.json_body();
    let cursor = first["next_cursor"].as_str().expect("first cursor");
    let second = h.call(
        "GET",
        &format!("/v1/events?limit=1&cursor={cursor}"),
        &owner,
        None,
    );
    assert_eq!(second.status, 200);
    let second = second.json_body();
    assert_eq!(first["data"].as_array().expect("first page").len(), 1);
    assert_eq!(second["data"].as_array().expect("second page").len(), 1);
    assert_eq!(
        first["data"][0]["created_at"].as_str().expect("first time"),
        second["data"][0]["created_at"]
            .as_str()
            .expect("second time")
    );
    assert_eq!(
        json!([first["data"][0]["id"], second["data"][0]["id"]]),
        json!([events[0].id, events[1].id])
    );

    let cursor = second["next_cursor"].as_str().expect("second cursor");
    let end = h.call(
        "GET",
        &format!("/v1/events?limit=1&cursor={cursor}"),
        &owner,
        None,
    );
    assert_eq!(end.status, 200);
    let end = end.json_body();
    assert!(end["data"].as_array().expect("empty page").is_empty());
    assert_eq!(end["next_cursor"].as_str(), Some(cursor));
}

#[test]
fn the_feed_end_hands_back_the_cursor_it_was_given() {
    let h = setup();
    let owner = h.owner();
    h.call(
        "POST",
        "/v1/buckets",
        &owner,
        Some(json!({ "name": "e-2" })),
    );
    let first = h.call("GET", "/v1/events", &owner, None).json_body();
    let c = first["next_cursor"].as_str().expect("cursor").to_owned();
    let end = h
        .call("GET", &format!("/v1/events?cursor={c}"), &owner, None)
        .json_body();
    assert!(end["data"].as_array().expect("data").is_empty());
    assert_eq!(end["next_cursor"].as_str(), Some(c.as_str()));
}

#[test]
fn a_storage_key_conflict_is_not_stored_as_the_keys_answer() {
    let h = setup();
    let owner = h.owner();
    let create = |name: &str| {
        let mut r = H::with_body(
            h.req("POST", "/v1/buckets", Some(&owner)),
            &json!({ "name": name }),
        );
        r.headers.push(("Idempotency-Key".into(), "kc".into()));
        h.send(r)
    };
    assert_eq!(create("aaa").status, 201);
    h.api.ports.idempotency.forget("ws_a", "kc");
    assert_eq!(code(&create("bbb")), "idempotency_key_reused");
    assert_eq!(create("aaa").status, 201);
}

#[test]
fn an_audit_link_keeps_a_time_offset_and_can_be_followed() {
    let h = setup();
    let owner = h.owner();
    for i in 0..3 {
        h.api.ports.env.advance(1000);
        h.call(
            "POST",
            "/v1/buckets",
            &owner,
            Some(json!({ "name": format!("off-{i}") })),
        );
    }
    let first = "/v1/audit?limit=1&since=2000-01-01T01%3A00%3A00%2B01%3A00";
    let r = h.call("GET", first, &owner, None);
    assert_eq!(r.status, 200);
    let link = r.header("Link").expect("Link").to_owned();
    assert!(
        link.contains("since=2000-01-01T01%3A00%3A00%2B01%3A00"),
        "{link}"
    );
    let target = link
        .strip_prefix('<')
        .and_then(|l| l.split_once(">; rel=\"next\""))
        .map(|(t, _)| t.to_owned())
        .expect("Link target");
    let next = h.call("GET", &target, &owner, None);
    assert_eq!(next.status, 200, "{target}");
    assert_ne!(
        next.json_body()["data"][0]["id"],
        r.json_body()["data"][0]["id"]
    );
}

#[test]
fn presigning_an_upload_says_only_downloads_are_offered_and_where_uploads_go() {
    for (label, body) in [
        (
            "PUT",
            json!({"bucket": "photos", "key": "a.txt", "method": "PUT"}),
        ),
        (
            "lowercase",
            json!({"bucket": "photos", "key": "a.txt", "method": "get"}),
        ),
        ("missing", json!({"bucket": "photos", "key": "a.txt"})),
    ] {
        let h = setup();
        let r = h.call("POST", "/v1/objects/presign", &h.owner(), Some(body));
        assert_eq!(
            (r.status, code(&r).as_str()),
            (400, "validation_failed"),
            "{label}"
        );
        let body = r.json_body();
        assert_eq!(body["errors"][0]["pointer"], "/method", "{label}");
        let detail = body["errors"][0]["detail"].as_str().expect("detail");
        assert!(detail.contains("`GET`"), "{label}: {detail}");
        assert!(
            detail.contains("S3 access key with `read_write` access"),
            "{label}: {detail}"
        );
    }
}

#[test]
fn a_wrong_method_or_a_near_miss_path_says_what_to_use_instead() {
    let h = setup();
    let owner = h.owner();
    for (method, path, status, allow, detail) in [
        (
            "GET",
            "/v1/objects/presign",
            405,
            Some("POST"),
            "GET is not allowed on this path. Use POST.",
        ),
        (
            "PUT",
            "/v1/buckets",
            405,
            Some("GET, POST"),
            "PUT is not allowed on this path. Use GET or POST.",
        ),
        (
            "GET",
            "/v1/buckets/",
            404,
            None,
            "No such endpoint. Remove the trailing slash.",
        ),
        (
            "POST",
            "/objects/presign",
            404,
            None,
            "No such endpoint. Paths in this API start with `/v1`.",
        ),
        ("GET", "/v1/bucket", 404, None, "No such endpoint."),
    ] {
        let r = h.send(h.req(method, path, Some(&owner)));
        assert_eq!(r.status, status, "{method} {path}");
        assert_eq!(r.header("Allow"), allow, "{method} {path}");
        assert_eq!(r.json_body()["detail"], detail, "{method} {path}");
    }
}

#[test]
fn handler_rejected_credential_calls_never_consume_the_workspace_creation_quota() {
    let h = setup();
    let viewer = h.with_role("usr_viewer");
    for _ in 0..30 {
        h.api.ports.env.advance(500);
        assert_eq!(
            code(&h.call(
                "POST",
                "/v1/tokens/tok_00000000000000000000000000/roll",
                &viewer,
                None,
            )),
            "token_not_found"
        );
    }
    for _ in 0..30 {
        h.api.ports.env.advance(500);
        assert_eq!(
            code(&h.call(
                "POST",
                "/v1/tokens",
                &viewer,
                Some(json!({ "name": "nope", "scopes": ["buckets:write"] })),
            )),
            "role_forbidden"
        );
    }
    let owner = h.owner();
    assert_eq!(
        h.call(
            "POST",
            "/v1/tokens",
            &owner,
            Some(json!({ "name": "ok", "scopes": ["usage:read"] })),
        )
        .status,
        201
    );
    assert_eq!(
        h.call(
            "POST",
            "/v1/keys",
            &owner,
            Some(json!({ "grants": [{ "bucket": "photos", "access": "read" }] })),
        )
        .status,
        201
    );
}

#[test]
fn refused_credential_creations_write_refused_audit_rows_except_rate_limited() {
    let h = setup();
    let viewer = h.with_role("usr_viewer");
    let owner = h.owner();

    let start = h.api.ports.audit.rows().len();
    let r = h.call(
        "POST",
        "/v1/tokens",
        &viewer,
        Some(json!({ "name": "nope", "scopes": ["buckets:write"] })),
    );
    assert_eq!((r.status, code(&r).as_str()), (403, "role_forbidden"));
    let r = h.call(
        "POST",
        "/v1/tokens/tok_00000000000000000000000000/roll",
        &viewer,
        None,
    );
    assert_eq!((r.status, code(&r).as_str()), (404, "token_not_found"));
    let r = h.call(
        "POST",
        "/v1/keys",
        &owner,
        Some(json!({ "grants": [{ "bucket": "missing", "access": "read" }] })),
    );
    assert_eq!((r.status, code(&r).as_str()), (404, "bucket_not_found"));

    let rows = h.api.ports.audit.rows();
    let added: Vec<_> = rows[start..]
        .iter()
        .map(|row| {
            (
                row.operation.as_str(),
                row.outcome,
                row.status,
                row.code.as_deref(),
            )
        })
        .collect();
    assert_eq!(
        added,
        vec![
            (
                "tokens.create",
                kofra_api_core::audit::Outcome::Refused,
                Some(403),
                Some("role_forbidden"),
            ),
            (
                "tokens.roll",
                kofra_api_core::audit::Outcome::Refused,
                Some(404),
                Some("token_not_found"),
            ),
            (
                "keys.create",
                kofra_api_core::audit::Outcome::Refused,
                Some(404),
                Some("bucket_not_found"),
            ),
        ]
    );
}

#[test]
fn comma_merged_content_type_header_is_refused() {
    let h = setup();
    let owner = h.owner();
    let mut req = h.req("POST", "/v1/buckets", Some(&owner));
    req.headers.push((
        "Content-Type".into(),
        "application/json; charset=utf-8, text/plain".into(),
    ));
    req.body = serde_json::to_vec(&json!({ "name": "merged" })).unwrap();
    let r = h.send(req);
    assert_eq!(
        (r.status, code(&r).as_str()),
        (415, "unsupported_media_type")
    );
}

#[test]
fn rate_limited_credential_creations_write_zero_audit_rows() {
    let h = setup();
    let owner = h.owner();
    for i in 0..30 {
        h.api.ports.env.advance(1000);
        let r = h.call(
            "POST",
            "/v1/tokens",
            &owner,
            Some(json!({ "name": format!("t-{i}"), "scopes": ["usage:read"] })),
        );
        assert_eq!(r.status, 201);
    }
    let before = h.api.ports.audit.rows().len();
    for i in 0..20 {
        h.api.ports.env.advance(500);
        let r = h.call(
            "POST",
            "/v1/tokens",
            &owner,
            Some(json!({ "name": format!("over-{i}"), "scopes": ["usage:read"] })),
        );
        assert_eq!((r.status, code(&r).as_str()), (429, "rate_limited"));
    }
    assert_eq!(
        h.api.ports.audit.rows().len(),
        before,
        "429 rate_limited credential calls must not write audit rows"
    );
}

#[test]
fn idempotency_key_reused_refusals_never_consume_creation_quota_and_recovery_works_at_cap() {
    let h = setup();
    let owner = h.owner();
    let viewer = h.with_role("usr_viewer");
    let mut seed = H::with_body(
        h.req("POST", "/v1/tokens", Some(&owner)),
        &json!({ "name": "seed", "scopes": ["usage:read"] }),
    );
    seed.headers
        .push(("Idempotency-Key".into(), "shared-k".into()));
    let created = h.send(seed);
    assert_eq!(created.status, 201);
    let seed_id = created.json_body()["id"].as_str().expect("id").to_owned();
    h.api.ports.idempotency.forget("ws_a", "shared-k");

    for _ in 0..30 {
        h.api.ports.env.advance(500);
        let mut bad = H::with_body(
            h.req("POST", "/v1/tokens", Some(&viewer)),
            &json!({ "name": "other", "scopes": ["usage:read"] }),
        );
        bad.headers
            .push(("Idempotency-Key".into(), "shared-k".into()));
        assert_eq!(code(&h.send(bad)), "idempotency_key_reused");
    }

    let mut last_id = seed_id.clone();
    for i in 1..30 {
        h.api.ports.env.advance(1000);
        let mut req = H::with_body(
            h.req("POST", "/v1/tokens", Some(&owner)),
            &json!({ "name": format!("cap-{i}"), "scopes": ["usage:read"] }),
        );
        req.headers
            .push(("Idempotency-Key".into(), format!("cap-k-{i}")));
        let r = h.send(req);
        assert_eq!(r.status, 201, "owner creation {i} blocked by 422 refusals");
        last_id = r.json_body()["id"].as_str().expect("id").to_owned();
    }

    let mut bad_roll = h.req("POST", &format!("/v1/tokens/{last_id}/roll"), Some(&owner));
    bad_roll
        .headers
        .push(("Idempotency-Key".into(), "shared-k".into()));
    assert_eq!(code(&h.send(bad_roll)), "idempotency_key_reused");

    h.api.ports.idempotency.forget("ws_a", "cap-k-29");
    let mut retry = H::with_body(
        h.req("POST", "/v1/tokens", Some(&owner)),
        &json!({ "name": "cap-29", "scopes": ["usage:read"] }),
    );
    retry
        .headers
        .push(("Idempotency-Key".into(), "cap-k-29".into()));
    let recovered = h.send(retry);
    assert_eq!(recovered.status, 201);
    assert_eq!(recovered.json_body()["id"], last_id);
    assert!(recovered.json_body()["token"].is_null());
}

#[test]
fn an_address_refused_key_rotation_is_refused_before_touching_storage() {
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
    let id = key["id"].as_str().expect("id").to_owned();
    let (limited, _) = h.token(Tok {
        ips: Some(&["203.0.113.0/24"]),
        ..Tok::default()
    });
    h.api
        .ports
        .storage
        .fail_next
        .set(Some(StorageError::Unavailable { retry_after: 1 }));
    h.api.ports.storage.fail_skip.set(1);
    let r = h.call("POST", &format!("/v1/keys/{id}/rotate"), &limited, None);
    assert_eq!(code(&r), "ip_not_allowed");
    let rows = h.api.ports.audit.rows();
    let last = rows.last().expect("audit row");
    assert_eq!(
        (last.operation.as_str(), last.outcome.as_str()),
        ("keys.rotate", "refused")
    );
}
