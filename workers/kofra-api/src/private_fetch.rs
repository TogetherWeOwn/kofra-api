use worker::{
    Env, Request, Response, Result,
    js_sys::{Promise, futures::JsFuture},
    wasm_bindgen::{JsCast, JsValue},
    web_sys,
};

/// Dispatch through the JS entry point so sensitive request data crosses the
/// tracing boundary as an RPC argument instead of an instrumented fetch.
pub(crate) async fn send(env: &Env, request: &Request) -> Result<Response> {
    Ok(send_raw(env, request).await?.into())
}

/// Return the native response for callers that consume its body in one read.
pub(crate) async fn send_raw(env: &Env, request: &Request) -> Result<web_sys::Response> {
    let send = crate::private_fetch_binding(env)?;
    let pending: Promise = send
        .call1(&JsValue::UNDEFINED, request.inner().as_ref())?
        .dyn_into()?;
    Ok(JsFuture::from(pending).await?.dyn_into()?)
}
