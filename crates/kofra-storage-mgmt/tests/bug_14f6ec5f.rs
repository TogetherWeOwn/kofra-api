#[path = "../../kofra-api-core/tests/common/mod.rs"]
mod common;

use std::rc::Rc;

use kofra_api_core::{
    Api,
    http::Response as ApiResponse,
    memory::{Memory, MemoryAudit, MemoryDirectory, MemoryEnv, MemoryIdempotency, MemoryRate},
    ports::{Env, Ports, WorkspaceState},
};
use mgmt_types::examples::{EXAMPLES, TENANT};
use serde_json::Value;

use kofra_storage_mgmt::{MgmtStorage, Request, Response, Tokens, Transport, TransportError};

struct Plane {
    omit_next: bool,
}

impl Transport for Plane {
    async fn send(&self, req: &Request) -> Result<Response, TransportError> {
        let example = EXAMPLES
            .iter()
            .find(|e| e.method == req.method.as_str() && e.path == req.path)
            .expect("management request with a wire example");
        let mut body: Value =
            serde_json::from_str(example.answer.expect("GET answer")).expect("valid wire example");
        if example.call == "buckets" && self.omit_next {
            let page = body.as_object_mut().expect("bucket page");
            assert_eq!(page.remove("next"), Some(Value::Null));
        }
        Ok(Response {
            status: example.status,
            retry_after: None,
            body: serde_json::to_vec(&body).expect("JSON answer"),
        })
    }
}

struct TestEnv(Rc<MemoryEnv>);

impl Env for TestEnv {
    fn now_ms(&self) -> u64 {
        self.0.now_ms()
    }
    fn fill_random(&self, buf: &mut [u8]) {
        self.0.fill_random(buf);
    }
}

struct TestPorts {
    memory: Memory,
    storage: MgmtStorage<Plane, TestEnv>,
}

impl Ports for TestPorts {
    type Directory = MemoryDirectory;
    type Idempotency = MemoryIdempotency;
    type Audit = MemoryAudit;
    type Rate = MemoryRate;
    type Storage = MgmtStorage<Plane, TestEnv>;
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

fn list_buckets(omit_next: bool) -> ApiResponse {
    let h = common::setup();
    let request = h.req("GET", "/v1/buckets?limit=100", Some(&h.owner()));
    let memory = h.api.ports;
    memory
        .directory
        .add_workspace("ws_a", Some(TENANT), WorkspaceState::Active);
    let storage = MgmtStorage::new(
        Plane { omit_next },
        TestEnv(Rc::clone(&memory.env)),
        Tokens::new("test-standard-token", "test-confirmed-token").expect("test tokens"),
        &h.api.config.s3_endpoint,
    );
    let api = Api::new(TestPorts { memory, storage }, h.api.config);
    let response = pollster::block_on(api.handle(request));
    common::check_contract("GET", "/v1/buckets", &response);
    response
}

fn assert_last_page(response: &ApiResponse) {
    assert_eq!(response.status, 200);
    let body = response.json_body();
    assert_eq!(body["data"][0]["name"], "photos");
    assert_eq!(body.get("next_cursor"), Some(&Value::Null));
    assert_eq!(response.header("Link"), None);
}

#[test]
fn explicit_null_next_ends_the_bucket_list() {
    assert_last_page(&list_buckets(false));
}

/// bug 14f6ec5f: listing buckets should report an internal error when the plane omits next.
#[test]
fn missing_next_must_return_an_internal_error_when_listing_buckets() {
    let response = list_buckets(true);
    if response.status != 500 {
        // Only a false end of the list should trigger the marked assertion.
        assert_last_page(&response);
    }
    assert_eq!(response.status, 500, "bug 14f6ec5f");
    assert_eq!(common::code(&response), "internal_error");
}
