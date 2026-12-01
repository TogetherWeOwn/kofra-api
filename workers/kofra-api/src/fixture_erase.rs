//! `POST /operator/v1/fixtures/erase`: erases one release smoke fixture, a
//! test account in [`kofra_account::email::FIXTURE_DOMAIN`], right after the
//! release check that used it. Operator only: the shell routes here only
//! after [`crate::operator::gate`]. This is not customer deletion. Any other
//! address is refused before anything is read, and a customer's deletion
//! stays a request (`account.delete`). The steps and answers are
//! [`kofra_store::fixture::run`]'s.

use std::rc::Rc;

use kofra_api_core::ports::Env as _;
use worker::{Response, Result};

use crate::{d1::D1Db, env::WorkerEnv, storage::StoragePlane};

/// The path of the erase.
pub const PATH: &str = "/operator/v1/fixtures/erase";

/// Answers one request to [`PATH`] that passed the operator gate.
/// `storage` is the management plane; `None` with the stub, which refuses
/// the erase of a fixture with a tenant.
pub async fn handle(
    db: &Rc<D1Db>,
    storage: Option<&StoragePlane>,
    method: &str,
    body: &[u8],
) -> Result<Response> {
    let mut random = [0_u8; 10];
    WorkerEnv.fill_random(&mut random);
    let request_id = kofra_api_core::ids::make("req", WorkerEnv.now_ms(), random);
    let reply = if method == "POST" {
        kofra_store::fixture::run(&**db, storage, &WorkerEnv, &request_id, body).await
    } else {
        kofra_store::fixture::Reply {
            status: 405,
            body: serde_json::json!({ "error": "method_not_allowed" }),
        }
    };
    if reply.status >= 500 || reply.status == 409 {
        // The status only: never an address or an ID.
        worker::console_error!("operator: fixture erase answered {}", reply.status);
    }
    let mut r = Response::from_json(&reply.body)?.with_status(reply.status);
    let h = r.headers_mut();
    h.set("Cache-Control", "no-store")?;
    h.set("Kofra-Request-Id", &request_id)?;
    if reply.status == 405 {
        h.set("Allow", "POST")?;
    }
    Ok(r)
}
