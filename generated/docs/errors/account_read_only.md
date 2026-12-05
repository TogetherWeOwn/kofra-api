# Account cannot add data

Code: `account_read_only`
HTTP status: 403
Retryable: no, not without a change

Either the account is suspended in read-only mode, or a workspace on a paid plan has no verified payment for it. A suspended account still reads, lists and deletes, and refuses anything that adds data or credentials. A workspace without a verified payment, before its first checkout completes or after a payment fails or its plan ends, refuses to create or widen an access key that can write; buckets and read-only keys still work. `detail` says which case applies.

## What to do

Open Billing in the console to complete checkout or update the payment (Account shows any other reason), then retry once the payment is verified, which can take a minute after checkout.

## Example

```http
HTTP/1.1 403
Content-Type: application/problem+json
Kofra-Request-Id: req_01jd3examplerequestid0000
```

```json
{
  "type": "https://kofra.app/docs/errors/account_read_only",
  "title": "Account cannot add data",
  "status": 403,
  "code": "account_read_only",
  "detail": "The account is read-only, so this request cannot add data or credentials.",
  "hint": "Open Billing in the console to complete checkout or update the payment (Account shows any other reason), then retry once the payment is verified, which can take a minute after checkout.",
  "docs_url": "https://github.com/TogetherWeOwn/kofra-api/blob/main/generated/docs/errors/account_read_only.md",
  "request_id": "req_01jd3examplerequestid0000",
  "retryable": false
}
```

The `code` field is stable within `/v1`; `title` and `detail` may be reworded.
