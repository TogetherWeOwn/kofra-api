use serde_json::{Value, json};

use super::{Input, open_cursor, page_with, param, plan};
use crate::{
    cidr::IpRange,
    cursor::{parse_time_position, time_position},
    ids,
    pipeline::{Ctx, Reply, ReplyBody},
    ports::{Directory, Env, InsertToken, Ports, Reach, RollToken, TokenRecord},
    problem::{FieldError, Problem},
    scope::{Scope, ScopeSet},
    timefmt::{self, DAY_MS},
    token,
};

pub fn to_json(t: &TokenRecord) -> Value {
    json!({
        "id": t.id,
        "name": t.name,
        "scopes": t.scopes.names(),
        "buckets": t.buckets,
        "allowed_ips": t.allowed_ips.as_ref().map(|l| l.iter().map(ToString::to_string).collect::<Vec<_>>()),
        "agent": t.agent,
        "created_by": t.user_id,
        "created_at": timefmt::format(t.created_at_ms),
        "expires_at": timefmt::format(t.expires_at_ms),
        "last_used_at": t.last_used_at_ms.map(timefmt::format),
    })
}

fn invalid(pointer: &str, detail: &str) -> Problem {
    Problem::new("validation_failed")
        .detail("The request has 1 invalid field(s).")
        .errors(vec![FieldError::new(pointer, "invalid_value", detail)])
}

pub(super) fn verify<P: Ports>(ctx: &Ctx<'_, P>) -> Result<Reply, Problem> {
    let p = &ctx.principal;
    let (Some(id), Some(expiry)) = (p.token_id(), p.expires_at_ms) else {
        return Err(Problem::new("unauthenticated").detail(
            "This operation checks an API token. Send one: `Authorization: Bearer <token>`.",
        ));
    };
    Ok(Reply::json(
        200,
        json!({
            "id": id,
            "workspace_id": p.workspace.id,
            "scopes": p.effective().names(),
            "buckets": p.buckets,
            "allowed_ips": p.allowed_ips.as_ref().map(|list| list.iter().map(ToString::to_string).collect::<Vec<_>>()),
            "agent": p.is_agent(),
            "expires_at": timefmt::format(expiry),
        }),
    ))
}

fn buckets_covered(p: &crate::auth::Principal, t: &TokenRecord) -> bool {
    p.buckets.is_none()
        || t.buckets
            .as_ref()
            .is_some_and(|list| list.iter().all(|b| p.bucket_allowed(b)))
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct TokenListBody {
    data: Vec<ListedToken>,
    next_cursor: Option<String>,
}

#[derive(Debug, Clone, serde::Serialize)]
struct ListedToken {
    agent: bool,
    allowed_ips: Option<Vec<String>>,
    buckets: Option<Vec<String>>,
    created_at: String,
    created_by: String,
    expires_at: String,
    id: String,
    last_used_at: Option<String>,
    name: String,
    scopes: Vec<Scope>,
}

impl From<TokenRecord> for ListedToken {
    fn from(t: TokenRecord) -> Self {
        Self {
            agent: t.agent,
            allowed_ips: t
                .allowed_ips
                .map(|ranges| ranges.iter().map(ToString::to_string).collect()),
            buckets: t.buckets,
            created_at: timefmt::format(t.created_at_ms),
            created_by: t.user_id,
            expires_at: timefmt::format(t.expires_at_ms),
            id: t.id,
            last_used_at: t.last_used_at_ms.map(timefmt::format),
            name: t.name,
            scopes: t.scopes.to_vec(),
        }
    }
}

pub(super) async fn list<P: Ports>(ctx: &mut Ctx<'_, P>) -> Result<Reply, Problem> {
    let limit = ctx.query.limit()?;
    let mut after = match open_cursor(ctx, "")? {
        Some(pos) => Some(parse_time_position(&pos).ok_or_else(|| Problem::new("invalid_cursor"))?),
        None => None,
    };
    let p = &ctx.principal;
    let only = (!p.role.manages_credentials()).then_some(p.user_id.as_str());
    let mut data = Vec::new();
    let mut next = None;
    for _ in 0..super::SCAN_PAGES {
        let mut rows = ctx
            .api
            .ports
            .directory()
            .list_tokens(&p.workspace.id, only, after.as_ref(), limit + 1)
            .await?;
        next = if rows.len() > limit {
            rows.truncate(limit);
            rows.last().map(|t| (t.created_at_ms, t.id.clone()))
        } else {
            None
        };
        data.extend(
            rows.into_iter()
                .filter(|t| buckets_covered(p, t))
                .map(ListedToken::from),
        );
        if !data.is_empty() || next.is_none() {
            break;
        }
        after.clone_from(&next);
    }
    let next = next.map(|(ms, id)| time_position(ms, &id));
    page_with(ctx, "", next, |next_cursor| Reply {
        status: 200,
        body: Some(ReplyBody::TokenList(TokenListBody {
            data,
            next_cursor: next_cursor.map(str::to_owned),
        })),
        ..Reply::default()
    })
}

pub(super) async fn create<P: Ports>(ctx: &mut Ctx<'_, P>) -> Result<Reply, Problem> {
    let Input::TokenCreate(body) = &ctx.input else {
        return Err(Problem::new("internal_error"));
    };
    // The contract's `TokenName` pattern refuses a leading NUL: SQLite's
    // length() stops at the first NUL, so the table's CHECK (1 to 64) never
    // stored such a name. Checked here as well, so the rule holds whatever
    // validates the body first. A NUL later in the name stays accepted.
    if body.name.to_string().starts_with('\0') {
        return Err(invalid(
            "/name",
            "A name cannot start with a NUL character.",
        ));
    }
    let p = &ctx.principal;

    let requested = ScopeSet::of(body.scopes.as_slice());
    for scope in requested.to_vec() {
        let name = scope.to_string();
        if !p.granted.has(scope) {
            return Err(Problem::new("insufficient_scope").detail(format!(
                "The new token asks for the scope \"{name}\", which this credential does not hold."
            )));
        }
        if !p.role.scopes().has(scope) {
            return Err(Problem::new("role_forbidden").detail(format!(
                "The role \"{}\" does not allow \"{name}\".",
                p.role.as_str()
            )));
        }
    }
    if (body.buckets.is_some() || p.buckets.is_some())
        && let Some(s) = crate::auth::BUCKET_LIMITED_NEVER
            .iter()
            .find(|s| requested.has(**s))
    {
        return Err(invalid(
            "/scopes",
            &format!("A token limited to some buckets cannot hold {s}."),
        ));
    }
    if body.agent && requested.has(Scope::TokensWrite) {
        return Err(invalid(
            "/scopes",
            "A token marked agent cannot hold tokens:write.",
        ));
    }

    let buckets: Option<Vec<String>> = body
        .buckets
        .as_ref()
        .map(|b| b.as_slice().iter().map(|n| n.as_str().to_owned()).collect());
    if p.buckets.is_some() {
        match &buckets {
            None => {
                return Err(Problem::new("bucket_not_allowed").detail(
                    "This token is limited to some buckets; list them in `buckets` for the new token.",
                ));
            }
            Some(list) => {
                for b in list {
                    p.check_bucket(b)?;
                }
            }
        }
    }

    let allowed_ips = match &body.allowed_ips {
        None => None,
        Some(list) => {
            let mut out = Vec::new();
            for (i, raw) in list.as_slice().iter().enumerate() {
                let range = IpRange::parse(raw.as_str()).ok_or_else(|| {
                    invalid(
                        &format!("/allowed_ips/{i}"),
                        "Use an address or a CIDR block with the host bits zero, such as 203.0.113.0/24.",
                    )
                })?;
                if out.contains(&range) {
                    return Err(invalid(
                        &format!("/allowed_ips/{i}"),
                        "This entry is listed twice.",
                    ));
                }
                out.push(range);
            }
            Some(out)
        }
    };
    if let Some(outer) = &p.allowed_ips {
        let Some(inner) = &allowed_ips else {
            return Err(Problem::new("ip_not_allowed").detail(
                "This token is limited to some addresses; list them in `allowed_ips` for the new token.",
            ));
        };
        if let Some(r) = inner.iter().find(|r| !outer.iter().any(|o| r.within(*o))) {
            return Err(Problem::new("ip_not_allowed").detail(format!(
                "The new token's range {r} is wider than this token's addresses."
            )));
        }
    }

    let wanted = body.expires_in_days.map(|d| u64::from(d.get()));
    let mut expires_at_ms = ctx.now_ms + wanted.unwrap_or(90) * DAY_MS;
    if let Some(limit) = p.expires_at_ms
        && expires_at_ms > limit
    {
        if wanted.is_some() {
            return Err(invalid(
                "/expires_in_days",
                &format!(
                    "The new token cannot outlive this token, which expires at {}.",
                    timefmt::format(limit)
                ),
            ));
        }
        expires_at_ms = limit;
    }

    let name = body.name.to_string();
    let agent = body.agent;
    if let Some(reply) = recover_token_idempotency(ctx).await? {
        return Ok(reply);
    }
    ctx.begin_creation().await?;
    let p = &ctx.principal;
    let mut r = [0u8; 10];
    ctx.api.ports.env().fill_random(&mut r);
    let body_id = ids::body(ctx.now_ms, r);
    let secret = token::mint(&body_id, |buf| ctx.api.ports.env().fill_random(buf));
    let record = TokenRecord {
        id: format!("tok_{body_id}"),
        workspace_id: p.workspace.id.clone(),
        user_id: p.user_id.clone(),
        name,
        secret_hash: token::hash(&secret),
        scopes: requested,
        buckets,
        allowed_ips,
        agent,
        created_at_ms: ctx.now_ms,
        expires_at_ms,
        last_used_at_ms: None,
        revoked_at_ms: None,
        idempotency_key: ctx.idempotency_key.clone(),
        idempotency_fingerprint: ctx.idempotency_fingerprint,
    };
    match ctx.api.ports.directory().insert_token(&record).await? {
        InsertToken::Created => Ok(reveal(&record, secret)),
        InsertToken::Replayed(existing) => Ok(replay_existing(*existing)),
        InsertToken::KeyReused => Err(Problem::new("idempotency_key_reused")),
    }
}

fn replay_existing(existing: TokenRecord) -> Reply {
    let mut shown = to_json(&existing);
    shown["token"] = Value::Null;
    Reply {
        replay_body: Some(shown.clone()),
        created: Some(existing.id),
        ..Reply::json(201, shown)
    }
}

async fn recover_token_idempotency<P: Ports>(ctx: &Ctx<'_, P>) -> Result<Option<Reply>, Problem> {
    let Some(key) = ctx.idempotency_key.as_deref() else {
        return Ok(None);
    };
    let Some(existing) = ctx
        .api
        .ports
        .directory()
        .token_by_idempotency(&ctx.principal.workspace.id, key, ctx.now_ms)
        .await?
    else {
        return Ok(None);
    };
    if existing.user_id == ctx.principal.user_id
        && existing.idempotency_fingerprint == ctx.idempotency_fingerprint
    {
        Ok(Some(replay_existing(existing)))
    } else {
        Err(Problem::new("idempotency_key_reused"))
    }
}

fn reveal(record: &TokenRecord, secret: String) -> Reply {
    let mut shown = to_json(record);
    let mut replay = shown.clone();
    shown["token"] = Value::String(secret);
    replay["token"] = Value::Null;
    Reply {
        replay_body: Some(replay),
        created: Some(record.id.clone()),
        ..Reply::json(201, shown)
    }
}

pub(super) async fn roll<P: Ports>(ctx: &mut Ctx<'_, P>) -> Result<Reply, Problem> {
    let id = param(ctx, "token_id")?;
    let not_found = || Problem::new("token_not_found");
    let Some(mut target) = ctx.api.ports.directory().token(&id).await? else {
        return Err(not_found());
    };
    let p = &ctx.principal;
    if target.workspace_id != p.workspace.id || target.user_id != p.user_id {
        return Err(not_found());
    }
    if let Some(reply) = recover_token_idempotency(ctx).await? {
        return Ok(reply);
    }
    let p = &ctx.principal;
    if target.revoked_at_ms.is_some()
        || target.expires_at_ms <= ctx.now_ms
        || !buckets_covered(p, &target)
    {
        return Err(not_found());
    }
    if !target.scopes.is_subset(p.effective()) {
        return Err(Problem::new("insufficient_scope")
            .detail("The caller must hold all the scopes of the token being rolled."));
    }
    if let Some(outer) = &p.allowed_ips
        && !target.allowed_ips.as_ref().is_some_and(|inner| {
            inner
                .iter()
                .all(|range| outer.iter().any(|o| range.within(*o)))
        })
    {
        return Err(Problem::new("ip_not_allowed")
            .detail("The replacement would accept addresses outside the caller's address limit."));
    }
    if p.expires_at_ms
        .is_some_and(|limit| target.expires_at_ms > limit)
    {
        return Err(Problem::new("validation_failed")
            .detail("The replacement would outlive the caller's token."));
    }
    ctx.begin_creation().await?;
    let mut random = [0; 10];
    ctx.api.ports.env().fill_random(&mut random);
    let body_id = ids::body(ctx.now_ms, random);
    let new_id = format!("tok_{body_id}");
    let secret = token::mint(&body_id, |buf| ctx.api.ports.env().fill_random(buf));
    let idempotency = ctx
        .idempotency_key
        .as_deref()
        .zip(ctx.idempotency_fingerprint.as_ref());
    match ctx
        .api
        .ports
        .directory()
        .roll_token(
            &ctx.principal.workspace.id,
            &id,
            &new_id,
            &token::hash(&secret),
            ctx.now_ms,
            idempotency,
        )
        .await?
    {
        RollToken::Rolled => {
            target.id = new_id;
            target.created_at_ms = ctx.now_ms;
            target.last_used_at_ms = None;
            Ok(reveal(&target, secret))
        }
        RollToken::Replayed(existing) => Ok(replay_existing(*existing)),
        RollToken::KeyReused => Err(Problem::new("idempotency_key_reused")),
        RollToken::NotFound => Err(not_found()),
    }
}

pub(super) async fn revoke<P: Ports>(ctx: &mut Ctx<'_, P>) -> Result<Reply, Problem> {
    let id = param(ctx, "token_id")?;
    if kofra_api_types::TokenId::try_from(id.clone()).is_err() {
        return Err(Problem::new("validation_failed")
            .detail("The token ID is not valid.")
            .errors(vec![FieldError::new(
                "#path/token_id",
                "invalid_value",
                "Use an ID from GET /v1/tokens.",
            )]));
    }
    let p = &ctx.principal;
    let not_found =
        || Problem::new("token_not_found").detail(format!("No API token \"{id}\" exists."));
    let dir = ctx.api.ports.directory();
    let Some(t) = dir.token(&id).await? else {
        return Err(not_found());
    };
    if t.workspace_id != p.workspace.id
        || t.revoked_at_ms.is_some()
        || (!p.role.manages_credentials() && t.user_id != p.user_id)
        || !buckets_covered(p, &t)
    {
        return Err(not_found());
    }
    if ctx.dry_run {
        return Ok(plan(
            "tokens.revoke",
            format!(
                "Revokes the API token \"{}\". Requests made with it are refused from then on.",
                t.name
            ),
            false,
            vec![("token", t.id.clone(), "revoke")],
            Reach::default(),
        ));
    }
    if !dir.revoke_token(&p.workspace.id, &id, ctx.now_ms).await? {
        return Err(not_found());
    }
    Ok(Reply::empty(204))
}
