# Bucket is not empty

Code: `bucket_not_empty`
HTTP status: 409
Retryable: no, not without a change

The bucket holds data, or held some before. Storage keeps a bucket that has ever held an object or a multipart upload, finished or not, even when nothing is listed in it any more.

## What to do

Emptying the bucket does not make it deletable; to remove only its data, remove objects, versions and delete markers and abort unfinished multipart uploads with your S3 tool.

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
  "hint": "Emptying the bucket does not make it deletable; to remove only its data, remove objects, versions and delete markers and abort unfinished multipart uploads with your S3 tool.",
  "docs_url": "https://github.com/TogetherWeOwn/kofra-api/blob/main/generated/docs/errors/bucket_not_empty.md",
  "request_id": "req_01jd3examplerequestid0000",
  "retryable": false
}
```

The `code` field is stable within `/v1`; `title` and `detail` may be reworded.
