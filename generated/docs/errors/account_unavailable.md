# Account is not available

Code: `account_unavailable`
HTTP status: 403
Retryable: no, not without a change

The account is blocked or is being deleted. Storage operations and new API tokens are refused; reading the account, listing and revoking API tokens and reading the audit log still work.

## What to do

Open Account in the console to see the reason; contact support with the `request_id` if the deletion is wrong.

## Example

```http
HTTP/1.1 403
Content-Type: application/problem+json
Kofra-Request-Id: req_01jd3examplerequestid0000
```

```json
{
  "type": "https://kofra.app/docs/errors/account_unavailable",
  "title": "Account is not available",
  "status": 403,
  "code": "account_unavailable",
  "detail": "The account is being deleted.",
  "hint": "Open Account in the console to see the reason; contact support with the `request_id` if the deletion is wrong.",
  "docs_url": "https://github.com/TogetherWeOwn/kofra-api/blob/main/generated/docs/errors/account_unavailable.md",
  "request_id": "req_01jd3examplerequestid0000",
  "retryable": false
}
```

The `code` field is stable within `/v1`; `title` and `detail` may be reworded.
