use std::rc::Rc;

use kofra_account::{codec, crypto, email, model::InviteRecord};
use kofra_api_core::{ports::Env as _, problem::Problem};
use kofra_store::DbError;
use serde::Deserialize;
use worker::{Env, Request, Response, Result};

use crate::{Plain, config::Settings, d1::D1Db, env::WorkerEnv, respond};

pub const PREFIX: &str = "/operator/v1/";
pub const TOKEN_SETTING: &str = "OPERATOR_TOKEN_SHA256";

const INVITES: &str = "/operator/v1/invites";
const MAX_TOKEN_LEN: usize = 512;
const MINUTE_MS: u64 = 60_000;

pub fn routed(path: &str) -> bool {
    path.starts_with(PREFIX)
}

pub fn token_hash(setting: Option<&str>) -> Option<[u8; 32]> {
    let s = setting?;
    if s.len() != 64 || !s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
        return None;
    }
    let mut out = [0u8; 32];
    for (i, pair) in s.as_bytes().chunks(2).enumerate() {
        let hex = std::str::from_utf8(pair).ok()?;
        out[i] = u8::from_str_radix(hex, 16).ok()?;
    }
    Some(out)
}

pub fn bearer_ok(authorization: Option<&str>, expected: &[u8; 32]) -> bool {
    let Some((scheme, token)) = authorization.and_then(|h| h.trim().split_once(' ')) else {
        return false;
    };
    let token = token.trim();
    scheme.eq_ignore_ascii_case("bearer")
        && !token.is_empty()
        && token.len() <= MAX_TOKEN_LEN
        && crypto::ct_eq(&crypto::sha256(token.as_bytes()), expected)
}

fn new_id(prefix: &str) -> String {
    let mut random = [0_u8; 10];
    WorkerEnv.fill_random(&mut random);
    kofra_api_core::ids::make(prefix, WorkerEnv.now_ms(), random)
}

fn answer(problem: &Problem, request_id: &str) -> Result<Response> {
    let r = crate::refusal(problem, request_id);
    respond(r.status, &r.headers, r.body)
}

pub fn gate(req: &Request, setting: Option<&str>) -> Option<Result<Response>> {
    let request_id = new_id("req");
    let Some(expected) = token_hash(setting) else {
        return Some(answer(&Problem::new("not_found"), &request_id));
    };
    let authorization = req.headers().get("Authorization").ok().flatten();
    if bearer_ok(authorization.as_deref(), &expected) {
        return None;
    }
    let mut refused = Problem::new("unauthenticated");
    if authorization.is_some() {
        refused = refused.invalid_token();
    }
    Some(answer(&refused, &request_id))
}

pub async fn handle(db: &Rc<D1Db>, settings: &Settings, env: &Env, p: Plain) -> Result<Response> {
    let request_id = new_id("req");
    match p.path.as_str() {
        INVITES if p.method == "POST" => mint(db, settings, &p.body, &request_id).await,
        crate::billing::reconcile::PATH if p.method == "POST" => {
            match crate::billing::reconcile::read(&**db, env, &p.body).await {
                Ok(body) => {
                    let mut response = Response::from_json(&body)?;
                    response.headers_mut().set("Cache-Control", "no-store")?;
                    response
                        .headers_mut()
                        .set("Kofra-Request-Id", &request_id)?;
                    Ok(response)
                }
                Err(problem) => answer(&problem, &request_id),
            }
        }
        INVITES | crate::billing::reconcile::PATH => answer(
            &Problem::new("method_not_allowed").header("Allow", "POST"),
            &request_id,
        ),
        _ => answer(&Problem::new("not_found"), &request_id),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct MintBody {
    #[serde(
        default,
        deserialize_with = "kofra_api_types::bounded::deserialize_present"
    )]
    email: Option<String>,
    #[serde(default)]
    smoke: bool,
    #[serde(
        default,
        deserialize_with = "kofra_api_types::bounded::deserialize_present"
    )]
    ttl_minutes: Option<u64>,
}

#[derive(Debug, PartialEq, Eq)]
pub struct MintPlan {
    pub email_key: String,
    pub smoke: bool,
    pub ttl_ms: u64,
}

pub fn plan(
    body: &[u8],
    generated: impl FnOnce() -> String,
) -> std::result::Result<MintPlan, &'static str> {
    const SHAPE: &str = "The body is a JSON object with `email`, `smoke` and `ttl_minutes` only.";
    // An object only: serde would also read a positional array into the
    // struct. Read from the bytes, so a repeated field is refused too.
    if body.trim_ascii_start().first() != Some(&b'{') {
        return Err(SHAPE);
    }
    let b: MintBody = serde_json::from_slice(body).map_err(|_| SHAPE)?;
    let (minutes, default) = if b.smoke {
        (5..=24 * 60, 60)
    } else {
        (60..=30 * 24 * 60, 7 * 24 * 60)
    };
    let ttl = b.ttl_minutes.unwrap_or(default);
    if !minutes.contains(&ttl) {
        return Err(if b.smoke {
            "`ttl_minutes` of a smoke invite is 5 to 1440."
        } else {
            "`ttl_minutes` is 60 to 43200."
        });
    }
    let typed = match (b.email, b.smoke) {
        (Some(e), _) => e,
        (None, true) => generated(),
        (None, false) => return Err("`email` is required."),
    };
    let address = email::parse(&typed).ok_or("`email` is not an address the service accepts.")?;
    match (b.smoke, email::is_fixture(&address.key)) {
        (true, false) => Err("A smoke invite is for an address in the fixture domain."),
        (false, true) => Err("Only a smoke invite is for the fixture domain."),
        _ => Ok(MintPlan {
            email_key: address.key,
            smoke: b.smoke,
            ttl_ms: ttl * MINUTE_MS,
        }),
    }
}

fn invite_id(smoke: bool, now: u64, random: [u8; 10]) -> String {
    let prefix = if smoke {
        email::SMOKE_INVITE_PREFIX
    } else {
        email::CONFIRMING_INVITE_PREFIX
    };
    codec::time_id(prefix.trim_end_matches('_'), now, random)
}

fn fixture_address() -> String {
    let mut random = [0_u8; 8];
    WorkerEnv.fill_random(&mut random);
    let hex: String = random.iter().map(|b| format!("{b:02x}")).collect();
    format!("smoke-{hex}{}{}", '@', email::FIXTURE_DOMAIN)
}

async fn mint(
    db: &Rc<D1Db>,
    settings: &Settings,
    body: &[u8],
    request_id: &str,
) -> Result<Response> {
    let plan = match plan(body, fixture_address) {
        Ok(plan) => plan,
        Err(detail) => {
            return answer(
                &Problem::new("validation_failed").detail(detail),
                request_id,
            );
        }
    };
    let now = WorkerEnv.now_ms();
    let mut random = [0_u8; 32];
    WorkerEnv.fill_random(&mut random);
    let (token, token_hash) = crypto::new_token(random);
    let mut id_random = [0_u8; 10];
    WorkerEnv.fill_random(&mut id_random);
    let invite = InviteRecord {
        id: invite_id(plan.smoke, now, id_random),
        token_hash,
        email_key: plan.email_key,
        created_at: now,
        expires_at: now + plan.ttl_ms,
        used_at: None,
    };
    let audit_id = new_id("aud");
    match kofra_store::operator::mint_invite(&**db, &invite, &audit_id, request_id).await {
        Ok(()) => {}
        Err(DbError::Unavailable) => {
            return answer(
                &Problem::new("service_unavailable").retry_after(5),
                request_id,
            );
        }
        Err(_) => {
            worker::console_error!("operator: invite write failed");
            return answer(&Problem::new("internal_error"), request_id);
        }
    }
    worker::console_log!("operator: invite {} minted smoke={}", invite.id, plan.smoke);
    let body = serde_json::json!({
        "id": invite.id,
        "email": invite.email_key,
        "smoke": plan.smoke,
        "url": format!("{}/signup?invite={token}", settings.console_origin),
        "expires_at_ms": invite.expires_at,
    });
    let headers = [
        ("Content-Type".to_owned(), "application/json".to_owned()),
        ("Cache-Control".to_owned(), "no-store".to_owned()),
        ("Kofra-Request-Id".to_owned(), request_id.to_owned()),
    ];
    respond(201, &headers, body.to_string().into_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(local: &str, domain: &str) -> String {
        format!("{local}{}{domain}", '@')
    }

    #[test]
    fn the_token_hash_setting_is_exactly_64_lowercase_hex() {
        let hex = "ab".repeat(32);
        assert_eq!(token_hash(Some(&hex)), Some([0xab; 32]));
        assert_eq!(token_hash(None), None);
        assert_eq!(token_hash(Some("")), None);
        assert_eq!(token_hash(Some(&"AB".repeat(32))), None);
        assert_eq!(token_hash(Some(&"ab".repeat(31))), None);
        assert_eq!(token_hash(Some(&format!("{hex}0"))), None);
        assert_eq!(token_hash(Some(&"zz".repeat(32))), None);
        assert_eq!(token_hash(Some("off")), None);
    }

    #[test]
    fn only_the_operators_bearer_token_passes() {
        let token = "operator-token-for-tests-only";
        let expected = crypto::sha256(token.as_bytes());
        assert!(bearer_ok(Some(&format!("Bearer {token}")), &expected));
        assert!(bearer_ok(Some(&format!("bearer  {token} ")), &expected));
        for refused in [
            None,
            Some(String::new()),
            Some(token.to_owned()),
            Some("Bearer".to_owned()),
            Some("Bearer ".to_owned()),
            Some(format!("Basic {token}")),
            Some(format!("Bearer {token}x")),
            Some(format!("Bearer {}", &token[1..])),
            Some(format!("Bearer {}", "a".repeat(MAX_TOKEN_LEN + 1))),
        ] {
            assert!(
                !bearer_ok(refused.as_deref(), &expected),
                "{refused:?} must be refused"
            );
        }
        let hex: String = expected.iter().map(|b| format!("{b:02x}")).collect();
        assert!(!bearer_ok(Some(&format!("Bearer {hex}")), &expected));
    }

    #[test]
    fn the_operator_interface_has_its_own_prefix() {
        assert!(routed("/operator/v1/invites"));
        assert!(!routed("/operator/v1"));
        assert!(!routed("/operator/v2/invites"));
        assert!(!routed("/v1/operator/v1/invites"));
    }

    fn named() -> String {
        at("smoke-generated", email::FIXTURE_DOMAIN)
    }

    #[test]
    fn a_smoke_invite_is_for_the_fixture_domain_and_short_lived() {
        let p = plan(br#"{"smoke": true}"#, named).unwrap();
        assert_eq!(
            p,
            MintPlan {
                email_key: named(),
                smoke: true,
                ttl_ms: 60 * MINUTE_MS
            }
        );
        let given = at("Smoke-Release", "Fixtures.Kofra.Invalid");
        let p = plan(
            format!(r#"{{"smoke": true, "email": "{given}", "ttl_minutes": 1440}}"#).as_bytes(),
            named,
        )
        .unwrap();
        assert_eq!(p.email_key, given.to_ascii_lowercase());
        assert_eq!(p.ttl_ms, 1440 * MINUTE_MS);
        for ttl in [0, 4, 1441] {
            let body = format!(r#"{{"smoke": true, "ttl_minutes": {ttl}}}"#);
            assert!(plan(body.as_bytes(), named).is_err(), "{ttl} minutes");
        }
        let real = format!(
            r#"{{"smoke": true, "email": "{}"}}"#,
            at("ada", "example.com")
        );
        assert_eq!(
            plan(real.as_bytes(), named),
            Err("A smoke invite is for an address in the fixture domain.")
        );
        let id = invite_id(true, 1, [1; 10]);
        assert!(id.starts_with(email::SMOKE_INVITE_PREFIX), "{id}");
    }

    #[test]
    fn invite_inputs_reject_null_and_repeated_fields_in_both_modes() {
        for body in [
            r#"{"smoke":true,"email":null}"#,
            r#"{"smoke":true,"ttl_minutes":null}"#,
            r#"{"smoke":true,"email":"one@fixtures.kofra.invalid","email":"two@fixtures.kofra.invalid"}"#,
            r#"{"smoke":true,"ttl_minutes":60,"ttl_minutes":90}"#,
            r#"{"email":null}"#,
            r#"{"email":"ada@example.com","ttl_minutes":null}"#,
            r#"{"email":"ada@example.com","email":"bea@example.com"}"#,
            r#"{"email":"ada@example.com","ttl_minutes":60,"ttl_minutes":90}"#,
        ] {
            assert_eq!(
                plan(body.as_bytes(), || panic!(
                    "invalid body must not generate an address"
                )),
                Err("The body is a JSON object with `email`, `smoke` and `ttl_minutes` only."),
                "{body}"
            );
        }
        let invite = plan(br#"{"email":"ada@example.com","ttl_minutes":60}"#, named).unwrap();
        assert_eq!(invite.ttl_ms, 60 * MINUTE_MS);
    }

    #[test]
    fn a_persons_invite_needs_an_address_outside_the_fixture_domain() {
        let ada = at("Ada", "Example.com");
        let p = plan(format!(r#"{{"email": "{ada}"}}"#).as_bytes(), named).unwrap();
        assert_eq!(
            p,
            MintPlan {
                email_key: ada.to_ascii_lowercase(),
                smoke: false,
                ttl_ms: 7 * 24 * 60 * MINUTE_MS
            }
        );
        assert_eq!(plan(b"{}", named), Err("`email` is required."));
        let id = invite_id(false, 1, [1; 10]);
        assert!(id.starts_with(email::CONFIRMING_INVITE_PREFIX), "{id}");
        let marked = format!(r#"{{"email": "{}"}}"#, named());
        assert_eq!(
            plan(marked.as_bytes(), named),
            Err("Only a smoke invite is for the fixture domain.")
        );
        for ttl in [59, 43_201] {
            let body = format!(r#"{{"email": "{ada}", "ttl_minutes": {ttl}}}"#);
            assert!(plan(body.as_bytes(), named).is_err(), "{ttl} minutes");
        }
        for bad in [
            &b"not json"[..],
            br#"{"email": "nobody"}"#,
            br#"{"smoke": true, "role": "admin"}"#,
            br#"{"smoke": "yes"}"#,
            b"[]",
            br#"["smoke-1@fixtures.kofra.invalid", true, 60]"#,
            br#"[null, true]"#,
            br#"{"smoke": false, "smoke": true}"#,
            br#"{"smoke": true, "ttl_minutes": 5, "ttl_minutes": 1440}"#,
        ] {
            assert!(
                plan(bad, named).is_err(),
                "{:?}",
                String::from_utf8_lossy(bad)
            );
        }
    }
}
