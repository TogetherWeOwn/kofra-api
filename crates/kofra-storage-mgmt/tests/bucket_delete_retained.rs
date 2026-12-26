//! `DELETE /v1/buckets/{name}` for buckets that hold no objects, answered by
//! the real handler over `MgmtStorage`. All data is synthetic.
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
    ports::{MemberStatus, Ports, WorkspaceState},
    scope::Role,
};
use kofra_api_types as t;
use kofra_storage_mgmt::{Method, MgmtStorage};
use pollster::block_on;
use serde_json::json;

const CONSOLE_KEY: [u8; 32] = [5; 32];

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

fn delete(fake: &Fake, query: &str) -> ApiResponse {
    let memory = Memory::new(NOW);
    memory
        .directory
        .add_workspace("ws_a", Some(TENANT), WorkspaceState::Active);
    memory
        .directory
        .add_member("ws_a", OWNER, Role::Owner, MemberStatus::Active);
    let api = Api::new(
        Plane {
            memory,
            storage: adapter(fake),
        },
        Config {
            s3_endpoint: common::S3.into(),
            console_url: "https://console.kofra.app".into(),
            cursor_key: [7; 32],
            console_key: Some(CONSOLE_KEY),
        },
    );
    let bearer = auth::console_assertion(&CONSOLE_KEY, "ws_a", OWNER, "sess1", NOW / 1000 + 30);
    let mut r = ApiRequest::new("DELETE", "/v1/buckets/spare");
    r.query = query.into();
    r.ingress = Ingress::Console;
    r.client_ip = Some("203.0.113.7".parse().unwrap());
    r.headers
        .push(("Authorization".into(), format!("Bearer {bearer}")));
    block_on(api.handle(r))
}

fn has_spare(fake: &Fake) -> bool {
    let state = fake.state.borrow();
    state.buckets.iter().any(|b| b.name == "spare")
}

#[test]
fn a_dry_run_does_not_promise_to_delete_a_bucket_that_storage_may_keep() {
    for (case, used, status) in [
        ("never used", false, 204),
        ("emptied, or with an unfinished upload", true, 409),
    ] {
        let fake = Fake::new();
        let id = fake.add_bucket("spare");
        if used {
            fake.state.borrow_mut().used.insert(id);
        }

        let dry = delete(&fake, "dry_run=true");
        let plan = dry.json_body();
        assert_eq!(dry.status, 200, "{case}: {plan}");
        serde_json::from_value::<t::Plan>(plan.clone()).expect("fits the contract");
        assert_eq!(
            plan,
            json!({
                "dry_run": true,
                "operation": "buckets.delete",
                "summary": "Deletes the bucket \"spare\" and its grants on 0 access keys, unless the bucket has ever held an object or a multipart upload, finished or not. Storage keeps such a bucket, and this dry run cannot tell if this is one. A deletion cannot be undone.",
                "reversible": false,
                "effects": [{ "resource": "bucket", "id": "spare", "change": "delete" }],
                "totals": { "buckets": 1, "objects": 0, "stored_bytes": 0, "keys": 0 },
            }),
            "{case}"
        );
        assert!(fake.requests().iter().all(|r| r.method == Method::Get));
        assert!(has_spare(&fake), "{case}: the dry run deleted the bucket");

        let real = delete(&fake, "");
        assert_eq!(real.status, status, "{case}");
        assert_eq!(has_spare(&fake), used, "{case}");
        if used {
            assert_eq!(real.json_body()["code"], "bucket_not_empty", "{case}");
        }
    }
}
