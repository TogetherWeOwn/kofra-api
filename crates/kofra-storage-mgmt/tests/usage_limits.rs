//! `GET /v1/usage` around the storage limit, answered by the real handler over
//! `MemoryStorage` and over `MgmtStorage`. All figures are synthetic.
#![allow(clippy::unwrap_used)]

mod common;

use std::cell::{Cell, RefCell};

use common::{TestEnv, adapter};
use kofra_api_core::{
    Api, Config, auth,
    http::{Ingress, Request as ApiRequest, Response as ApiResponse},
    memory::{Memory, MemoryAudit, MemoryDirectory, MemoryEnv, MemoryIdempotency, MemoryRate},
    ports::{Env, MemberStatus, Ports, StorageError, WorkspaceState},
    scope::Role,
};
use kofra_api_types as t;
use kofra_storage_mgmt::{MgmtStorage, Request, Response, Transport, TransportError};
use pollster::block_on;
use serde_json::{Value, json};

const NOW: u64 = 1_795_082_400_000;
const TENANT: &str = "t_1a2b3c4d5e6f7a8b";
const CONSOLE_KEY: [u8; 32] = [5; 32];

/// A plane that answers this usage for an active tenant.
struct Canned(Value);

impl Transport for Canned {
    async fn send(&self, req: &Request) -> Result<Response, TransportError> {
        let tenant = format!("/v1/tenants/{TENANT}");
        let answer = if req.path == tenant {
            json!({
                "id": TENANT, "state": "active", "access": "full",
                "limits": {
                    "storage_bytes": self.0["storage_limit_bytes"], "upload_24h_bytes": null,
                    "download_allowance_bytes": null, "active_keys": 20
                },
                "suspension": null, "deletion": null, "created_at_ms": NOW
            })
        } else {
            assert_eq!(req.path, format!("{tenant}/usage"));
            self.0.clone()
        };
        Ok(Response {
            status: 200,
            retry_after: None,
            body: serde_json::to_vec(&answer).unwrap(),
        })
    }
}

/// The in-memory ports, with storage answered by the management plane.
struct Plane<T: Transport> {
    memory: Memory,
    storage: MgmtStorage<T, TestEnv>,
}

impl<T: Transport> Ports for Plane<T> {
    type Directory = MemoryDirectory;
    type Idempotency = MemoryIdempotency;
    type Audit = MemoryAudit;
    type Rate = MemoryRate;
    type Storage = MgmtStorage<T, TestEnv>;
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
        .add_member("ws_a", "usr_owner", Role::Owner, MemberStatus::Active);
    m
}

fn get_usage<P: Ports>(ports: P) -> ApiResponse {
    call(&api(ports), "GET", "/v1/usage", None)
}

fn api<P: Ports>(ports: P) -> Api<P> {
    Api::new(
        ports,
        Config {
            s3_endpoint: common::S3.into(),
            console_url: "https://console.kofra.app".into(),
            cursor_key: [7; 32],
            console_key: Some(CONSOLE_KEY),
        },
    )
}

/// Calls the API as the owner. `create` is an idempotency key and a body.
fn call<P: Ports>(
    api: &Api<P>,
    method: &str,
    path: &str,
    create: Option<(&str, Value)>,
) -> ApiResponse {
    let expires = api.ports.env().now_ms() / 1000 + 30;
    let bearer = auth::console_assertion(&CONSOLE_KEY, "ws_a", "usr_owner", "sess1", expires);
    let mut r = ApiRequest::new(method, path);
    r.ingress = Ingress::Console;
    r.client_ip = Some("203.0.113.7".parse().unwrap());
    r.headers
        .push(("Authorization".into(), format!("Bearer {bearer}")));
    if let Some((key, body)) = create {
        r.headers.push(("Idempotency-Key".into(), key.into()));
        r.headers
            .push(("Content-Type".into(), "application/json".into()));
        r.body = serde_json::to_vec(&body).unwrap();
    }
    block_on(api.handle(r))
}

fn from_memory(stored: i64, limit: Option<i64>) -> ApiResponse {
    let m = memory();
    m.storage.add_tenant(TENANT);
    m.storage.add_bucket(TENANT, "backups", stored, 1);
    m.storage.set_storage_limit(TENANT, limit);
    get_usage(m)
}

fn plane_answer(stored: i64, limit: Option<i64>) -> Value {
    json!({
        "as_of_ms": NOW, "stored_bytes": stored, "object_count": 1,
        "storage_limit_bytes": limit, "upload_24h": null, "downloads": null,
        "open_uploads": null
    })
}

fn from_plane(answer: Value) -> ApiResponse {
    get_usage(Plane {
        memory: memory(),
        storage: adapter(Canned(answer)),
    })
}

fn usage_body(r: &ApiResponse) -> Value {
    assert_eq!(r.status, 200);
    let body = r.json_body();
    serde_json::from_value::<t::Usage>(body.clone()).expect("fits the contract");
    body
}

/// Checks the fields that follow from the stored bytes and the limit alone.
/// `over_limit` is left to the caller.
fn check_storage(case: &str, body: &Value, stored: i64, limit: Option<i64>, left: Option<i64>) {
    assert_eq!(body["stored_bytes"], stored, "{case}: stored");
    assert_eq!(
        body.get("storage_limit_bytes"),
        Some(&json!(limit)),
        "{case}: limit"
    );
    assert_eq!(
        body.get("storage_remaining_bytes"),
        left.map(|n| json!(n)).as_ref(),
        "{case}: remaining"
    );
}

#[test]
fn both_backends_report_stored_limit_and_remaining_bytes() {
    for (case, stored, limit, remaining) in [
        ("limit not reported, nothing stored", 0, None, None),
        ("limit not reported, bytes stored", 11, None, None),
        ("zero limit, nothing stored", 0, Some(0), Some(0)),
        ("zero limit, bytes stored", 1, Some(0), Some(0)),
        ("nothing stored", 0, Some(10), Some(10)),
        ("below", 9, Some(10), Some(1)),
        ("equal", 10, Some(10), Some(0)),
        ("above", 11, Some(10), Some(0)),
    ] {
        for (backend, answer) in [
            ("memory", from_memory(stored, limit)),
            ("plane", from_plane(plane_answer(stored, limit))),
        ] {
            check_storage(
                &format!("{backend}, {case}"),
                &usage_body(&answer),
                stored,
                limit,
                remaining,
            );
        }
    }
}

#[test]
fn usage_at_or_below_a_known_limit_is_not_over_it() {
    for (stored, limit) in [(0, 0), (0, 10), (9, 10), (10, 10)] {
        for (backend, answer) in [
            ("memory", from_memory(stored, Some(limit))),
            ("plane", from_plane(plane_answer(stored, Some(limit)))),
        ] {
            assert_eq!(
                usage_body(&answer).get("over_limit"),
                Some(&Value::Null),
                "{backend}: {stored} of {limit}"
            );
        }
    }
}

#[test]
fn stored_bytes_the_plane_did_not_measure_fail_instead_of_reading_as_zero() {
    let mut missing = plane_answer(0, Some(10));
    missing.as_object_mut().unwrap().remove("stored_bytes");
    let mut null = plane_answer(0, Some(10));
    null["stored_bytes"] = Value::Null;
    for answer in [missing, null] {
        let r = from_plane(answer);
        assert_eq!(r.status, 500);
        assert_eq!(r.json_body()["code"], "internal_error");
    }
}

#[test]
fn a_missing_object_count_or_measurement_time_fails_but_zero_is_reported() {
    for (sent, reported, zero) in [
        ("object_count", "object_count", json!(0)),
        ("as_of_ms", "as_of", json!("1970-01-01T00:00:00Z")),
    ] {
        let mut answer = plane_answer(0, Some(10));
        answer[sent] = json!(0);
        let body = usage_body(&from_plane(answer.clone()));
        assert_eq!(body[reported], zero, "{sent} is zero");

        answer.as_object_mut().unwrap().remove(sent);
        let r = from_plane(answer);
        assert_eq!(r.status, 500, "{sent} is missing");
        assert_eq!(r.json_body()["code"], "internal_error", "{sent} is missing");
    }
}

#[test]
fn a_plane_answer_without_a_nullable_field_fails_instead_of_reporting_no_limit() {
    for field in ["storage_limit_bytes", "upload_24h", "downloads"] {
        let mut answer = plane_answer(11, None);
        answer.as_object_mut().unwrap().remove(field);
        let r = from_plane(answer);
        assert_eq!(r.status, 500, "{field} is missing");
        assert_eq!(
            r.json_body()["code"],
            "internal_error",
            "{field} is missing"
        );
    }
}

/// A plane whose usage changes between reads, and that can fail the next one.
struct Live {
    usage: RefCell<Value>,
    fail: Cell<bool>,
}

impl Transport for Live {
    async fn send(&self, req: &Request) -> Result<Response, TransportError> {
        if req.path.ends_with("/usage") && self.fail.take() {
            return Err(TransportError::Unreachable);
        }
        let usage = self.usage.borrow().clone();
        Canned(usage).send(req).await
    }
}

/// Changes the stored bytes and the limit of one API over and over, and checks
/// that each `GET /v1/usage` answers the figures of that moment.
fn check_changes<P: Ports>(
    backend: &str,
    api: &Api<P>,
    clock: &MemoryEnv,
    set: impl Fn(i64, Option<i64>),
    fail_next_read: impl Fn(),
) {
    let read = |case: &str, stored, limit, left| {
        let case = format!("{backend}, {case}");
        let body = usage_body(&call(api, "GET", "/v1/usage", None));
        check_storage(&case, &body, stored, limit, left);
        assert_eq!(body["object_count"], 1, "{case}: objects");
        assert_eq!(
            body["as_of"],
            kofra_api_core::timefmt::format(clock.now_ms()),
            "{case}: as_of"
        );
        if limit.is_some_and(|limit| stored <= limit) {
            assert_eq!(body["over_limit"], Value::Null, "{case}: over_limit");
        }
        let account = call(api, "GET", "/v1/account", None).json_body();
        assert_eq!(
            account["limits"]["storage_bytes"],
            json!(limit),
            "{case}: account limit"
        );
    };
    for (case, stored, limit, left) in [
        ("under", 9, Some(10), Some(1)),
        ("grown to the limit", 10, Some(10), Some(0)),
        ("grown over the limit", 11, Some(10), Some(0)),
        ("over, limit raised", 11, Some(20), Some(9)),
        ("over, limit lowered", 11, Some(5), Some(0)),
        ("shrunk back to the limit", 5, Some(5), Some(0)),
        ("shrunk under the limit", 4, Some(5), Some(1)),
        ("limit removed", 4, None, None),
        ("emptied", 0, Some(5), Some(5)),
    ] {
        set(stored, limit);
        read(case, stored, limit, left);
        read(&format!("{case}, read again"), stored, limit, left);
        clock.advance(1000);
    }
    for (stored, left) in [(9, 1), (10, 0), (11, 0)] {
        set(stored, Some(10));
        fail_next_read();
        let failed = call(api, "GET", "/v1/usage", None);
        assert_eq!(failed.status, 503, "{backend}: failed read");
        read("retried", stored, Some(10), Some(left));
        for turn in 1..=2 {
            clock.advance(32 * 86_400_000);
            set(stored, Some(10));
            read(&format!("{turn} periods on"), stored, Some(10), Some(left));
        }
        set(stored + 1, Some(10));
        read(
            "changed in the new period",
            stored + 1,
            Some(10),
            Some((9 - stored).max(0)),
        );
    }
}

#[test]
fn memory_usage_follows_stored_byte_changes_retries_and_new_periods() {
    const OTHER: &str = "t_other";
    let m = memory();
    for tenant in [TENANT, OTHER] {
        m.storage.add_tenant(tenant);
        m.storage.add_bucket(tenant, "backups", 0, 0);
    }
    m.storage.add_object(OTHER, "backups", "k", 7);
    m.storage.set_storage_limit(OTHER, Some(8));
    let api = api(m);
    let storage = &api.ports.storage;
    check_changes(
        "memory",
        &api,
        &api.ports.env,
        |stored, limit| {
            storage.add_object(TENANT, "backups", "k", stored);
            storage.set_storage_limit(TENANT, limit);
        },
        || {
            // The handler reads the tenant first, then the usage.
            storage.fail_skip.set(1);
            storage
                .fail_next
                .set(Some(StorageError::Unavailable { retry_after: 1 }));
        },
    );
    let other = block_on(kofra_api_core::ports::Storage::usage(storage, OTHER)).unwrap();
    assert_eq!(
        (other.stored_bytes, other.storage_limit_bytes),
        (7, Some(8)),
        "another tenant's figures moved"
    );
}

#[test]
fn plane_usage_follows_stored_byte_changes_retries_and_new_periods() {
    let live = Live {
        usage: RefCell::default(),
        fail: Cell::default(),
    };
    let api = api(Plane {
        memory: memory(),
        storage: adapter(&live),
    });
    let clock = &api.ports.memory.env;
    check_changes(
        "plane",
        &api,
        clock,
        |stored, limit| {
            let mut answer = plane_answer(stored, limit);
            answer["as_of_ms"] = json!(clock.now_ms());
            *live.usage.borrow_mut() = answer;
        },
        || live.fail.set(true),
    );
}

#[test]
fn plane_counters_restart_with_a_period_and_leave_the_storage_figures() {
    let mut answer = plane_answer(9, Some(10));
    for (start, downloaded, uploaded, over, left) in
        [(NOW, 45, 20, 15, 30), (NOW + 32 * 86_400_000, 0, 0, 0, 50)]
    {
        answer["downloads"] =
            json!({ "period_start_ms": start, "allowance_bytes": 30, "used_bytes": downloaded });
        answer["upload_24h"] =
            json!({ "limit_bytes": 50, "used_bytes": uploaded, "resets_at_ms": start + 5000 });
        let body = usage_body(&from_plane(answer.clone()));
        check_storage("plane, counters", &body, 9, Some(10), Some(1));
        let time = kofra_api_core::timefmt::format;
        assert_eq!(
            body["downloads"],
            json!({ "measured": true, "period_start": time(start), "allowance_bytes": 30,
                    "used_bytes": downloaded, "over_bytes": over })
        );
        assert_eq!(
            body["upload_24h"],
            json!({ "measured": true, "resets_at": time(start + 5000), "limit_bytes": 50,
                    "used_bytes": uploaded, "remaining_bytes": left })
        );
    }
}

#[test]
fn a_retried_bucket_create_leaves_the_bytes_stored_since() {
    let m = memory();
    m.storage.add_tenant(TENANT);
    let api = api(m);
    let storage = &api.ports.storage;
    storage.set_storage_limit(TENANT, Some(10));
    let create = || {
        let body = json!({ "name": "backups" });
        call(&api, "POST", "/v1/buckets", Some(("create-1", body)))
    };
    let check = |case: &str, stored, left| {
        let body = usage_body(&call(&api, "GET", "/v1/usage", None));
        check_storage(case, &body, stored, Some(10), Some(left));
    };
    assert_eq!(create().status, 201);
    for (stored, left) in [(9, 1), (10, 0), (11, 0)] {
        storage.add_object(TENANT, "backups", "k", stored);
        assert_eq!(create().status, 201);
        check("answer replayed", stored, left);
        api.ports.idempotency.forget("ws_a", "create-1");
        assert_eq!(create().status, 201);
        check("answer recovered from storage", stored, left);
    }
    api.ports
        .env
        .advance(kofra_api_core::idempotency::TTL_MS + 1);
    assert_eq!(create().status, 409);
    check("key expired", 11, 0);
}
