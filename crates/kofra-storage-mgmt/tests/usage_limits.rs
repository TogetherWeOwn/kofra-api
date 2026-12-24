//! `GET /v1/usage` around the storage limit, answered by the real handler over
//! `MemoryStorage` and over `MgmtStorage`. All figures are synthetic.
#![allow(clippy::unwrap_used)]

mod common;

use common::{TestEnv, adapter};
use kofra_api_core::{
    Api, Config, auth,
    http::{Ingress, Request as ApiRequest, Response as ApiResponse},
    memory::{Memory, MemoryAudit, MemoryDirectory, MemoryEnv, MemoryIdempotency, MemoryRate},
    ports::{MemberStatus, Ports, WorkspaceState},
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
struct Plane {
    memory: Memory,
    storage: MgmtStorage<Canned, TestEnv>,
}

impl Ports for Plane {
    type Directory = MemoryDirectory;
    type Idempotency = MemoryIdempotency;
    type Audit = MemoryAudit;
    type Rate = MemoryRate;
    type Storage = MgmtStorage<Canned, TestEnv>;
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
    let api = Api::new(
        ports,
        Config {
            s3_endpoint: common::S3.into(),
            console_url: "https://console.kofra.app".into(),
            cursor_key: [7; 32],
            console_key: Some(CONSOLE_KEY),
        },
    );
    let bearer =
        auth::console_assertion(&CONSOLE_KEY, "ws_a", "usr_owner", "sess1", NOW / 1000 + 30);
    let mut r = ApiRequest::new("GET", "/v1/usage");
    r.ingress = Ingress::Console;
    r.client_ip = Some("203.0.113.7".parse().unwrap());
    r.headers
        .push(("Authorization".into(), format!("Bearer {bearer}")));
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
fn a_plane_answer_without_a_limit_field_reports_no_limit_and_omits_remaining() {
    let mut answer = plane_answer(11, None);
    answer
        .as_object_mut()
        .unwrap()
        .remove("storage_limit_bytes");
    let body = usage_body(&from_plane(answer));
    check_storage("plane, limit field missing", &body, 11, None, None);
}
