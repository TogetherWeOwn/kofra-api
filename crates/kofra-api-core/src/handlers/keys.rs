use kofra_api_types as t;
use serde_json::Value;

use super::{Input, open_cursor, page_with, param, plan, to_json};
use crate::{
    auth::Principal,
    confirm,
    pipeline::{AccessKeyListBody, Ctx, Reply, ReplyBody},
    ports::{Ports, Reach, Storage},
    problem::{FieldError, Problem},
};

/// How the storage plane starts the ID of a key that it limits to some
/// paths, operations and an expiry. It shows those limits only when it
/// creates the key, so the ID is the one sign of them on a read.
const LIMITED_KEY_ID: &str = "ASVL";

pub(super) fn grant_problem(mut problem: Problem) -> Problem {
    if problem.code != "validation_failed" {
        return problem;
    }
    for field in &mut problem.errors {
        if !matches!(field.code.as_str(), "invalid_value" | "missing") {
            continue;
        }
        let Some(path) = field.pointer.strip_prefix("/grants/") else {
            if field.pointer == "/grants" {
                field.detail = format!(
                    "Provide an array of {} to {} grants and list each bucket only once.",
                    t::bounded::Grants::MIN,
                    t::bounded::Grants::MAX
                );
            }
            continue;
        };
        let detail = match path.split_once('/').map(|(_, property)| property) {
            None => "Provide an object with a `bucket` and `access`.",
            Some("bucket") => "Use a bucket name from GET /v1/buckets.",
            Some("access") => {
                "Use `read` to list and read objects or `read_write` to also write and delete objects."
            }
            _ => continue,
        };
        field.detail = detail.to_owned();
    }
    problem
}

fn key_param<P: Ports>(ctx: &Ctx<'_, P>) -> Result<String, Problem> {
    let id = param(ctx, "key_id")?;
    t::AccessKeyId::try_from(id.clone()).map_err(|_| {
        Problem::new("validation_failed")
            .detail("The access key ID in the path is not valid.")
            .errors(vec![FieldError::new(
                "#path/key_id",
                "invalid_value",
                "Use an ID from GET /v1/keys.",
            )])
    })?;
    Ok(id)
}

fn check_name(name: Option<&str>) -> Result<(), Problem> {
    if name.is_some_and(|n| n.chars().any(char::is_control)) {
        return Err(Problem::new("validation_failed")
            .detail("The key name holds a control character.")
            .errors(vec![FieldError::new(
                "/name",
                "invalid_value",
                "Use a name without control characters such as tabs or line breaks.",
            )]));
    }
    Ok(())
}

fn key_allowed(p: &Principal, k: &t::AccessKey) -> bool {
    p.buckets.is_none()
        || (!k.grants.is_empty() && k.grants.iter().all(|g| p.bucket_allowed(g.bucket.as_str())))
}

fn check_key(p: &Principal, k: &t::AccessKey) -> Result<(), Problem> {
    if key_allowed(p, k) {
        Ok(())
    } else {
        Err(Problem::new("key_not_found"))
    }
}

pub(super) fn address_rule(p: &Principal) -> Result<(), Problem> {
    if p.allowed_ips.is_some() {
        return Err(Problem::new("ip_not_allowed").detail(
            "A token limited to some addresses cannot create access keys: access keys have no address limit yet.",
        ));
    }
    Ok(())
}

pub(super) async fn list<P: Ports>(ctx: &mut Ctx<'_, P>) -> Result<Reply, Problem> {
    let limit = ctx.query.limit()?;
    let mut after = open_cursor(ctx, "")?;
    let mut data = Vec::new();
    let mut next = None;
    for _ in 0..super::SCAN_PAGES {
        let got = ctx
            .api
            .ports
            .storage()
            .keys(ctx.tenant_id()?, after.as_deref(), limit)
            .await?;
        data.extend(
            got.items
                .into_iter()
                .filter(|key| key_allowed(&ctx.principal, key)),
        );
        next = got.next;
        if !data.is_empty() || next.is_none() {
            break;
        }
        after.clone_from(&next);
    }
    page_with(ctx, "", next, |next_cursor| Reply {
        status: 200,
        body: Some(ReplyBody::AccessKeyList(AccessKeyListBody {
            data,
            next_cursor: next_cursor.map(str::to_owned),
        })),
        ..Reply::default()
    })
}

pub(super) async fn create<P: Ports>(ctx: &mut Ctx<'_, P>) -> Result<Reply, Problem> {
    let Input::KeyCreate(body) = &ctx.input else {
        return Err(Problem::new("internal_error"));
    };
    address_rule(&ctx.principal)?;
    check_name(body.name.as_ref().map(|n| n.as_str()))?;
    for g in body.grants.as_slice() {
        ctx.principal.check_bucket(g.bucket.as_str())?;
    }
    let name = body.name.as_ref().map(|n| n.as_str().to_owned());
    let grants = body.grants.as_slice().to_vec();
    issue(ctx, name.as_deref(), &grants).await
}

pub(super) async fn rotate<P: Ports>(ctx: &mut Ctx<'_, P>) -> Result<Reply, Problem> {
    let id = key_param(ctx)?;
    let source = ctx.api.ports.storage().key(ctx.tenant_id()?, &id).await?;
    check_key(&ctx.principal, &source)?;
    if source.grants.is_empty() {
        return Err(Problem::new("validation_failed")
            .detail("The source key has no grants. Create a key with explicit grants."));
    }
    if source.id.as_str().starts_with(LIMITED_KEY_ID) {
        return Err(Problem::new("validation_failed").detail(
            "The source key has limits on its paths, operations and lifetime that a replacement would not keep. Create a key with explicit grants.",
        ));
    }
    let grants = source
        .grants
        .iter()
        .map(|grant| t::GrantInput {
            bucket: grant.bucket.clone(),
            access: match grant.access {
                t::GrantAccess::Read => t::GrantInputAccess::Read,
                t::GrantAccess::ReadWrite => t::GrantInputAccess::ReadWrite,
            },
        })
        .collect::<Vec<_>>();
    issue(ctx, source.name.as_ref().map(|name| name.as_str()), &grants).await
}

async fn issue<P: Ports>(
    ctx: &mut Ctx<'_, P>,
    name: Option<&str>,
    grants: &[t::GrantInput],
) -> Result<Reply, Problem> {
    ctx.require(confirm::create_key(grants))?;
    if grants
        .iter()
        .any(|grant| grant.access == t::GrantInputAccess::ReadWrite)
    {
        ctx.api
            .ports
            .check_storage_write(&ctx.principal.workspace.id)
            .await?;
    }
    ctx.begin_creation().await?;
    let created = ctx
        .api
        .ports
        .storage()
        .create_key(ctx.acting()?, name, grants)
        .await?;
    let shown = to_json(&created)?;
    let mut replay = shown.clone();
    replay["secret_access_key"] = Value::Null;
    Ok(Reply {
        replay_body: Some(replay),
        created: Some(created.id.to_string()),
        ..Reply::json(201, shown)
    })
}

pub(super) async fn update<P: Ports>(ctx: &mut Ctx<'_, P>) -> Result<Reply, Problem> {
    let id = key_param(ctx)?;
    let Input::KeyUpdate(body) = &ctx.input else {
        return Err(Problem::new("internal_error"));
    };
    check_name(body.name().map(|n| n.as_str()))?;
    if id.starts_with(LIMITED_KEY_ID) && body.grants().is_some() {
        return Err(Problem::new("validation_failed").detail(
            "The key has limits on its paths, operations and lifetime that an update cannot widen. Create a key with explicit grants.",
        ));
    }
    ctx.require(confirm::update_key(body.grants().map(|g| g.as_slice())))?;
    let storage = ctx.api.ports.storage();
    if ctx.principal.buckets.is_some() {
        let current = storage.key(ctx.tenant_id()?, &id).await?;
        check_key(&ctx.principal, &current)?;
    }
    if let Some(grants) = body.grants() {
        for g in grants.as_slice() {
            ctx.principal.check_bucket(g.bucket.as_str())?;
        }
    }
    if body.grants().is_some_and(|grants| {
        grants
            .as_slice()
            .iter()
            .any(|grant| grant.access == t::GrantInputAccess::ReadWrite)
    }) {
        ctx.api
            .ports
            .check_storage_write(&ctx.principal.workspace.id)
            .await?;
    }
    let k = storage
        .update_key(
            ctx.acting()?,
            &id,
            body.name().map(|n| n.as_str()),
            body.grants().map(|g| g.as_slice()),
        )
        .await?;
    Ok(Reply::json(200, to_json(&k)?))
}

pub(super) async fn revoke<P: Ports>(ctx: &mut Ctx<'_, P>) -> Result<Reply, Problem> {
    let id = key_param(ctx)?;
    let storage = ctx.api.ports.storage();
    if ctx.dry_run || ctx.principal.buckets.is_some() {
        let k = storage.key(ctx.tenant_id()?, &id).await?;
        check_key(&ctx.principal, &k)?;
        if !ctx.dry_run {
            storage.revoke_key(ctx.acting()?, &id).await?;
            return Ok(Reply::empty(204));
        }
        let label = k
            .name
            .as_ref()
            .map_or_else(|| id.clone(), |n| n.to_string());
        return Ok(plan(
            "keys.revoke",
            format!(
                "Revokes the access key \"{label}\". Requests signed with it are refused from then on."
            ),
            false,
            vec![("key", id.clone(), "revoke")],
            Reach {
                keys: 1,
                ..Reach::default()
            },
        ));
    }
    storage.revoke_key(ctx.acting()?, &id).await?;
    Ok(Reply::empty(204))
}
