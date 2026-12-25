use std::rc::Rc;

use kofra_api_core::ports::Env as _;
use kofra_store::fixture::{AuditRow, Found};
use kofra_store::operator::{AUDIT_WORKSPACE, Fixture};
use serde::Deserialize;
use serde_json::json;
use worker::{Env, Response, Result};

use crate::{d1::D1Db, env::WorkerEnv};

pub const PATH: &str = "/operator/v1/fixtures/journey-teardown";
pub const OPERATION: &str = "operator.fixtures.journey_teardown";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Body {
    email: String,
}

fn new_id(prefix: &str) -> String {
    let mut random = [0_u8; 10];
    WorkerEnv.fill_random(&mut random);
    kofra_api_core::ids::make(prefix, WorkerEnv.now_ms(), random)
}

fn reply(status: u16, body: &serde_json::Value, request_id: &str) -> Result<Response> {
    if status >= 500 || status == 409 {
        worker::console_error!("operator: journey teardown answered {status}");
    }
    let mut r = Response::from_json(body)?.with_status(status);
    let h = r.headers_mut();
    h.set("Cache-Control", "no-store")?;
    h.set("Kofra-Request-Id", request_id)?;
    if status == 405 {
        h.set("Allow", "POST")?;
    }
    Ok(r)
}

fn code(status: u16, code: &str, request_id: &str) -> Result<Response> {
    reply(status, &json!({ "error": code }), request_id)
}

pub async fn handle(env: &Env, db: &Rc<D1Db>, method: &str, body: &[u8]) -> Result<Response> {
    let request_id = new_id("req");
    if method != "POST" {
        return code(405, "method_not_allowed", &request_id);
    }
    let Ok(Body { email }) = serde_json::from_slice::<Body>(body) else {
        return code(400, "invalid_request", &request_id);
    };
    let Some(address) = kofra_account::email::parse(&email) else {
        return code(400, "invalid_request", &request_id);
    };
    if !kofra_account::email::is_journey(&address.key) {
        return code(400, "not_a_journey_fixture", &request_id);
    }
    let fixture = match kofra_store::fixture::find(&**db, &address.key).await {
        Ok(Found::Fixture(f)) => f,
        Ok(Found::Missing) => {
            return reply(
                200,
                &json!({ "subscriptions_ended": 0, "billing_rows_deleted": 0 }),
                &request_id,
            );
        }
        Ok(Found::NotFixture) => return code(400, "not_a_journey_fixture", &request_id),
        Ok(Found::Shared | Found::TooLarge) => {
            return code(409, "fixture_not_erasable", &request_id);
        }
        Err(_) => return code(503, "service_unavailable", &request_id),
    };
    if !fixture.billing {
        return reply(
            200,
            &json!({ "subscriptions_ended": 0, "billing_rows_deleted": 0 }),
            &request_id,
        );
    }
    let mut workspaces = Vec::with_capacity(fixture.workspaces.len());
    for w in &fixture.workspaces {
        match kofra_store::operator::fixture_kind(&**db, &w.id).await {
            Ok(Fixture::Journey) => workspaces.push(w.id.clone()),
            Ok(_) => return code(409, "fixture_not_erasable", &request_id),
            Err(_) => return code(503, "service_unavailable", &request_id),
        }
    }
    let audit_id = new_id("aud");
    let pending = AuditRow {
        id: audit_id.clone(),
        workspace_id: AUDIT_WORKSPACE.to_owned(),
        operation: OPERATION,
        request_id: request_id.clone(),
        at_ms: WorkerEnv.now_ms(),
        target: Some(fixture.user_id.clone()),
        outcome: "pending",
        status: Some(202),
        code: None,
    };
    if kofra_store::fixture::record(&**db, &pending).await.is_err() {
        return code(503, "service_unavailable", &request_id);
    }
    match crate::billing::teardown::journey(env, &**db, &workspaces).await {
        Ok(counts) => {
            if kofra_store::fixture::finish_audit(&**db, &audit_id, "succeeded", 200, None)
                .await
                .is_err()
            {
                return code(503, "service_unavailable", &request_id);
            }
            reply(200, &counts, &request_id)
        }
        Err(crate::billing::Fault::BadConfig(_)) => {
            if kofra_store::fixture::finish_audit(
                &**db,
                &audit_id,
                "refused",
                409,
                Some("live_billing"),
            )
            .await
            .is_err()
            {
                worker::console_error!("operator: journey teardown audit not written");
            }
            code(409, "live_billing", &request_id)
        }
        Err(crate::billing::Fault::Conflict) => {
            if kofra_store::fixture::finish_audit(
                &**db,
                &audit_id,
                "refused",
                409,
                Some("fixture_changed"),
            )
            .await
            .is_err()
            {
                worker::console_error!("operator: journey teardown audit not written");
            }
            code(409, "fixture_changed", &request_id)
        }
        Err(_) => {
            if kofra_store::fixture::finish_audit(
                &**db,
                &audit_id,
                "failed",
                503,
                Some("service_unavailable"),
            )
            .await
            .is_err()
            {
                worker::console_error!("operator: journey teardown audit not written");
            }
            code(503, "service_unavailable", &request_id)
        }
    }
}
