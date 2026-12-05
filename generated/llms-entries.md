# Entries for the site's llms.txt files (handed to the site build)

## Root /llms.txt, section "API"

- [API quickstart](https://kofra.app/docs/api.md): create a token, call the API with the SDKs and the CLI
- [API reference (OpenAPI 3.1)](https://github.com/TogetherWeOwn/kofra-api/blob/main/generated/openapi.json): every operation, schema, example and error
- [Error catalogue](https://github.com/TogetherWeOwn/kofra-api/blob/main/generated/docs/errors/index.md): every error code with its fix
- [MCP quickstart](https://kofra.app/docs/mcp/quickstart.md): connect an AI client to the documentation MCP server
- [CLI quickstart](https://kofra.app/docs/cli/quickstart.md): the `kofra` command-line tool
- [S3 compatibility](https://kofra.app/docs/s3/compatibility.md): which S3 operations and tools work

## /docs/llms.txt, section "Errors"

- [validation_failed](https://github.com/TogetherWeOwn/kofra-api/blob/main/generated/docs/errors/validation_failed.md): Request is not valid
- [unknown_field](https://github.com/TogetherWeOwn/kofra-api/blob/main/generated/docs/errors/unknown_field.md): Request has a field the API does not know
- [invalid_bucket_name](https://github.com/TogetherWeOwn/kofra-api/blob/main/generated/docs/errors/invalid_bucket_name.md): Bucket name is not valid
- [invalid_cursor](https://github.com/TogetherWeOwn/kofra-api/blob/main/generated/docs/errors/invalid_cursor.md): Cursor is not valid
- [unauthenticated](https://github.com/TogetherWeOwn/kofra-api/blob/main/generated/docs/errors/unauthenticated.md): Authentication required
- [token_expired](https://github.com/TogetherWeOwn/kofra-api/blob/main/generated/docs/errors/token_expired.md): API token has expired
- [insufficient_scope](https://github.com/TogetherWeOwn/kofra-api/blob/main/generated/docs/errors/insufficient_scope.md): Token lacks a required scope
- [ip_not_allowed](https://github.com/TogetherWeOwn/kofra-api/blob/main/generated/docs/errors/ip_not_allowed.md): Request address is not allowed for this token
- [bucket_not_allowed](https://github.com/TogetherWeOwn/kofra-api/blob/main/generated/docs/errors/bucket_not_allowed.md): Token is limited to other buckets
- [confirmation_required](https://github.com/TogetherWeOwn/kofra-api/blob/main/generated/docs/errors/confirmation_required.md): A person must confirm this in the console
- [role_forbidden](https://github.com/TogetherWeOwn/kofra-api/blob/main/generated/docs/errors/role_forbidden.md): Your role does not allow this
- [account_read_only](https://github.com/TogetherWeOwn/kofra-api/blob/main/generated/docs/errors/account_read_only.md): Account cannot add data
- [account_unavailable](https://github.com/TogetherWeOwn/kofra-api/blob/main/generated/docs/errors/account_unavailable.md): Account is not available
- [not_found](https://github.com/TogetherWeOwn/kofra-api/blob/main/generated/docs/errors/not_found.md): No such endpoint
- [bucket_not_found](https://github.com/TogetherWeOwn/kofra-api/blob/main/generated/docs/errors/bucket_not_found.md): Bucket not found
- [key_not_found](https://github.com/TogetherWeOwn/kofra-api/blob/main/generated/docs/errors/key_not_found.md): Access key not found
- [token_not_found](https://github.com/TogetherWeOwn/kofra-api/blob/main/generated/docs/errors/token_not_found.md): API token not found
- [method_not_allowed](https://github.com/TogetherWeOwn/kofra-api/blob/main/generated/docs/errors/method_not_allowed.md): Method not allowed
- [payload_too_large](https://github.com/TogetherWeOwn/kofra-api/blob/main/generated/docs/errors/payload_too_large.md): Request body is too large
- [unsupported_media_type](https://github.com/TogetherWeOwn/kofra-api/blob/main/generated/docs/errors/unsupported_media_type.md): Body must be JSON
- [bucket_already_exists](https://github.com/TogetherWeOwn/kofra-api/blob/main/generated/docs/errors/bucket_already_exists.md): Bucket already exists
- [bucket_not_empty](https://github.com/TogetherWeOwn/kofra-api/blob/main/generated/docs/errors/bucket_not_empty.md): Bucket is not empty
- [key_limit_reached](https://github.com/TogetherWeOwn/kofra-api/blob/main/generated/docs/errors/key_limit_reached.md): Too many active access keys
- [bucket_limit_reached](https://github.com/TogetherWeOwn/kofra-api/blob/main/generated/docs/errors/bucket_limit_reached.md): Too many buckets
- [upload_limit_reached](https://github.com/TogetherWeOwn/kofra-api/blob/main/generated/docs/errors/upload_limit_reached.md): Too many uploads in progress
- [grant_narrowing_refused](https://github.com/TogetherWeOwn/kofra-api/blob/main/generated/docs/errors/grant_narrowing_refused.md): Access can only be widened
- [grant_limit_reached](https://github.com/TogetherWeOwn/kofra-api/blob/main/generated/docs/errors/grant_limit_reached.md): Too many grants on one key
- [deletion_already_requested](https://github.com/TogetherWeOwn/kofra-api/blob/main/generated/docs/errors/deletion_already_requested.md): Deletion already requested
- [deletion_not_requested](https://github.com/TogetherWeOwn/kofra-api/blob/main/generated/docs/errors/deletion_not_requested.md): No deletion to cancel
- [deletion_final](https://github.com/TogetherWeOwn/kofra-api/blob/main/generated/docs/errors/deletion_final.md): Deletion can no longer be cancelled
- [deletion_not_cancellable](https://github.com/TogetherWeOwn/kofra-api/blob/main/generated/docs/errors/deletion_not_cancellable.md): Deletion cannot be cancelled here
- [feed_reset](https://github.com/TogetherWeOwn/kofra-api/blob/main/generated/docs/errors/feed_reset.md): Event feed was reset
- [idempotency_key_in_use](https://github.com/TogetherWeOwn/kofra-api/blob/main/generated/docs/errors/idempotency_key_in_use.md): Same request is still running
- [idempotency_key_reused](https://github.com/TogetherWeOwn/kofra-api/blob/main/generated/docs/errors/idempotency_key_reused.md): Idempotency key used with another request
- [rate_limited](https://github.com/TogetherWeOwn/kofra-api/blob/main/generated/docs/errors/rate_limited.md): Too many requests
- [internal_error](https://github.com/TogetherWeOwn/kofra-api/blob/main/generated/docs/errors/internal_error.md): Internal error
- [service_unavailable](https://github.com/TogetherWeOwn/kofra-api/blob/main/generated/docs/errors/service_unavailable.md): Service is busy
