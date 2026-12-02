//! `POST /operator/v1/fixtures/journey-teardown`: prepares a journey
//! fixture (a `journey-*` smoke fixture that paid in Stripe test mode) for
//! the normal fixture erase. It ends the fixture's test subscriptions and
//! deletes its workspaces' billing records, which the erase refuses to touch.
//! Operator only: the shell routes here only after [`crate::operator::gate`].
//!
//! Refused unless the address is a journey fixture, every member of its
//! workspaces is a journey fixture, and Stripe is in test mode. The answer
//! holds counts only; the audit row names the user ID, never the address.

use std::rc::Rc;

use kofra_api_core::ports::Env as _;
use kofra_store::fixture::{AuditRow, Found};
use kofra_store::operator::{AUDIT_WORKSPACE, Fixture};
use serde::Deserialize;
use serde_json::json;
use worker::{Env, Response, Result};

use crate::{d1::D1Db, env::WorkerEnv};

/// The path of the teardown.
pub const PATH: &str = "/operator/v1/fixtures/journey-teardown";
/// Its audit operation.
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

/// Answers one request to [`PATH`] that passed the operator gate.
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
    let audit = |outcome: &'static str, status: u16| AuditRow {
        id: new_id("aud"),
        workspace_id: AUDIT_WORKSPACE.to_owned(),
        operation: OPERATION,
        request_id: request_id.clone(),
        at_ms: WorkerEnv.now_ms(),
        target: Some(fixture.user_id.clone()),
        outcome,
        status: Some(status),
        code: None,
    };
    if kofra_store::fixture::record(&**db, &audit("pending", 202))
        .await
        .is_err()
    {
        return code(503, "service_unavailable", &request_id);
    }
    match crate::billing::teardown::journey(env, &**db, &workspaces).await {
        Ok(counts) => {
            // As the erase does: no success without its audit row.
            if kofra_store::fixture::record(&**db, &audit("succeeded", 200))
                .await
                .is_err()
            {
                return code(503, "service_unavailable", &request_id);
            }
            reply(200, &counts, &request_id)
        }
        Err(crate::billing::Fault::BadConfig(_)) => {
            if kofra_store::fixture::record(&**db, &audit("refused", 409))
                .await
                .is_err()
            {
                worker::console_error!("operator: journey teardown audit not written");
            }
            code(409, "live_billing", &request_id)
        }
        Err(crate::billing::Fault::Conflict) => {
            if kofra_store::fixture::record(&**db, &audit("refused", 409))
                .await
                .is_err()
            {
                worker::console_error!("operator: journey teardown audit not written");
            }
            code(409, "fixture_changed", &request_id)
        }
        Err(_) => {
            if kofra_store::fixture::record(&**db, &audit("failed", 503))
                .await
                .is_err()
            {
                worker::console_error!("operator: journey teardown audit not written");
            }
            code(503, "service_unavailable", &request_id)
        }
    }
}
