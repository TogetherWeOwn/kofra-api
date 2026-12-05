//! `objects.list`: one folder level of a bucket per page, listed by storage
//! for the member's principal and checked there against that principal's
//! grant.
//!
//! `objects.presign`: a presigned download URL, minted by storage for the
//! member's principal and checked there against that principal's grant.

use super::{Input, buckets::bucket_param, open_cursor, page_with, to_json};
use crate::{
    pipeline::{Ctx, ObjectListBody, Reply, ReplyBody},
    ports::{Ports, Storage},
    problem::Problem,
    validate::Query,
};

/// Longest `prefix`, in bytes (the contract's object key limit).
const PREFIX_MAX: usize = 1024;

/// The `prefix` and `delimiter` filters, validated.
pub(super) fn filters(q: &Query) -> Result<(Option<String>, Option<String>), Problem> {
    let prefix = q.matching(
        "prefix",
        |v| (1..=PREFIX_MAX).contains(&v.len()),
        "Use 1 to 1024 bytes of an object key.",
    )?;
    let delimiter = q.matching("delimiter", |v| v == "/", "Only / is offered.")?;
    Ok((prefix, delimiter))
}

/// The filters as a query string, percent-encoded so that it is both an
/// unambiguous cursor binding and safe to put in the `Link` URL.
fn encoded_filters(prefix: Option<&str>, delimiter: Option<&str>) -> String {
    [("prefix", prefix), ("delimiter", delimiter)]
        .iter()
        .filter_map(|(n, v)| v.map(|v| format!("{n}={}", encode(v))))
        .collect::<Vec<_>>()
        .join("&")
}

/// Percent-encodes every byte except the RFC 3986 unreserved characters.
fn encode(v: &str) -> String {
    let mut out = String::with_capacity(v.len());
    for b in v.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~') {
            out.push(char::from(b));
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

pub(super) async fn list<P: Ports>(ctx: &mut Ctx<'_, P>) -> Result<Reply, Problem> {
    let bucket = bucket_param(ctx)?;
    let (prefix, delimiter) = filters(&ctx.query)?;
    let filters = encoded_filters(prefix.as_deref(), delimiter.as_deref());
    let limit = ctx.query.limit()?;
    let after = open_cursor(ctx, &filters)?;
    let got = ctx
        .api
        .ports
        .storage()
        .objects(
            ctx.acting()?,
            &bucket,
            prefix.as_deref(),
            delimiter.as_deref(),
            after.as_deref(),
            limit,
        )
        .await?;
    // Storage promises at most `limit` entries; an answer with more is a
    // storage fault, never passed on.
    if got.objects.len() + got.prefixes.len() > limit {
        return Err(Problem::new("internal_error"));
    }
    page_with(ctx, &filters, got.next, |next_cursor| Reply {
        status: 200,
        body: Some(ReplyBody::ObjectList(ObjectListBody {
            data: got.objects,
            next_cursor: next_cursor.map(str::to_owned),
            prefixes: got.prefixes,
        })),
        ..Reply::default()
    })
}

pub(super) async fn presign<P: Ports>(ctx: &mut Ctx<'_, P>) -> Result<Reply, Problem> {
    let Input::Presign(body) = &ctx.input else {
        return Err(Problem::new("internal_error"));
    };
    ctx.principal.check_bucket(body.bucket.as_str())?;
    // The contract counts the 1024 in bytes; the generated type counts
    // characters.
    if body.key.as_str().len() > PREFIX_MAX {
        return Err(Problem::new("validation_failed")
            .detail("The object key is longer than 1024 bytes.")
            .errors(vec![crate::problem::FieldError::new(
                "/key",
                "invalid_value",
                "Use an object key of 1 to 1024 bytes.",
            )]));
    }
    let url = ctx.api.ports.storage().presign(ctx.acting()?, body).await?;
    // A presigned URL is a bearer credential: it is never kept in an
    // idempotency record. Minting another is harmless.
    let mut reply = Reply::json(200, to_json(&url)?);
    reply.no_store = true;
    Ok(reply)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn typed_object_list_matches_contract_serialization() {
        let page = ObjectListBody {
            data: vec![kofra_api_types::ObjectSummary {
                key: "photos/été \"2026\".jpg".parse().unwrap(),
                last_modified_at: kofra_api_types::Timestamp("2026-12-04T12:34:56Z".into()),
                size_bytes: i64::MAX,
            }],
            next_cursor: Some("example".into()),
            prefixes: vec!["photos/été/".into()],
        };
        let value = to_json(&page).unwrap();
        let contract: kofra_api_types::ObjectList = serde_json::from_value(value.clone()).unwrap();
        assert_eq!(
            serde_json::to_vec(&page).unwrap(),
            serde_json::to_vec(&value).unwrap()
        );
        assert_eq!(to_json(&contract).unwrap(), value);
    }

    #[test]
    fn filters_are_percent_encoded_and_unambiguous() {
        assert_eq!(encoded_filters(None, None), "");
        assert_eq!(
            encoded_filters(Some("a&delimiter=/"), None),
            "prefix=a%26delimiter%3D%2F"
        );
        assert_eq!(
            encoded_filters(Some("2026/11 é"), Some("/")),
            "prefix=2026%2F11%20%C3%A9&delimiter=%2F"
        );
    }
}
