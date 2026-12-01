use std::rc::Rc;

use kofra_api_core::token_canary::{Canary, Probe};
use serde::Deserialize;
use worker::{Env, Fetch, Headers, Request, RequestInit, RequestRedirect};

use crate::{Settings, api, d1::D1Db, storage_plane, with_deadline};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Config {
    workspace: String,
    owner: String,
    run: String,
    until_ms: u64,
}

impl Config {
    fn parse(value: &str) -> Option<Self> {
        let config: Self = serde_json::from_str(value).ok()?;
        let subject = |id: &str, prefix: &str| {
            id.strip_prefix(prefix).is_some_and(|body| {
                body.len() == 26
                    && body
                        .bytes()
                        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
            })
        };
        (subject(&config.workspace, "ws_")
            && subject(&config.owner, "usr_")
            && config.run.len() == 32
            && config
                .run
                .bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()))
        .then_some(config)
    }
}

pub(super) async fn scheduled(env: &Env, db: &Rc<D1Db>, settings: &Settings) {
    if !env
        .var("TOKEN_CANARY_ENABLED")
        .is_ok_and(|v| v.to_string() == "true")
    {
        return;
    }
    let host = match env
        .var("KOFRA_ENV")
        .ok()
        .as_ref()
        .map(ToString::to_string)
        .as_deref()
    {
        Some("production") => "api.kofra.app",
        Some("staging") => "api-staging.kofra.app",
        _ => return,
    };
    if !env
        .var("PUBLIC_API_HOST")
        .is_ok_and(|v| v.to_string() == host)
    {
        return;
    }
    let Some(config) = env
        .secret("TOKEN_CANARY_CONFIG")
        .ok()
        .and_then(|v| Config::parse(&v.to_string()))
    else {
        worker::console_error!("token canary: invalid configuration");
        return;
    };
    let Some(storage) = storage_plane(settings, env) else {
        worker::console_error!("token canary: storage unavailable");
        return;
    };
    let api = api(db, settings, storage, env);
    let canary = Canary {
        workspace: &config.workspace,
        owner: &config.owner,
        run: &config.run,
        until_ms: config.until_ms,
    };
    let result = api
        .token_canary(&canary, async |step, bearer| {
            with_deadline(probe(host, step, bearer))
                .await
                .flatten()
                .unwrap_or(false)
        })
        .await;
    match result {
        Ok(Some(true)) => worker::console_log!("token canary: scoped read 200, revoked bearer 401"),
        Err(_) | Ok(Some(false)) => worker::console_error!("token canary: failed"),
        Ok(None) => (),
    }
}

async fn probe(host: &str, step: Probe, bearer: &str) -> Option<bool> {
    let path = match step {
        Probe::ScopedRead => "/v1/buckets?limit=1",
        Probe::RevokedBearer => "/v1/tokens/verify",
    };
    let headers = Headers::new();
    headers
        .set("Authorization", &format!("Bearer {bearer}"))
        .ok()?;
    headers.set("User-Agent", "Kofra-Release-Health/1.0").ok()?;
    headers.set("Cache-Control", "no-cache").ok()?;
    let mut init = RequestInit::new();
    init.with_headers(headers)
        .with_redirect(RequestRedirect::Manual);
    let request = Request::new_with_init(&format!("https://{host}{path}"), &init).ok()?;
    let mut response = Fetch::Request(request).send().await.ok()?;
    match step {
        Probe::ScopedRead if response.status_code() == 200 => {
            let body = response.json::<serde_json::Value>().await.ok()?;
            Some(
                body.get("data")
                    .and_then(serde_json::Value::as_array)
                    .is_some_and(Vec::is_empty),
            )
        }
        Probe::RevokedBearer if response.status_code() == 401 => Some(
            response.headers().get("WWW-Authenticate").ok()?.as_deref()
                == Some(r#"Bearer realm="kofra", error="invalid_token""#),
        ),
        _ => Some(false),
    }
}
