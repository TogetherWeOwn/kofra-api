mod common;

use common::{H, T0, Tok, setup};
use kofra_api_core::{
    audit::{ActorType, AuditFilter, Outcome},
    http::{Request, Response},
    idempotency::LEASE_MS,
    ports::{AuditStore, Directory, PortError, StorageError},
    token_canary::{Canary, Probe},
};

fn canary() -> Canary<'static> {
    Canary {
        workspace: "ws_a",
        owner: "usr_owner",
        run: "00112233445566778899aabbccddeeff",
        until_ms: T0 + 300_000,
        deployment: [1; 32],
    }
}

async fn get(h: &H, bearer: &str, path: &str) -> Response {
    let mut request = Request::new("GET", path);
    request
        .headers
        .push(("Authorization".into(), format!("Bearer {bearer}")));
    h.api.handle(request).await
}

#[test]
fn token_canary_is_read_only_scoped_and_single_use() {
    pollster::block_on(async {
        let h = setup();
        let (unrelated, _) = h.token(Tok::default());
        let settings = canary();
        let run = h
            .api
            .token_canary(&settings, async |step, bearer| match step {
                Probe::ScopedRead => {
                    let response = get(&h, bearer, "/v1/buckets").await;
                    assert_eq!(response.status, 200);
                    let body: serde_json::Value = serde_json::from_slice(&response.body).unwrap();
                    assert_eq!(body["data"], serde_json::json!([]));
                    assert_eq!(get(&h, bearer, "/v1/keys").await.status, 403);
                    true
                }
                Probe::RevokedBearer => get(&h, bearer, "/v1/tokens/verify").await.status == 401,
            })
            .await;
        assert_eq!(run, Ok(Some(true)));
        let reused = Canary {
            deployment: [2; 32],
            ..settings
        };
        for repeated in [settings, reused] {
            let second = h
                .api
                .token_canary(&repeated, async |_, _| panic!("started twice"))
                .await;
            assert_eq!(second, Ok(None));
        }
        assert_eq!(get(&h, &unrelated, "/v1/tokens/verify").await.status, 200);
        let rows = h
            .api
            .ports
            .directory
            .list_tokens("ws_a", None, None, 10)
            .await
            .unwrap();
        assert_eq!(rows.len(), 1);
        let audit = h
            .api
            .ports
            .audit
            .list("ws_a", &AuditFilter::default(), None, 10)
            .await
            .unwrap();
        assert_eq!(audit.len(), 2);
        assert!(
            audit
                .iter()
                .all(|row| row.actor_type == ActorType::Agent && row.outcome == Outcome::Succeeded)
        );
        assert!(
            audit
                .iter()
                .any(|row| row.operation == "tokens.create" && row.status == Some(201))
        );
        assert!(
            audit
                .iter()
                .any(|row| row.operation == "tokens.revoke" && row.status == Some(204))
        );
        assert_eq!(audit[0].target, audit[1].target);
        assert!(audit[0].target.is_some());
    });
}

#[test]
fn token_canary_revokes_after_a_failed_probe() {
    pollster::block_on(async {
        let h = setup();
        let run = h
            .api
            .token_canary(&canary(), async |step, bearer| match step {
                Probe::ScopedRead => false,
                Probe::RevokedBearer => {
                    assert_eq!(get(&h, bearer, "/v1/tokens/verify").await.status, 401);
                    true
                }
            })
            .await;
        assert_eq!(run, Ok(Some(false)));
        let rows = h
            .api
            .ports
            .directory
            .list_tokens("ws_a", None, None, 10)
            .await
            .unwrap();
        assert!(rows.is_empty());
    });
}

#[test]
fn token_canary_never_mints_after_a_crashed_run_or_without_its_intents() {
    pollster::block_on(async {
        let h = setup();
        h.api
            .ports
            .storage
            .fail_next
            .set(Some(StorageError::Upstream));
        assert_eq!(
            h.api
                .token_canary(&canary(), async |_, _| panic!("a crashed run minted"))
                .await,
            Err(PortError::Internal)
        );
        h.api.ports.env.advance(2 * LEASE_MS);
        assert_eq!(
            h.api
                .token_canary(&canary(), async |_, _| panic!("took over a crashed run"))
                .await,
            Ok(None)
        );

        for skip in [0, 1] {
            let h = setup();
            h.api.ports.audit.fail_next.set(Some(PortError::Internal));
            h.api.ports.audit.fail_skip.set(skip);
            assert_eq!(
                h.api
                    .token_canary(&canary(), async |_, _| panic!("minted before its intents"))
                    .await,
                Err(PortError::Internal)
            );
        }
    });
}

#[test]
fn token_canary_refuses_an_expired_window_and_a_non_owner() {
    pollster::block_on(async {
        let h = setup();
        let expired = Canary {
            until_ms: T0,
            ..canary()
        };
        let outsider = Canary {
            owner: "usr_other",
            ..canary()
        };
        assert_eq!(
            h.api
                .token_canary(&expired, async |_, _| panic!("expired"))
                .await,
            Ok(None)
        );
        assert_eq!(
            h.api
                .token_canary(&outsider, async |_, _| panic!("wrong member"))
                .await,
            Err(PortError::Internal)
        );
    });
}
