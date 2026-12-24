use kofra_api_types as t;

use super::{Input, open_cursor, page_with, param, plan, to_json};
use crate::{
    confirm,
    pipeline::{BucketListBody, Ctx, Reply, ReplyBody},
    ports::{Ports, Reach, Storage, StorageError},
    problem::{FieldError, Problem},
};

pub(super) fn bucket_param<P: Ports>(ctx: &Ctx<'_, P>) -> Result<String, Problem> {
    let name = param(ctx, "bucket")?;
    t::BucketName::try_from(name.clone()).map_err(|_| {
        Problem::new("validation_failed")
            .detail("The bucket name in the path is not valid.")
            .errors(vec![FieldError::new(
                "#path/bucket",
                "invalid_value",
                "Use 3 to 63 lowercase letters, digits or hyphens.",
            )])
    })?;
    ctx.principal.check_bucket(&name)?;
    Ok(name)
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
            .buckets(ctx.tenant_id()?, after.as_deref(), limit)
            .await?;
        data.extend(
            got.items
                .into_iter()
                .filter(|bucket| ctx.principal.bucket_allowed(bucket.name.as_str())),
        );
        next = got.next;
        if !data.is_empty() || next.is_none() {
            break;
        }
        after.clone_from(&next);
    }
    page_with(ctx, "", next, |next_cursor| Reply {
        status: 200,
        body: Some(ReplyBody::BucketList(BucketListBody {
            data,
            next_cursor: next_cursor.map(str::to_owned),
        })),
        ..Reply::default()
    })
}

pub(super) async fn create<P: Ports>(ctx: &mut Ctx<'_, P>) -> Result<Reply, Problem> {
    let Input::BucketCreate(body) = &ctx.input else {
        return Err(Problem::new("internal_error"));
    };
    let name = body.name.to_string();
    ctx.principal.check_bucket(&name)?;
    let b = ctx
        .api
        .ports
        .storage()
        .create_bucket(ctx.acting()?, &name)
        .await?;
    let mut reply = Reply::json(201, to_json(&b)?);
    reply.created = Some(name);
    Ok(reply)
}

pub(super) async fn get<P: Ports>(ctx: &mut Ctx<'_, P>) -> Result<Reply, Problem> {
    let name = bucket_param(ctx)?;
    let b = ctx
        .api
        .ports
        .storage()
        .bucket(ctx.tenant_id()?, &name)
        .await?;
    Ok(Reply::json(200, to_json(&b)?))
}

pub(super) async fn delete<P: Ports>(ctx: &mut Ctx<'_, P>) -> Result<Reply, Problem> {
    let name = bucket_param(ctx)?;
    if !ctx.dry_run {
        ctx.require(confirm::DELETE_BUCKET)?;
    }
    let storage = ctx.api.ports.storage();
    let tenant = ctx.tenant_id()?;
    if ctx.dry_run {
        let b = storage.bucket(tenant, &name).await?;
        if b.object_count > 0 {
            return Err(Problem::new("bucket_not_empty").detail(format!(
                "Bucket \"{name}\" still holds {} objects.",
                b.object_count
            )));
        }
        let mut with_grant = 0;
        let mut after = None;
        for _ in 0..super::SCAN_PAGES {
            let keys = storage.keys(tenant, after.as_deref(), 200).await?;
            with_grant += keys
                .items
                .iter()
                .filter(|k| k.grants.iter().any(|g| g.bucket.as_str() == name))
                .count();
            after = keys.next;
            if after.is_none() {
                break;
            }
        }
        // Keys are left unread: no count is better than one that is too low.
        if after.is_some() {
            return Err(StorageError::Upstream.into());
        }
        return Ok(plan(
            "buckets.delete",
            format!(
                "Deletes the bucket \"{name}\" and its grants on {with_grant} access keys, unless the bucket has ever held an object or a multipart upload, finished or not. Storage keeps such a bucket, and this dry run cannot tell if this is one. A deletion cannot be undone."
            ),
            false,
            vec![("bucket", name.clone(), "delete")],
            Reach {
                buckets: 1,
                objects: b.object_count,
                stored_bytes: b.stored_bytes,
                keys: 0,
            },
        ));
    }
    storage.delete_bucket(ctx.acting()?, &name).await?;
    Ok(Reply::empty(204))
}
