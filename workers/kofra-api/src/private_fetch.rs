use worker::{
    Env, Request, Response, Result,
    js_sys::{Function, Promise, Reflect, futures::JsFuture},
    wasm_bindgen::{JsCast, JsValue},
    web_sys,
};

/// Dispatch through the JS entry point so sensitive request data crosses the
/// tracing boundary as an RPC argument instead of an instrumented fetch.
pub(crate) async fn send(env: &Env, request: &Request) -> Result<Response> {
    let send: Function =
        Reflect::get(env, &JsValue::from_str("KOFRA_PRIVATE_FETCH"))?.dyn_into()?;
    let pending: Promise = send
        .call1(&JsValue::UNDEFINED, request.inner().as_ref())?
        .dyn_into()?;
    let response: web_sys::Response = JsFuture::from(pending).await?.dyn_into()?;
    Ok(response.into())
}
