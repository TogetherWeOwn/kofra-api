mod common;

use common::*;
use kofra_api_core::{
    memory::Memory,
    ports::{Acting, Storage, StorageError},
    problem::Problem,
};
use kofra_api_types as t;
use pollster::block_on;
use serde_json::json;

#[test]
fn access_key_grant_errors_explain_how_to_fix_the_field() {
    let cases = [
        (json!([]), "/grants", "1 to 32 grants"),
        (
            json!(vec![json!({"bucket": "photos", "access": "read"}); 33]),
            "/grants",
            "1 to 32 grants",
        ),
        (
            json!([
                {"bucket": "photos", "access": "read"},
                {"bucket": "photos", "access": "read_write"},
            ]),
            "/grants",
            "list each bucket only once",
        ),
        (
            json!([null]),
            "/grants/0",
            "object with a `bucket` and `access`",
        ),
        (
            json!([{"bucket": "My_Photos", "access": "read"}]),
            "/grants/0/bucket",
            "GET /v1/buckets",
        ),
        (
            json!([{"bucket": "photos", "access": "write"}]),
            "/grants/0/access",
            "`read_write` to also write and delete objects",
        ),
    ];
    for (method, path) in [("POST", "/v1/keys"), ("PATCH", "/v1/keys/KF7Q2M8X4T7R5N0B")] {
        let h = setup();
        let owner = h.owner();
        for (grants, pointer, guidance) in &cases {
            let r = h.call(method, path, &owner, Some(json!({"grants": grants})));
            assert_eq!(r.status, 400, "{method} {pointer}");
            assert_eq!(code(&r), "validation_failed");
            let body = r.json_body();
            let field = &body["errors"][0];
            assert_eq!(field["pointer"], *pointer, "{method} {field}");
            assert_eq!(field["code"], "invalid_value");
            assert!(
                field["detail"].as_str().unwrap().contains(guidance),
                "{method} {field}"
            );
        }
        let r = h.call(
            method,
            path,
            &owner,
            Some(json!({"grants": [{"bucket": "photos"}]})),
        );
        assert_eq!(r.status, 400);
        assert_eq!(code(&r), "validation_failed");
        let body = r.json_body();
        let field = &body["errors"][0];
        assert_eq!(field["pointer"], "/grants/0/access");
        assert_eq!(field["code"], "missing");
        assert!(field["detail"].as_str().unwrap().contains("`read` to list"));
    }
}

const ACT: Acting<'static> = Acting {
    tenant: "t_a",
    principal: "usr_owner",
    idempotency_key: None,
    confirmation: None,
};

const CONSOLE: Acting<'static> = Acting {
    confirmation: Some(kofra_api_core::confirm::testing::CONSOLE),
    ..ACT
};

fn recorded(id: &'static str) -> Acting<'static> {
    Acting {
        confirmation: Some(kofra_api_core::confirm::testing::record(id)),
        ..ACT
    }
}

fn keyed(act: Acting<'static>, key: &'static str) -> Acting<'static> {
    Acting {
        idempotency_key: Some(key),
        ..act
    }
}

fn memory() -> Memory {
    let m = Memory::new(T0);
    m.storage.add_tenant("t_a");
    m.storage.add_bucket("t_a", "photos", 0, 0);
    m.storage.add_bucket("t_a", "backups", 0, 0);
    m
}

fn grant(bucket: &str, access: t::GrantInputAccess) -> t::GrantInput {
    serde_json::from_value(json!({
        "bucket": bucket,
        "access": match access {
            t::GrantInputAccess::Read => "read",
            t::GrantInputAccess::ReadWrite => "read_write",
        },
    }))
    .expect("grant")
}

#[test]
fn key_rotation_keeps_grants_and_cannot_bypass_console_confirmation() {
    let h = setup();
    let owner = h.owner();
    let write = h
        .console_call(
            "POST",
            "/v1/keys",
            "usr_owner",
            Some(json!({"grants": [{"bucket": "photos", "access": "read_write"}]})),
        )
        .json_body();
    let read = h
        .call(
            "POST",
            "/v1/keys",
            &owner,
            Some(json!({"grants": [{"bucket": "photos", "access": "read"}]})),
        )
        .json_body();
    let rotate = |key: &serde_json::Value, bearer: &str| {
        h.call(
            "POST",
            &format!("/v1/keys/{}/rotate", key["id"].as_str().unwrap()),
            bearer,
            None,
        )
    };
    assert_eq!(code(&rotate(&write, &owner)), "confirmation_required");
    let (other_bucket, _) = h.token(Tok {
        scopes: &["keys:write"],
        buckets: Some(&["backups"]),
        ..Tok::default()
    });
    assert_eq!(code(&rotate(&read, &other_bucket)), "key_not_found");
    let rotated = rotate(&read, &owner);
    assert_eq!(rotated.status, 201);
    let replacement = rotated.json_body();
    assert_ne!(replacement["id"], read["id"]);
    assert_eq!(replacement["grants"], read["grants"]);
    assert!(replacement["secret_access_key"].is_string());
    let list = h.call("GET", "/v1/keys", &owner, None).json_body();
    assert!(
        list["data"]
            .as_array()
            .unwrap()
            .iter()
            .any(|key| key["id"] == read["id"])
    );
}

#[test]
fn a_limited_key_is_not_replaced_by_one_without_its_limits() {
    let h = setup();
    let id = "ASVLEXAMPLE000000001";
    h.api.ports.storage.add_key(
        "t_a",
        id.parse().unwrap(),
        &[grant("photos", t::GrantInputAccess::Read)],
    );
    let path = format!("/v1/keys/{id}/rotate");
    let refused = h.call("POST", &path, &h.owner(), None);
    assert_eq!(refused.status, 400);
    assert_eq!(code(&refused), "validation_failed");
    let detail = refused.json_body()["detail"].to_string();
    assert!(detail.contains("limits"), "{detail}");
    assert_eq!(h.api.ports.storage.key_count("t_a"), 1);
    let (other_bucket, _) = h.token(Tok {
        scopes: &["keys:write"],
        buckets: Some(&["backups"]),
        ..Tok::default()
    });
    assert_eq!(
        code(&h.call("POST", &path, &other_bucket, None)),
        "key_not_found"
    );
}

#[test]
fn new_errors_have_catalogue_codes_and_not_now_ones_pass_retry_after() {
    let cases = [
        (
            StorageError::IdempotencyKeyInUse { retry_after: 30 },
            "idempotency_key_in_use",
            409,
            Some("30"),
        ),
        (StorageError::GrantNotHeld, "bucket_not_allowed", 403, None),
        (StorageError::InvalidCursor, "invalid_cursor", 400, None),
        (
            StorageError::DeletionNotCancellable,
            "deletion_not_cancellable",
            409,
            None,
        ),
    ];
    for (error, code, status, retry_after) in cases {
        assert_eq!(error.code(), code);
        let resp = Problem::from(error).render("req_1");
        assert_eq!(resp.status, status, "{code}");
        assert_eq!(resp.header("Retry-After"), retry_after, "{code}");
    }
    assert!(StorageError::IdempotencyKeyInUse { retry_after: 1 }.is_not_now());
    assert!(StorageError::Unavailable { retry_after: 1 }.is_not_now());
    assert!(StorageError::Busy { retry_after: 1 }.is_not_now());
    assert!(!StorageError::IdempotencyKeyReused.is_not_now());
    assert!(!StorageError::GrantNotHeld.is_not_now());
}

#[test]
fn the_storage_key_is_the_confirmation_record_else_the_clients_key() {
    let client = keyed(ACT, "client");
    assert_eq!(client.storage_key(), Some("client"));
    let console = Acting {
        confirmation: Some(kofra_api_core::confirm::testing::CONSOLE),
        ..client
    };
    assert_eq!(console.storage_key(), Some("client"));
    let record = Acting {
        confirmation: Some(kofra_api_core::confirm::testing::record("cfm_1")),
        ..client
    };
    assert_eq!(record.storage_key(), Some("cfm_1"));
    let record_only = Acting {
        confirmation: Some(kofra_api_core::confirm::testing::record("cfm_1")),
        ..ACT
    };
    assert_eq!(record_only.storage_key(), Some("cfm_1"));
    assert_eq!(ACT.storage_key(), None);
}

#[test]
fn storage_in_use_is_released_with_retry_after_and_the_retry_reaches_storage() {
    let h = setup();
    let owner = h.owner();
    let send = || {
        let mut r = H::with_body(
            h.req("POST", "/v1/buckets", Some(&owner)),
            &json!({ "name": "slow" }),
        );
        r.headers
            .push(("Idempotency-Key".into(), "k-in-use".into()));
        h.send(r)
    };
    h.api
        .ports
        .storage
        .fail_next
        .set(Some(StorageError::IdempotencyKeyInUse { retry_after: 30 }));
    h.api.ports.storage.fail_skip.set(1);
    let r = send();
    assert_eq!(
        (r.status, code(&r).as_str(), r.header("Retry-After")),
        (409, "idempotency_key_in_use", Some("30"))
    );
    let r = send();
    assert_eq!(r.status, 201);
    assert!(
        h.api
            .ports
            .storage
            .bucket_names("t_a")
            .contains(&"slow".to_owned())
    );
}

#[test]
fn storage_refusals_reach_the_client_with_their_codes() {
    let h = setup();
    let owner = h.owner();
    h.api
        .ports
        .storage
        .fail_next
        .set(Some(StorageError::GrantNotHeld));
    let r = h.call("GET", "/v1/buckets/photos/objects", &owner, None);
    assert_eq!((r.status, code(&r).as_str()), (403, "bucket_not_allowed"));
    h.api
        .ports
        .storage
        .fail_next
        .set(Some(StorageError::InvalidCursor));
    let r = h.call("GET", "/v1/buckets", &owner, None);
    assert_eq!((r.status, code(&r).as_str()), (400, "invalid_cursor"));
}

#[test]
fn a_key_create_replayed_by_storage_has_no_secret() {
    let h = setup();
    let owner = h.owner();
    let create = || {
        let mut r = H::with_body(
            h.req("POST", "/v1/keys", Some(&owner)),
            &json!({ "grants": [{ "bucket": "photos", "access": "read" }] }),
        );
        r.headers.push(("Idempotency-Key".into(), "k-key".into()));
        h.send(r)
    };
    let first = create();
    assert_eq!(first.status, 201);
    assert!(first.json_body()["secret_access_key"].is_string());
    h.api.ports.idempotency.forget("ws_a", "k-key");
    let replay = create();
    assert_eq!(replay.status, 201);
    assert_eq!(replay.json_body()["id"], first.json_body()["id"]);
    assert!(replay.json_body()["secret_access_key"].is_null());
    assert_eq!(h.api.ports.storage.key_count("t_a"), 1);
}

#[test]
fn revoking_a_revoked_key_is_ok() {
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
    let path = format!("/v1/keys/{}", key["id"].as_str().expect("id"));
    assert_eq!(h.call("DELETE", &path, &owner, None).status, 204);
    assert_eq!(h.call("DELETE", &path, &owner, None).status, 204);
    assert_eq!(
        code(&h.call("DELETE", "/v1/keys/KF00000000000000", &owner, None)),
        "key_not_found"
    );
}

#[test]
fn a_tenant_deletion_is_idempotent_by_its_key() {
    let m = memory();
    let s = &m.storage;
    block_on(async {
        let first = s.delete_tenant(recorded("del-1")).await.unwrap();
        let again = s.delete_tenant(recorded("del-1")).await.unwrap();
        assert_eq!(
            serde_json::to_value(&first).unwrap(),
            serde_json::to_value(&again).unwrap()
        );
        for other in [recorded("del-2"), recorded("del-4")] {
            assert_eq!(
                s.delete_tenant(other).await.unwrap_err(),
                StorageError::DeletionAlreadyRequested
            );
        }
        let seq = s.tenant("t_a").await.unwrap().deletion_seq.unwrap();
        s.restore_tenant(recorded("undo-1"), seq).await.unwrap();
        assert_eq!(
            s.delete_tenant(recorded("del-1")).await.unwrap_err(),
            StorageError::IdempotencyKeyReused
        );
        assert!(s.tenant("t_a").await.unwrap().deletion.is_none());
        s.delete_tenant(recorded("del-3")).await.unwrap();
        let tenant = s.tenant("t_a").await.unwrap();
        assert!(tenant.deletion.is_some());
        let third = tenant.deletion_seq.unwrap();
        assert!(third > seq);
        s.restore_tenant(recorded("undo-1b"), third).await.unwrap();
        assert_eq!(
            s.delete_tenant(recorded("del-3")).await.unwrap_err(),
            StorageError::IdempotencyKeyReused
        );
        s.delete_tenant(recorded("del-1")).await.unwrap();
        assert!(s.tenant("t_a").await.unwrap().deletion.is_some());
    });
}

#[test]
fn an_undo_names_the_deletion_it_undoes() {
    let m = memory();
    let s = &m.storage;
    block_on(async {
        assert_eq!(
            s.restore_tenant(recorded("undo-2"), 1).await.unwrap_err(),
            StorageError::DeletionNotRequested
        );
        s.delete_tenant(recorded("del-1")).await.unwrap();
        let first = s.tenant("t_a").await.unwrap().deletion_seq.unwrap();
        assert_eq!(
            s.restore_tenant(recorded("undo-3"), first + 7)
                .await
                .unwrap_err(),
            StorageError::DeletionNotRequested
        );
        s.restore_tenant(recorded("undo-4"), first).await.unwrap();
        s.restore_tenant(recorded("undo-5"), first).await.unwrap();
        let tenant = s.tenant("t_a").await.unwrap();
        assert_eq!(tenant.state, t::AccountState::Active);
        assert_eq!(tenant.deletion_seq, None);
        s.delete_tenant(recorded("del-2")).await.unwrap();
        assert_eq!(
            s.restore_tenant(recorded("undo-6"), first)
                .await
                .unwrap_err(),
            StorageError::DeletionNotRequested
        );
        assert!(s.tenant("t_a").await.unwrap().deletion.is_some());
        let second = s.tenant("t_a").await.unwrap().deletion_seq.unwrap();
        m.env.advance(31 * 24 * 3_600_000);
        assert_eq!(
            s.restore_tenant(recorded("undo-7"), second)
                .await
                .unwrap_err(),
            StorageError::DeletionFinal
        );
    });
}

#[test]
fn a_deletion_the_customer_did_not_start_cannot_be_cancelled() {
    let m = memory();
    m.storage.schedule_billing_deletion("t_a");
    let seq = block_on(m.storage.tenant("t_a"))
        .unwrap()
        .deletion_seq
        .unwrap();
    assert_eq!(
        block_on(m.storage.restore_tenant(recorded("undo-1"), seq)).unwrap_err(),
        StorageError::DeletionNotCancellable
    );
    let h = setup();
    h.api.ports.storage.schedule_billing_deletion("t_a");
    let token = h.call("POST", "/v1/account/deletion/cancel", &h.owner(), None);
    let console = h.console_call("POST", "/v1/account/deletion/cancel", "usr_owner", None);
    for r in [token, console] {
        assert_eq!(
            (r.status, code(&r).as_str()),
            (409, "deletion_not_cancellable")
        );
    }
    let account = h.call("GET", "/v1/account", &h.owner(), None).json_body();
    assert_eq!(account["deletion"]["reason"], "non_payment");
}

#[test]
fn a_direct_cancel_refuses_a_customer_deletion_held_by_storage() {
    let h = setup();
    let owner = h.owner();
    let storage = &h.api.ports.storage;
    block_on(storage.delete_tenant(recorded("cfm_1"))).unwrap();
    let before = block_on(storage.tenant("t_a")).unwrap();
    let token = h.call("POST", "/v1/account/deletion/cancel", &owner, None);
    let console = h.console_call("POST", "/v1/account/deletion/cancel", "usr_owner", None);
    for r in [token, console] {
        assert_eq!(
            (r.status, code(&r).as_str()),
            (409, "deletion_not_cancellable")
        );
    }
    let after = block_on(storage.tenant("t_a")).unwrap();
    assert_eq!(after.state, before.state);
    assert_eq!(after.deletion_seq, before.deletion_seq);
    assert_eq!(
        after.deletion.unwrap().erase_at,
        before.deletion.unwrap().erase_at
    );
}

#[test]
fn a_stale_undo_retry_never_cancels_a_newer_deletion() {
    let h = setup();
    let owner = h.owner();
    let cancel = || {
        let mut request = h.req("POST", "/v1/account/deletion/cancel", Some(&owner));
        request
            .headers
            .push(("Idempotency-Key".into(), "undo-del-1".into()));
        h.send(request)
    };
    let storage = &h.api.ports.storage;
    block_on(storage.delete_tenant(recorded("del-1"))).unwrap();
    let first_seq = block_on(storage.tenant("t_a"))
        .unwrap()
        .deletion_seq
        .unwrap();
    block_on(storage.restore_tenant(recorded("undo-del-1"), first_seq)).unwrap();
    h.api.ports.env.advance(1_000);
    block_on(storage.delete_tenant(recorded("del-2"))).unwrap();
    let newer = block_on(storage.tenant("t_a")).unwrap();
    assert_ne!(newer.deletion_seq, Some(first_seq));

    let r = cancel();
    let tenant = block_on(storage.tenant("t_a")).unwrap();
    assert_eq!(tenant.deletion_seq, newer.deletion_seq);
    assert_eq!(tenant.state, t::AccountState::Deleting);
    assert_eq!(
        tenant.deletion.unwrap().erase_at,
        newer.deletion.unwrap().erase_at
    );
    assert_eq!(
        (r.status, code(&r).as_str()),
        (409, "deletion_not_cancellable")
    );
}

#[test]
fn a_pending_deletion_can_be_cancelled_without_a_confirmation_record() {
    let h = setup();
    assert_eq!(
        h.call("DELETE", "/v1/account", &h.owner(), None).status,
        202
    );
    assert_eq!(
        h.call("POST", "/v1/account/deletion/cancel", &h.owner(), None)
            .status,
        200
    );
}

#[test]
fn a_rename_is_idempotent_by_state_and_a_widening_by_its_key() {
    let m = memory();
    let s = &m.storage;
    block_on(async {
        let key = s
            .create_key(
                CONSOLE,
                Some("first"),
                &[grant("photos", t::GrantInputAccess::Read)],
            )
            .await
            .unwrap();
        let id = key.id.to_string();
        let events = || m.storage.events_of("t_a").len();
        let before = events();
        let same = s
            .update_key(
                keyed(CONSOLE, "u-1"),
                &id,
                Some("first"),
                Some(&[grant("photos", t::GrantInputAccess::Read)]),
            )
            .await
            .unwrap();
        assert_eq!(same.name.as_ref().map(|n| n.as_str()), Some("first"));
        assert_eq!(events(), before);
        s.update_key(keyed(CONSOLE, "u-2"), &id, Some("second"), None)
            .await
            .unwrap();
        let renamed = s
            .update_key(keyed(CONSOLE, "u-2"), &id, Some("third"), None)
            .await
            .unwrap();
        assert_eq!(renamed.name.as_ref().map(|n| n.as_str()), Some("third"));
        let wide = [grant("photos", t::GrantInputAccess::ReadWrite)];
        let widened = s
            .update_key(keyed(CONSOLE, "u-3"), &id, None, Some(&wide))
            .await
            .unwrap();
        let count = events();
        let replay = s
            .update_key(keyed(CONSOLE, "u-3"), &id, None, Some(&wide))
            .await
            .unwrap();
        assert_eq!(
            serde_json::to_value(&widened).unwrap(),
            serde_json::to_value(&replay).unwrap()
        );
        assert_eq!(events(), count);
        assert_eq!(
            s.update_key(
                keyed(CONSOLE, "u-3"),
                &id,
                None,
                Some(&[grant("backups", t::GrantInputAccess::Read)])
            )
            .await
            .unwrap_err(),
            StorageError::IdempotencyKeyReused
        );
        s.revoke_key(CONSOLE, &id).await.unwrap();
        assert_eq!(
            s.key("t_a", &id).await.unwrap_err(),
            StorageError::KeyNotFound
        );
        assert_eq!(
            s.update_key(CONSOLE, &id, Some("fourth"), None)
                .await
                .unwrap_err(),
            StorageError::KeyNotFound
        );
    });
}

#[test]
fn a_bucket_delete_keeps_no_record_of_its_key() {
    let m = memory();
    let s = &m.storage;
    block_on(async {
        s.delete_bucket(keyed(CONSOLE, "d-1"), "photos")
            .await
            .unwrap();
        assert_eq!(
            s.delete_bucket(keyed(CONSOLE, "d-1"), "photos")
                .await
                .unwrap_err(),
            StorageError::BucketNotFound
        );
        s.delete_bucket(keyed(CONSOLE, "d-1"), "backups")
            .await
            .unwrap();
    });
}

#[test]
fn positions_storage_did_not_make_are_invalid_cursors() {
    let m = memory();
    let s = &m.storage;
    block_on(async {
        assert_eq!(
            s.keys("t_a", Some("KF_NOT_A_KEY"), 10).await.unwrap_err(),
            StorageError::InvalidCursor
        );
        assert_eq!(
            s.usage_days("t_a", None, Some("x"), 10).await.unwrap_err(),
            StorageError::InvalidCursor
        );
        assert_eq!(
            s.objects(ACT, "photos", None, None, Some("zzz"), 10)
                .await
                .unwrap_err(),
            StorageError::InvalidCursor
        );
        assert_eq!(
            s.events("t_a", Some("nope"), 10).await.unwrap_err(),
            StorageError::InvalidCursor
        );
    });
}

#[test]
fn input_storage_would_refuse_is_refused_as_the_clients_mistake() {
    let h = setup();
    let owner = h.owner();
    let r = h.call(
        "POST",
        "/v1/objects/presign",
        &owner,
        Some(json!({ "bucket": "photos", "key": "é".repeat(600), "method": "GET" })),
    );
    assert_eq!((r.status, code(&r).as_str()), (400, "validation_failed"));
    assert_eq!(r.json_body()["errors"][0]["pointer"], "/key");
    assert_eq!(r.json_body()["errors"][0]["code"], "invalid_value");
    let r = h.call(
        "POST",
        "/v1/keys",
        &owner,
        Some(json!({ "name": "a\tb", "grants": [{ "bucket": "photos", "access": "read" }] })),
    );
    assert_eq!((r.status, code(&r).as_str()), (400, "validation_failed"));
}

#[test]
fn presign_lifetime_error_explains_how_to_retry() {
    let h = setup();
    let owner = h.owner();
    let presign = |lifetime: Option<serde_json::Value>| {
        let mut body = json!({ "bucket": "photos", "key": "sample.txt", "method": "GET" });
        if let Some(lifetime) = lifetime {
            body["expires_in_seconds"] = lifetime;
        }
        h.call("POST", "/v1/objects/presign", &owner, Some(body))
    };

    let invalid_fields: Vec<_> = [json!(3600), json!(0), json!(-1), json!(1.5), json!("900")]
        .into_iter()
        .map(|lifetime| {
            let r = presign(Some(lifetime));
            assert_eq!(r.status, 400);
            assert_eq!(code(&r), "validation_failed");
            r.json_body()["errors"][0].clone()
        })
        .collect();
    let expected = json!({
        "pointer": "/expires_in_seconds",
        "code": "invalid_value",
        "detail": "Use a whole number from 1 to 900 seconds, or omit expires_in_seconds to use 900 seconds."
    });
    assert_eq!(invalid_fields, vec![expected; 5]);

    for (lifetime, expires_at) in [
        (Some(json!(1)), "2026-11-19T10:00:01Z"),
        (Some(json!(900)), "2026-11-19T10:15:00Z"),
        (None, "2026-11-19T10:15:00Z"),
    ] {
        let r = presign(lifetime);
        assert_eq!(r.status, 200);
        assert_eq!(r.json_body()["expires_at"], expires_at);
    }
}

#[test]
fn a_workspace_has_at_most_its_bucket_limit() {
    let m = Memory::new(T0);
    m.storage.add_tenant("t_a");
    for i in 0..kofra_api_core::memory::MAX_BUCKETS {
        m.storage.add_bucket("t_a", &format!("b-{i}"), 0, 0);
    }
    assert_eq!(
        block_on(m.storage.create_bucket(ACT, "one-more")).unwrap_err(),
        StorageError::BucketLimitReached
    );
}

#[test]
fn storage_refuses_an_unconfirmed_call_and_changes_nothing() {
    let m = memory();
    let s = &m.storage;
    block_on(async {
        let key = s
            .create_key(
                CONSOLE,
                Some("k"),
                &[grant("photos", t::GrantInputAccess::Read)],
            )
            .await
            .unwrap();
        let id = key.id.to_string();
        s.delete_tenant(recorded("del-1")).await.unwrap();
        let seq = s.tenant("t_a").await.unwrap().deletion_seq.unwrap();
        let events = s.events_of("t_a").len();
        let refused = Err(StorageError::ConfirmationRequired);
        let rw = [grant("photos", t::GrantInputAccess::ReadWrite)];
        let ro = [grant("backups", t::GrantInputAccess::Read)];
        assert_eq!(s.delete_bucket(ACT, "backups").await, refused);
        assert_eq!(s.create_key(ACT, None, &rw).await.map(drop), refused);
        assert_eq!(
            s.update_key(ACT, &id, None, Some(&ro)).await.map(drop),
            refused
        );
        for a in [ACT, CONSOLE] {
            assert_eq!(s.restore_tenant(a, seq).await, refused);
            assert_eq!(s.delete_tenant(a).await.map(drop), refused);
        }
        assert_eq!(s.events_of("t_a").len(), events);
        assert!(
            m.storage
                .bucket_names("t_a")
                .contains(&"backups".to_owned())
        );
        let k = s.key("t_a", &id).await.unwrap();
        assert_eq!(
            serde_json::to_value(&k.grants).unwrap(),
            json!([{ "bucket": "photos", "access": "read" }])
        );
        assert_eq!(s.tenant("t_a").await.unwrap().deletion_seq, Some(seq));
    });
}

#[test]
fn bucket_limited_token_never_sees_renames_or_revokes_empty_grant_keys() {
    let h = setup();
    h.api.ports.storage.add_bucket("t_a", "ephemeral", 0, 0);
    let owner = h.owner();
    let key = h
        .call(
            "POST",
            "/v1/keys",
            &owner,
            Some(json!({
                "name": "ephemeral-only",
                "grants": [{ "bucket": "ephemeral", "access": "read" }]
            })),
        )
        .json_body();
    let id = key["id"].as_str().expect("id").to_owned();
    assert_eq!(
        h.console_call("DELETE", "/v1/buckets/ephemeral", "usr_owner", None)
            .status,
        204
    );
    let (limited, _) = h.token(Tok {
        scopes: &["keys:read", "keys:write"],
        buckets: Some(&["photos"]),
        ..Tok::default()
    });
    let listed = h.call("GET", "/v1/keys", &limited, None).json_body();
    assert!(
        listed["data"]
            .as_array()
            .expect("data")
            .iter()
            .all(|k| k["id"] != id),
        "empty-grant key leaked into bucket-limited listing: {listed}"
    );
    assert_eq!(
        code(&h.call(
            "PATCH",
            &format!("/v1/keys/{id}"),
            &limited,
            Some(json!({ "name": "renamed" })),
        )),
        "key_not_found"
    );
    assert_eq!(
        code(&h.call("POST", &format!("/v1/keys/{id}/rotate"), &limited, None)),
        "key_not_found"
    );
    assert_eq!(
        code(&h.call("DELETE", &format!("/v1/keys/{id}"), &limited, None)),
        "key_not_found"
    );
    let owner_listed = h.call("GET", "/v1/keys", &owner, None).json_body();
    assert!(
        owner_listed["data"]
            .as_array()
            .expect("data")
            .iter()
            .any(|k| k["id"] == id),
        "unrestricted owner still sees the unrevoked empty-grant key"
    );
}

#[test]
fn a_limited_key_cannot_have_its_grants_widened_by_update() {
    let h = setup();
    h.api.ports.storage.add_key(
        "t_a",
        "ASVL0000000000000001".parse().unwrap(),
        &[grant("photos", t::GrantInputAccess::Read)],
    );
    let r = h.console_call(
        "PATCH",
        "/v1/keys/ASVL0000000000000001",
        "usr_owner",
        Some(json!({ "grants": [{ "bucket": "backups", "access": "read_write" }] })),
    );
    assert_eq!((r.status, code(&r).as_str()), (400, "validation_failed"));
    let k = block_on(h.api.ports.storage.key("t_a", "ASVL0000000000000001")).unwrap();
    assert_eq!(k.grants.len(), 1);
}

#[test]
fn cancel_deletion_refuses_when_storage_deletion_is_scheduled_despite_pending_row() {
    let h = setup();
    let owner = h.owner();
    assert_eq!(h.call("DELETE", "/v1/account", &owner, None).status, 202);
    block_on(h.api.ports.storage.delete_tenant(recorded("del-billing"))).unwrap();
    let r = h.call("POST", "/v1/account/deletion/cancel", &owner, None);
    assert_eq!(
        (r.status, code(&r).as_str()),
        (409, "deletion_not_cancellable")
    );
}

#[test]
fn an_erased_smoke_tenant_set_up_again_counts_only_its_new_bytes() {
    let h = setup();
    let storage = &h.api.ports.storage;
    let owner = h.owner();
    storage.smoke_erased.set(Some(1));
    block_on(storage.erase_smoke_tenant("ws_a", Some("t_a"))).expect("erased");
    storage.add_tenant("t_a");
    storage.add_bucket("t_a", "photos", 0, 0);
    storage.add_object("t_a", "photos", "k", 11);
    storage.add_tenant("t_other");
    storage.add_bucket("t_other", "photos", 0, 0);
    storage.add_object("t_other", "photos", "k", 7);
    let used = || {
        let body = h.call("GET", "/v1/usage", &owner, None).json_body();
        (body["stored_bytes"].clone(), body["object_count"].clone())
    };
    let other_used = || {
        let u = block_on(storage.usage("t_other")).expect("other tenant usage");
        (u.stored_bytes, u.object_count)
    };
    assert_eq!(used(), (json!(11), json!(1)), "before the erase");
    assert_eq!(other_used(), (7, 1), "second tenant before the erase");
    block_on(storage.erase_smoke_tenant("ws_a", Some("t_a"))).expect("erased");
    storage.add_tenant("t_a");
    storage.add_bucket("t_a", "photos", 0, 0);
    storage.add_object("t_a", "photos", "k", 4);
    assert_eq!(used(), (json!(4), json!(1)), "after the erase");
    assert_eq!(other_used(), (7, 1), "second tenant survives the erase");
    storage.add_object("t_other", "photos", "k", 9);
    assert_eq!(
        other_used(),
        (9, 1),
        "second tenant keeps its object entry under the same bucket and key"
    );
}
