//! Rules of the `verify-usage-totals` catalog that are false today. Each test
//! states the rule and passes only while it fails, so a fix turns the test red:
//! drop `should_panic` then, and mark the rule proven.

mod common;

use common::fake::{Fake, OWNER, TENANT};
use common::*;
use kofra_api_core::ports::Storage;
use kofra_api_types as t;
use pollster::block_on;
use serde_json::json;

/// A17a, issue 235. `regressions.rs` in `kofra-api-core` shows the in-memory
/// storage keeping this rule.
#[test]
#[should_panic(expected = "the retry lost the first answer: KeyNotFound")]
fn a_retried_key_change_answers_its_first_result_after_a_revoke() {
    let grant = |bucket: &str| -> t::GrantInput {
        serde_json::from_value(json!({ "bucket": bucket, "access": "read" })).expect("grant")
    };
    let console = Some(kofra_api_core::confirm::testing::CONSOLE);
    let fake = Fake::new();
    let s = adapter(&fake);
    let key = block_on(s.create_key(
        acting(TENANT, OWNER, None, console),
        Some("k"),
        &[grant("photos")],
    ))
    .expect("key");
    let widen = || {
        let a = acting(TENANT, OWNER, Some("widen"), console);
        block_on(s.update_key(a, key.id.as_str(), None, Some(&[grant("backups")])))
    };
    widen().expect("the first widening");
    block_on(s.revoke_key(acting(TENANT, OWNER, None, console), key.id.as_str())).expect("revoke");
    if let Err(e) = widen() {
        panic!("the retry lost the first answer: {e:?}");
    }
}

/// A17d, issue 235.
#[test]
#[should_panic(expected = "the plane may send a key id the API cannot show")]
fn every_key_id_the_plane_may_send_fits_the_public_contract() {
    for id in ["A", "akia0000000000000001"] {
        assert!(mgmt_types::ids::valid_key_id(id));
        assert!(
            id.parse::<t::AccessKeyId>().is_ok(),
            "the plane may send a key id the API cannot show: {id}"
        );
    }
}

/// P5, issue 235. Even through `MgmtStorage` (`shape::usage`) and the real
/// `GET /v1/usage` handler, `over_limit` is always `null` above the storage
/// limit (`shape.rs` hardcodes `over_limit: None` and `mgmt_types::wire::Usage`
/// carries no `over_limit` or `since` field from the storage plane).
#[test]
#[should_panic(
    expected = "GET /v1/usage over MgmtStorage answered over_limit: null while stored_bytes exceeded storage_limit_bytes"
)]
fn mgmt_usage_sets_over_limit_when_stored_bytes_exceed_the_storage_limit() {
    use kofra_api_core::{
        Api, Config, auth,
        http::{Ingress, Request as ApiRequest},
        memory::{Memory, MemoryAudit, MemoryDirectory, MemoryEnv, MemoryIdempotency, MemoryRate},
        ports::{MemberStatus, Ports, WorkspaceState},
        scope::Role,
    };
    use kofra_storage_mgmt::{MgmtStorage, Request, Response, Transport, TransportError};

    const NOW: u64 = 1_795_082_400_000;
    const CONSOLE_KEY: [u8; 32] = [5; 32];

    struct OverLimitPlane;
    impl Transport for OverLimitPlane {
        async fn send(&self, req: &Request) -> Result<Response, TransportError> {
            let tenant = format!("/v1/tenants/{TENANT}");
            let body = if req.path == tenant {
                json!({
                    "id": TENANT,
                    "state": "active",
                    "access": "full",
                    "limits": {
                        "storage_bytes": 10,
                        "upload_24h_bytes": null,
                        "download_allowance_bytes": null,
                        "active_keys": 20
                    },
                    "suspension": null,
                    "deletion": null,
                    "created_at_ms": NOW
                })
            } else {
                assert_eq!(req.path, format!("{tenant}/usage"));
                json!({
                    "as_of_ms": NOW,
                    "stored_bytes": 11,
                    "object_count": 1,
                    "storage_limit_bytes": 10,
                    "upload_24h": null,
                    "downloads": null,
                    "open_uploads": null
                })
            };
            Ok(Response {
                status: 200,
                retry_after: None,
                body: serde_json::to_vec(&body).expect("json"),
            })
        }
    }

    struct PlanePorts {
        memory: Memory,
        storage: MgmtStorage<OverLimitPlane, TestEnv>,
    }
    impl Ports for PlanePorts {
        type Directory = MemoryDirectory;
        type Idempotency = MemoryIdempotency;
        type Audit = MemoryAudit;
        type Rate = MemoryRate;
        type Storage = MgmtStorage<OverLimitPlane, TestEnv>;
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

    let memory = Memory::new(NOW);
    memory
        .directory
        .add_workspace("ws_a", Some(TENANT), WorkspaceState::Active);
    memory
        .directory
        .add_member("ws_a", "usr_owner", Role::Owner, MemberStatus::Active);
    let api = Api::new(
        PlanePorts {
            memory,
            storage: adapter(OverLimitPlane),
        },
        Config {
            s3_endpoint: S3.into(),
            console_url: "https://console.kofra.app".into(),
            cursor_key: [7; 32],
            console_key: Some(CONSOLE_KEY),
        },
    );
    let bearer =
        auth::console_assertion(&CONSOLE_KEY, "ws_a", "usr_owner", "sess1", NOW / 1000 + 30);
    let mut req = ApiRequest::new("GET", "/v1/usage");
    req.ingress = Ingress::Console;
    req.client_ip = Some("203.0.113.7".parse().expect("ip"));
    req.headers
        .push(("Authorization".into(), format!("Bearer {bearer}")));
    let r = block_on(api.handle(req));
    assert_eq!(r.status, 200);
    let body = r.json_body();
    assert_eq!(body["stored_bytes"], 11);
    assert_eq!(body["storage_limit_bytes"], 10);
    assert_eq!(body["storage_remaining_bytes"], 0);
    assert!(
        body["over_limit"].is_object(),
        "GET /v1/usage over MgmtStorage answered over_limit: null while stored_bytes exceeded storage_limit_bytes"
    );
}
