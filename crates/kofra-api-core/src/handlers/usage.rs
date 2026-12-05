//! `usage.get`, `usage.days`, `usage.buckets`.
//!
//! Totals and the daily series name no bucket, so a token limited to some
//! buckets reads them whole; the per-bucket list shows only its buckets.

use super::{open_cursor, page, page_with, to_json};
use crate::{
    pipeline::{Ctx, Reply, ReplyBody, UsageDayListBody},
    ports::{Ports, Storage},
    problem::Problem,
    validate::Query,
};

pub(super) async fn get<P: Ports>(ctx: &mut Ctx<'_, P>) -> Result<Reply, Problem> {
    let mut usage = ctx.api.ports.storage().usage(ctx.tenant_id()?).await?;
    usage.storage_remaining_bytes = usage
        .storage_limit_bytes
        .map(|limit| limit.saturating_sub(usage.stored_bytes).max(0));
    Ok(Reply::json(200, to_json(&usage)?))
}

/// The `after` date of `usage.days`, validated (`YYYY-MM-DD`, a real date).
pub fn after_day(q: &Query) -> Result<Option<String>, Problem> {
    let fmt = time::macros::format_description!("[year]-[month]-[day]");
    q.matching(
        "after",
        |v| v.len() == 10 && time::Date::parse(v, &fmt).is_ok(),
        "Use a date such as 2026-11-01.",
    )
}

pub(super) async fn days<P: Ports>(ctx: &mut Ctx<'_, P>) -> Result<Reply, Problem> {
    let limit = ctx.query.limit()?;
    let day = after_day(&ctx.query)?;
    let filters = ctx.query.canonical(&["after"]);
    let after = open_cursor(ctx, &filters)?;
    let got = ctx
        .api
        .ports
        .storage()
        .usage_days(ctx.tenant_id()?, day.as_deref(), after.as_deref(), limit)
        .await?;
    page_with(ctx, &filters, got.next, |next_cursor| Reply {
        status: 200,
        body: Some(ReplyBody::UsageDayList(UsageDayListBody {
            data: got.items,
            next_cursor: next_cursor.map(str::to_owned),
        })),
        ..Reply::default()
    })
}

pub(super) async fn buckets<P: Ports>(ctx: &mut Ctx<'_, P>) -> Result<Reply, Problem> {
    use crate::pipeline::{BucketUsageListBody, ReplyBody};

    let limit = ctx.query.limit()?;
    let mut after = open_cursor(ctx, "")?;
    let mut data = Vec::new();
    let mut next = None;
    // A bucket limit can hide a whole storage page; read on (bounded) so a
    // client is not handed an empty page that looks like the end.
    for _ in 0..super::SCAN_PAGES {
        let got = ctx
            .api
            .ports
            .storage()
            .usage_buckets(ctx.tenant_id()?, after.as_deref(), limit)
            .await?;
        data.extend(
            got.items
                .into_iter()
                .filter(|x| ctx.principal.bucket_allowed(x.bucket.as_str())),
        );
        next = got.next;
        if !data.is_empty() || next.is_none() {
            break;
        }
        after.clone_from(&next);
    }
    super::page_with(ctx, "", next, |next_cursor| Reply {
        status: 200,
        body: Some(ReplyBody::BucketUsageList(BucketUsageListBody {
            data,
            next_cursor: next_cursor.map(str::to_owned),
        })),
        ..Reply::default()
    })
}
