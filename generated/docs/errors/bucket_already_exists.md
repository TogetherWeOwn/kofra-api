# Bucket already exists

Code: `bucket_already_exists`
HTTP status: 409
Retryable: no, not without a change

The bucket name is already in use on the Kofra S3 service.

## What to do

Use the existing bucket if it appears in your workspace, or choose a different name and send the new request with a new Idempotency-Key.

## Example

```http
HTTP/1.1 409
Content-Type: application/problem+json
Kofra-Request-Id: req_01jd3examplerequestid0000
```

```json
{
  "type": "https://kofra.app/docs/errors/bucket_already_exists",
  "title": "Bucket already exists",
  "status": 409,
  "code": "bucket_already_exists",
  "detail": "The bucket name \"photos\" is already in use.",
  "hint": "Use the existing bucket if it appears in your workspace, or choose a different name and send the new request with a new Idempotency-Key.",
  "docs_url": "https://github.com/TogetherWeOwn/kofra-api/blob/main/generated/docs/errors/bucket_already_exists.md",
  "request_id": "req_01jd3examplerequestid0000",
  "retryable": false
}
```

The `code` field is stable within `/v1`; `title` and `detail` may be reworded.
