//! `DELETE /v1/buckets/{name}?dry_run=true` for a workspace whose key list
//! spans storage pages, answered by the real handler over `MemoryStorage` and
//! over `MgmtStorage`. All keys are synthetic.
#![allow(clippy::unwrap_used)]

mod common;

use common::{
    TestEnv, adapter,
    fake::{Fake, NOW, OWNER, TENANT},
};
use kofra_api_core::{
    Api, Config, auth,
    http::{Ingress, Request as ApiRequest, Response as ApiResponse},
    memory::{Memory, MemoryAudit, MemoryDirectory, MemoryEnv, MemoryIdempotency, MemoryRate},
    ports::{MemberStatus, Ports, Storage, WorkspaceState},
    scope::Role,
};
use kofra_api_types as t;
use kofra_storage_mgmt::{Method, MgmtStorage, Response};
use mgmt_types::wire as w;
use pollster::block_on;
use serde_json::{Value, json};

const CONSOLE_KEY: [u8; 32] = [5; 32];
const PAGE: usize = 200;

/// The in-memory ports, with storage answered by the management plane.
struct Plane<'a> {
    memory: Memory,
    storage: MgmtStorage<&'a Fake, TestEnv>,
}

impl<'a> Ports for Plane<'a> {
    type Directory = MemoryDirectory;
    type Idempotency = MemoryIdempotency;
    type Audit = MemoryAudit;
    type Rate = MemoryRate;
    type Storage = MgmtStorage<&'a Fake, TestEnv>;
    type Env = MemoryEnv;

    fn directory(&self) -> &Self::Directory {
        &self.memory.directory
    }
    fn idempotency(&self) -> &Self::Idempotency {
        &self.memory.idempotency
    }
    fn audit(&self) -> &Self::Audit {
        &self.memory.audit
    }
    fn rate(&self) -> &Self::Rate {
        &self.memory.rate
    }
    fn storage(&self) -> &Self::Storage {
        &self.storage
    }
    fn env(&self) -> &Self::Env {
        &self.memory.env
    }
}

fn memory() -> Memory {
    let m = Memory::new(NOW);
    m.directory
        .add_workspace("ws_a", Some(TENANT), WorkspaceState::Active);
    m.directory
        .add_member("ws_a", OWNER, Role::Owner, MemberStatus::Active);
    m
}

fn preview<P: Ports>(ports: P) -> (Api<P>, ApiResponse) {
    let api = Api::new(
        ports,
        Config {
            s3_endpoint: common::S3.into(),
            console_url: "https://console.kofra.app".into(),
            cursor_key: [7; 32],
            console_key: Some(CONSOLE_KEY),
        },
    );
    let bearer = auth::console_assertion(&CONSOLE_KEY, "ws_a", OWNER, "sess1", NOW / 1000 + 30);
    let mut r = ApiRequest::new("DELETE", "/v1/buckets/spare");
    r.query = "dry_run=true".into();
    r.ingress = Ingress::Console;
    r.client_ip = Some("203.0.113.7".parse().unwrap());
    r.headers
        .push(("Authorization".into(), format!("Bearer {bearer}")));
    let answer = block_on(api.handle(r));
    (api, answer)
}

fn key_id(i: usize) -> String {
    format!("KF{i:014}")
}

/// `spare` for the keys in `matches`, `other` for the rest.
fn bucket_of(i: usize, matches: &[usize]) -> &'static str {
    if matches.contains(&i) {
        "spare"
    } else {
        "other"
    }
}

fn plane_key(i: usize, bucket: &str, status: w::KeyStatus, fake: &Fake) -> w::Key {
    w::Key {
        id: key_id(i),
        kind: w::KeyKind::S3,
        name: None,
        status,
        grants: vec![w::Grant {
            bucket_id: fake.bucket_id(bucket),
            bucket_name: Some(bucket.to_owned()),
            access: w::Access::Ro,
        }],
        created_at_ms: NOW + i as u64,
        last_used_at_ms: None,
        seq: 1,
    }
}

fn plane_with(keys: impl Fn(&Fake) -> Vec<w::Key>) -> Fake {
    let fake = Fake::new();
    fake.add_bucket("spare");
    fake.add_bucket("other");
    let keys = keys(&fake);
    fake.state.borrow_mut().keys = keys;
    fake
}

/// Previews over the plane, checks that nothing but reads was sent and that
/// the plane's state is as before, and returns the key pages read.
fn from_plane(fake: &Fake) -> (ApiResponse, usize) {
    let state = || {
        let s = fake.state.borrow();
        json!({ "buckets": s.buckets, "keys": s.keys, "events": s.events })
    };
    let before = state();
    let (_, answer) = preview(Plane {
        memory: memory(),
        storage: adapter(fake),
    });
    assert_eq!(state(), before, "the preview changed the plane");
    let sent = fake.requests();
    assert!(sent.iter().all(|r| r.method == Method::Get), "{sent:?}");
    let pages = sent.iter().filter(|r| r.path.contains("/keys?")).count();
    (answer, pages)
}

fn from_memory(total: usize, matches: &[usize]) -> ApiResponse {
    let m = memory();
    m.storage.add_tenant(TENANT);
    m.storage.add_bucket(TENANT, "spare", 0, 0);
    m.storage.add_bucket(TENANT, "other", 0, 0);
    for i in 0..total {
        let grant: t::GrantInput =
            serde_json::from_value(json!({ "bucket": bucket_of(i, matches), "access": "read" }))
                .unwrap();
        m.storage
            .add_key(TENANT, key_id(i).parse().unwrap(), &[grant]);
    }
    let state = |m: &Memory| {
        let keys = block_on(m.storage.keys(TENANT, None, total + 1)).unwrap();
        assert_eq!(keys.items.len(), total);
        json!({
            "buckets": m.storage.bucket_names(TENANT),
            "keys": keys.items,
            "events": m.storage.events_of(TENANT),
        })
    };
    let before = state(&m);
    let (api, answer) = preview(m);
    assert_eq!(state(&api.ports), before, "the preview changed the storage");
    answer
}

fn check_plan(case: &str, r: &ApiResponse, with_grant: usize) {
    let body = r.json_body();
    assert_eq!(r.status, 200, "{case}: {body}");
    assert_eq!(
        body,
        json!({
            "dry_run": true,
            "operation": "buckets.delete",
            "summary": format!(
                "Deletes the bucket \"spare\" and its grants on {with_grant} access keys, unless the bucket has ever held an object or a multipart upload, finished or not. Storage keeps such a bucket, and this dry run cannot tell if this is one. A deletion cannot be undone."
            ),
            "reversible": false,
            "effects": [{ "resource": "bucket", "id": "spare", "change": "delete" }],
            "totals": { "buckets": 1, "objects": 0, "stored_bytes": 0, "keys": 0 },
        }),
        "{case}"
    );
}

fn check_failed(case: &str, r: &ApiResponse) {
    let body: Value = r.json_body();
    assert_eq!(
        (r.status, body["code"].as_str()),
        (500, Some("internal_error")),
        "{case}: {body}"
    );
}

fn active_keys(total: usize, matches: &[usize]) -> Fake {
    plane_with(|fake| {
        (0..total)
            .map(|i| plane_key(i, bucket_of(i, matches), w::KeyStatus::Active, fake))
            .collect()
    })
}

#[test]
fn the_memory_preview_counts_grants_on_every_page_of_keys() {
    for (total, matches) in [
        (199, vec![0, 198]),
        (200, vec![0, 199]),
        (201, vec![0, 200]),
        (401, vec![0, 200, 400]),
        (1000, vec![0, 999]),
    ] {
        check_plan(
            &format!("{total} keys"),
            &from_memory(total, &matches),
            matches.len(),
        );
    }
}

#[test]
fn the_plane_preview_counts_grants_on_every_page_and_stops_at_the_last() {
    for (total, matches, pages) in [
        (0, vec![], 1),
        (199, vec![0, 198], 1),
        (200, vec![0, 199], 1),
        (201, vec![0, 200], 2),
        (401, vec![0, 200, 400], 3),
        (1000, vec![0, 999], 5),
    ] {
        let (answer, read) = from_plane(&active_keys(total, &matches));
        check_plan(&format!("{total} keys"), &answer, matches.len());
        assert_eq!(read, pages, "{total} keys: pages read");
    }
}

/// The plane lists disabled keys too, so a page can hold no key that `/v1`
/// shows while an active key follows it.
#[test]
fn a_page_of_disabled_keys_does_not_end_the_preview() {
    let fake = plane_with(|fake| {
        (0..=PAGE)
            .map(|i| {
                let status = if i < PAGE {
                    w::KeyStatus::Disabled
                } else {
                    w::KeyStatus::Active
                };
                plane_key(i, "spare", status, fake)
            })
            .collect()
    });
    let (answer, pages) = from_plane(&fake);
    check_plan("200 disabled keys, one active", &answer, 1);
    assert_eq!(pages, 2);
}

#[test]
fn a_key_list_too_long_to_read_fails_instead_of_reporting_a_low_count() {
    check_failed("memory", &from_memory(1001, &[0, 1000]));
    let (answer, pages) = from_plane(&active_keys(1001, &[0, 1000]));
    check_failed("plane", &answer);
    assert_eq!(pages, 5);
}

#[test]
fn a_cursor_that_never_ends_does_not_loop() {
    let fake = active_keys(1, &[0]);
    for _ in 0..20 {
        fake.answer_next_to(
            &format!("limit={PAGE}"),
            Response {
                status: 200,
                retry_after: None,
                body: serde_json::to_vec(&json!({ "items": [], "next": "same" })).unwrap(),
            },
        );
    }
    let (answer, pages) = from_plane(&fake);
    check_failed("repeated cursor", &answer);
    assert_eq!(pages, 5);
}
