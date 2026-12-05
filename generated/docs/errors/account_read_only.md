# Account cannot add data

Code: `account_read_only`
HTTP status: 403
Retryable: no, not without a change

Either the account is suspended in read-only mode, or its workspace has no verified payment for a current plan (before the first checkout completes, while a payment is being verified, or after a payment fails or the plan ends). A suspended account still reads, lists and deletes, and refuses anything that adds data or credentials. A workspace without a verified payment refuses to create a key, or set grants on a key, that can write; buckets and read-only keys still work. `detail` says which case applies.

## What to do

For a payment, open Billing in the console to complete checkout or update the payment and retry once it is verified (which can take a minute after checkout); for a suspension, Account in the console shows the reason.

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
  "hint": "For a payment, open Billing in the console to complete checkout or update the payment and retry once it is verified (which can take a minute after checkout); for a suspension, Account in the console shows the reason.",
  "docs_url": "https://github.com/TogetherWeOwn/kofra-api/blob/main/generated/docs/errors/account_read_only.md",
  "request_id": "req_01jd3examplerequestid0000",
  "retryable": false
}
```

The `code` field is stable within `/v1`; `title` and `detail` may be reworded.
