use std::rc::Rc;

use kofra_api_core::ports::Env as _;
use worker::{Response, Result};

use crate::{d1::D1Db, env::WorkerEnv, storage::StoragePlane};

pub const PATH: &str = "/operator/v1/fixtures/erase";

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
