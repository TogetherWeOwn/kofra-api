# Bucket is not empty

Code: `bucket_not_empty`
HTTP status: 409
Retryable: no, not without a change

Object versions, delete markers and unfinished multipart uploads can block bucket deletion even when no objects are listed. If all of those S3 listings are empty, wait for cleanup to finish before trying again.

## What to do

Remove objects, versions and delete markers, and abort unfinished multipart uploads with your S3 tool before retrying with a new idempotency key.

## Example

```http
HTTP/1.1 409
Content-Type: application/problem+json
Kofra-Request-Id: req_01jd3examplerequestid0000
```

```json
{
  "type": "https://kofra.app/docs/errors/bucket_not_empty",
  "title": "Bucket is not empty",
  "status": 409,
  "code": "bucket_not_empty",
  "detail": "Bucket \"photos\" still holds 1,204 objects.",
  "hint": "Remove objects, versions and delete markers, and abort unfinished multipart uploads with your S3 tool before retrying with a new idempotency key.",
  "docs_url": "https://github.com/TogetherWeOwn/kofra-api/blob/main/generated/docs/errors/bucket_not_empty.md",
  "request_id": "req_01jd3examplerequestid0000",
  "retryable": false
}
```

The `code` field is stable within `/v1`; `title` and `detail` may be reworded.
