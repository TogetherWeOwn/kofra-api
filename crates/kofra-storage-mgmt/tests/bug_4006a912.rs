use std::{cell::Cell, rc::Rc};

use kofra_api_core::{
    Api, Config, auth,
    http::{Ingress, Request as ApiRequest, Response as ApiResponse},
    memory::{Memory, MemoryAudit, MemoryDirectory, MemoryEnv, MemoryIdempotency, MemoryRate},
    ports::{Env, MemberStatus, Ports, WorkspaceState},
    scope::Role,
};
use pollster::block_on;
use serde_json::{Value, json};

use fake::{Fake, NOW, OWNER, TENANT};
use kofra_storage_mgmt::{
    Method, MgmtStorage, Request, Response, TokenClass, Tokens, Transport, TransportError,
};

#[allow(dead_code)]
mod fake {
    include!("../tests/common/fake.rs");
}

fn class(req: &Request) -> Option<TokenClass> {
    match req.header("Authorization")? {
        "Bearer test-standard-token" => Some(TokenClass::Standard),
        "Bearer test-confirmed-token" => Some(TokenClass::Confirmed),
        _ => None,
    }
}

struct Management {
    fake: Fake,
    omit_name: Cell<bool>,
}

impl Transport for Management {
    async fn send(&self, req: &Request) -> Result<Response, TransportError> {
        let mut response = self.fake.send(req).await?;
        // Change just the wire answer. The bucket and its grant are still live.
        if self.omit_name.get() && req.method == Method::Get && req.path.contains("/keys") {
            let mut answer: Value = serde_json::from_slice(&response.body).expect("key response");
            let key = if answer.get("items").is_some() {
                &mut answer["items"][0]
            } else {
                &mut answer
            };
            let grant = key["grants"][0].as_object_mut().expect("existing grant");
            assert_eq!(grant.remove("bucket_name"), Some(json!("photos")));
            response.body = serde_json::to_vec(&answer).expect("key response");
        }
        Ok(response)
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

struct Plane<'a> {
    memory: Memory,
    storage: MgmtStorage<&'a Management, TestEnv>,
}

impl<'a> Ports for Plane<'a> {
    type Directory = MemoryDirectory;
    type Idempotency = MemoryIdempotency;
    type Audit = MemoryAudit;
    type Rate = MemoryRate;
    type Storage = MgmtStorage<&'a Management, TestEnv>;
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

#[derive(Debug, PartialEq)]
struct Outcome {
    list: (u16, Value),
    update: (u16, Value),
    patches: usize,
    stored: Value,
}

fn add_backups(omit_name: bool) -> Outcome {
    let management = Management {
        fake: Fake::new(),
        omit_name: Cell::new(false),
    };
    let memory = Memory::new(NOW);
    memory
        .directory
        .add_workspace("ws_a", Some(TENANT), WorkspaceState::Active);
    memory
        .directory
        .add_member("ws_a", OWNER, Role::Owner, MemberStatus::Active);
    let config = Config {
        s3_endpoint: "https://s3.kofra.io".into(),
        console_url: "https://console.kofra.app".into(),
        cursor_key: [7; 32],
        console_key: Some([5; 32]),
    };
    let tokens = Tokens::new("test-standard-token", "test-confirmed-token").expect("test tokens");
    let storage = MgmtStorage::new(
        &management,
        TestEnv(memory.env.clone()),
        tokens,
        &config.s3_endpoint,
    );
    let api = Api::new(Plane { memory, storage }, config);
    let bearer = auth::console_assertion(&[5; 32], "ws_a", OWNER, "sess1", NOW / 1000 + 30);
    let call = |method, path: &str, bucket: Option<&str>| {
        let mut req = ApiRequest::new(method, path);
        req.ingress = Ingress::Console;
        req.client_ip = Some("203.0.113.7".parse().expect("test IP"));
        req.headers
            .push(("Authorization".into(), format!("Bearer {bearer}")));
        if let Some(bucket) = bucket {
            req.headers
                .push(("Content-Type".into(), "application/json".into()));
            req.body = json!({"grants": [{"bucket": bucket, "access": "read"}]})
                .to_string()
                .into_bytes();
        }
        block_on(api.handle(req))
    };

    let created = call("POST", "/v1/keys", Some("photos"));
    assert_eq!(created.status, 201);
    let body = created.json_body();
    let id = body["id"].as_str().expect("created key id");
    management.omit_name.set(omit_name);
    let list = call("GET", "/v1/keys", None);
    let update = call("PATCH", &format!("/v1/keys/{id}"), Some("backups"));
    management.omit_name.set(false);
    let readback = call("GET", "/v1/keys", None);
    assert_eq!(readback.status, 200);
    assert_eq!(readback.json_body()["data"][0]["id"], id);
    Outcome {
        list: result(list, "/data/0/grants"),
        update: result(update, "/grants"),
        patches: management
            .fake
            .requests()
            .iter()
            .filter(|r| r.method == Method::Patch)
            .count(),
        stored: readback.json_body()["data"][0]["grants"].clone(),
    }
}

fn result(response: ApiResponse, pointer: &str) -> (u16, Value) {
    let body = response.json_body();
    let value = match response.status {
        200 => body.pointer(pointer).expect("grants"),
        500 => &body["code"],
        status => panic!("unexpected status {status}: {body}"),
    };
    (response.status, value.clone())
}

#[test]
fn adding_backups_keeps_the_existing_photos_grant() {
    let both = json!([{"bucket":"photos","access":"read"}, {"bucket":"backups","access":"read"}]);
    assert_eq!(
        add_backups(false),
        Outcome {
            list: (200, json!([{"bucket":"photos","access":"read"}])),
            update: (200, both.clone()),
            patches: 1,
            stored: both,
        }
    );
}

/// bug 4006a912: A missing bucket name must fail the list and update without changing access.
#[test]
fn missing_bucket_name_must_fail_the_list_and_update_without_changing_access() {
    assert_eq!(
        add_backups(true),
        Outcome {
            list: (500, json!("internal_error")),
            update: (500, json!("internal_error")),
            patches: 0,
            stored: json!([{"bucket":"photos","access":"read"}]),
        },
        "bug 4006a912"
    );
}
