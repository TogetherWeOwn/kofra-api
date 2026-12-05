use kofra_api_core::{
    Api,
    token_canary::{Canary, Probe},
};
use serde::Deserialize;
use worker::{Env, Headers, Request, RequestInit, RequestRedirect};

use crate::{ApiPorts, with_deadline};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Config {
    workspace: String,
    owner: String,
    run: String,
    until_ms: u64,
    deployment: [u8; 32],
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

pub(super) async fn scheduled(
    api: &Api<ApiPorts>,
    env: &Env,
    host: &'static str,
    config: &str,
    smoke_workspace: Option<&str>,
) {
    let Some(config) =
        Config::parse(config).filter(|config| Some(config.workspace.as_str()) == smoke_workspace)
    else {
        worker::console_error!("token canary: invalid configuration");
        return;
    };
    let canary = Canary {
        workspace: &config.workspace,
        owner: &config.owner,
        run: &config.run,
        until_ms: config.until_ms,
        deployment: config.deployment,
    };
    let result = api
        .token_canary(&canary, async |step, bearer| {
            with_deadline(probe(env, host, step, bearer))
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

async fn probe(env: &Env, host: &str, step: Probe, bearer: &str) -> Option<bool> {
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
    let mut response = crate::private_fetch::send(env, &request).await.ok()?;
    match step {
        Probe::ScopedRead if response.status_code() == 200 => {
            let body = response.json::<serde_json::Value>().await.ok()?;
            Some(
                body.get("data")
                    .and_then(serde_json::Value::as_array)
                    .is_some_and(Vec::is_empty),
            )
        }
        Probe::RevokedBearer if response.status_code() == 401 => {
            let challenge = response.headers().get("WWW-Authenticate").ok()?;
            let body = response.json::<serde_json::Value>().await.ok()?;
            Some(
                challenge.as_deref() == Some(r#"Bearer realm="kofra", error="invalid_token""#)
                    && body.get("code").and_then(serde_json::Value::as_str)
                        == Some("unauthenticated"),
            )
        }
        _ => Some(false),
    }
}
