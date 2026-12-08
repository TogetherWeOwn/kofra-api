//! `objects.list`: one folder level of a bucket per page, listed by storage
//! for the member's principal and checked there against that principal's
//! grant.
//!
//! `objects.presign`: a presigned download URL, minted by storage for the
//! member's principal and checked there against that principal's grant.
//!
//! `objects.presign_write`: a presigned URL that uploads or deletes, for the
//! console only: it holds no key, so a signed-in member's request is the
//! only credential for a change.

use kofra_api_types::PresignWriteRequestOp as Op;

use super::{Input, buckets::bucket_param, open_cursor, page_with, to_json};
use crate::{
    confirm,
    pipeline::{Ctx, ObjectListBody, Reply, ReplyBody},
    ports::{Ports, Storage},
    problem::{FieldError, Problem},
    validate::{Query, push_encoded},
};

/// Tells a caller who asks for anything but a download what presigned URLs
/// offer and where uploads go, instead of the decoder's generic sentence.
pub(super) fn presign_problem(mut problem: Problem) -> Problem {
    if problem.code != "validation_failed" {
        return problem;
    }
    for field in &mut problem.errors {
        if field.pointer == "/method" && matches!(field.code.as_str(), "invalid_value" | "missing")
        {
            field.detail = "Set `method` to `GET`: presigned URLs only download objects. To upload, use an S3 access key with `read_write` access on the S3 endpoint.".to_owned();
        }
    }
    problem
}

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
    let capacity = prefix.map_or(0, |v| "prefix=".len() + v.len())
        + delimiter.map_or(0, |v| "&delimiter=".len() + v.len());
    let mut out = String::with_capacity(capacity);
    if let Some(prefix) = prefix {
        out.push_str("prefix=");
        push_encoded(&mut out, prefix);
    }
    if let Some(delimiter) = delimiter {
        if prefix.is_some() {
            out.push('&');
        }
        out.push_str("delimiter=");
        push_encoded(&mut out, delimiter);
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

/// The fields of `body` that its `op` does not take or needs and lacks, and
/// the values that are too long or use characters S3 would not echo back.
fn write_fields(body: &kofra_api_types::PresignWriteRequest) -> Result<(), Problem> {
    let op = body.op;
    let (key, upload_id, part_number) = match op {
        Op::Put | Op::MultipartCreate => (true, false, false),
        Op::MultipartPart => (true, true, true),
        Op::MultipartComplete | Op::MultipartAbort => (true, true, false),
        Op::DeleteObjects => (false, false, false),
    };
    let mut errors = Vec::new();
    for (pointer, present, wanted) in [
        ("/key", body.key.is_some(), key),
        ("/upload_id", body.upload_id.is_some(), upload_id),
        ("/part_number", body.part_number.is_some(), part_number),
    ] {
        match (present, wanted) {
            (false, true) => errors.push(FieldError::new(
                pointer,
                "missing",
                format!("The operation \"{op}\" needs this field."),
            )),
            (true, false) => errors.push(FieldError::new(
                pointer,
                "invalid_value",
                format!("The operation \"{op}\" does not take this field."),
            )),
            _ => {}
        }
    }
    // The contract counts the 1024 in bytes; the generated type counts
    // characters.
    if body.key.as_ref().is_some_and(|k| k.len() > PREFIX_MAX) {
        errors.push(FieldError::new(
            "/key",
            "invalid_value",
            "Use an object key of 1 to 1024 bytes.",
        ));
    }
    if body.upload_id.as_ref().is_some_and(|id| {
        !id.bytes()
            .all(|b| b.is_ascii_graphic() && !matches!(b, b'&' | b'=' | b'?'))
    }) {
        errors.push(FieldError::new(
            "/upload_id",
            "invalid_value",
            "Use the upload ID S3 returned: printable ASCII without & = or ?.",
        ));
    }
    if errors.is_empty() {
        return Ok(());
    }
    Err(Problem::new("validation_failed")
        .detail("The fields do not fit the operation.")
        .errors(errors))
}

pub(super) async fn presign_write<P: Ports>(ctx: &mut Ctx<'_, P>) -> Result<Reply, Problem> {
    let Input::PresignWrite(body) = &ctx.input else {
        return Err(Problem::new("internal_error"));
    };
    ctx.require(confirm::WRITE_OBJECTS)?;
    ctx.principal.check_bucket(body.bucket.as_str())?;
    write_fields(body)?;
    // Deleting objects and abandoning an upload free storage, so they stay
    // open to a workspace that cannot add data.
    if !matches!(body.op, Op::MultipartAbort | Op::DeleteObjects) {
        if ctx
            .tenant
            .as_ref()
            .is_some_and(|(_, tenant)| tenant.access == kofra_api_types::AccountAccess::ReadOnly)
        {
            return Err(Problem::new("account_read_only").detail(
                "The account is suspended in read-only mode, so this request cannot add data.",
            ));
        }
        ctx.api
            .ports
            .check_storage_write(&ctx.principal.workspace.id)
            .await?;
    }
    let url = ctx
        .api
        .ports
        .storage()
        .presign_write(ctx.acting()?, body)
        .await?;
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
        assert_eq!(encoded_filters(None, Some("/")), "delimiter=%2F");
        assert_eq!(
            encoded_filters(Some("abc-._~+%😀"), None),
            "prefix=abc-._~%2B%25%F0%9F%98%80"
        );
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
