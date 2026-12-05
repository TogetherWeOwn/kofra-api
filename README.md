# kofra-api

The Kofra management API: its OpenAPI 3.1 contract, error catalogue, naming registry, mock server, the Rust
types generated from the contract, and the API's request pipeline and handlers (`kofra-api-core`).

The protected release workflow can attach a public hostname to the API Worker's default entry point
with the `PUBLIC_API_HOST` environment variable. The console reaches a separate entry point through
service bindings. The published contract and mock support SDK, CLI, MCP server and console development.

## Layout

| Path                       | What it is                                                                                                                                                                                                                                        |
| -------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `openapi/openapi.src.yaml` | Contract source (hand-written)                                                                                                                                                                                                                    |
| `errors/catalogue.yaml`    | Every error code: status, title, meaning, one-sentence hint, retryable                                                                                                                                                                            |
| `registry/operations.yaml` | One name everywhere: each operation's SDK method, CLI command, MCP tool and console label                                                                                                                                                         |
| `generated/`               | Published artefacts, built by `pnpm run build` and committed: `openapi.yaml`, `openapi.json`, `errors.json`, one Markdown page per error code, the RFC 9727 `api-catalog`, and the entries for the site's `llms.txt`                              |
| `tools/mock/server.mjs`    | Mock server driven entirely by `generated/openapi.json`                                                                                                                                                                                           |
| `tools/f7/`                | Deny-list check over source and generated artefacts                                                                                                                                                                                               |
| `crates/kofra-api-types`   | Rust types generated from the contract (`cargo run -p xtask -- gen`)                                                                                                                                                                              |
| `crates/kofra-api-core`    | The API itself, independent of the runtime: authentication, scopes and roles, problem details, request IDs, idempotency, pagination, rate limits, the audit log, and one handler per operation, on ports (traits) with in-memory implementations  |
| `crates/kofra-store`       | The ports of `kofra-api-core` and `kofra-account` on SQLite (D1): the SQL of every port, behind one small database trait. Its tests run the account service's whole suites and random call sequences against the in-memory ports on a real SQLite |
| `migrations/`              | The API's and the account service's tables in the console's database (workspaces, members, API tokens, idempotency records, audit log, users, sessions, credentials, rate limits and throttles)                                                   |
| `xtask/`                   | The Rust type generator and its drift check                                                                                                                                                                                                       |

## What the contract covers

Only operations whose storage support exists today or is fixed by the tenancy design:

- **Account**: read the account (state, limits, S3 endpoint); request deletion (a signed-in Owner confirms it
  in the console) and cancel it.
- **Buckets**: list, create, get, delete (empty buckets only).
- **Access keys**: list, create (secret shown once), add or widen grants, rotate, revoke. At most 20 active keys.
- **Usage**: current totals and limits, daily series, per bucket.
- **Events**: the workspace event feed, cursor-paged.
- **Objects**: presigned download URLs (at most 15 minutes).
- **API tokens**: verify the caller's effective access, list, create (secret shown once), roll or revoke.
  Tokens can delegate only scopes, buckets, addresses and a lifetime within their own limits.
- **Audit log**: every change, and every attempt refused for lack of permission, newest first.

Bucket settings (versioning, lifecycle, CORS, public access, Object Lock), custom domains, share links,
webhooks, members, billing and support tickets are absent until the feature behind each one
exists. A test fails if any of the unbuilt storage features appears in the contract.

Conventions (all in the contract's `info.description`): bearer API tokens with scopes, RFC 9457
`application/problem+json` errors with a stable `code` and a `hint`, cursor pagination, `Idempotency-Key` on
every write, `dry_run=true` on every delete, `Kofra-Request-Id` and `RateLimit` headers on every response,
unknown request fields refused.

## Paired API and console releases

Dispatch `release.yml` from `main` with `target=staging`. The stage logs the two source commits
and verifies the paired archive. Record the successful staging run ID, API commit SHA, and
`sha256:` archive digest for release review.

Dispatch production from `main` with `staging_run`, `staging_sha`, and `staging_digest` set to the
reviewed values. Production checks the staging run and archive, uses the deployment scripts from
the staged API commit, and can proceed while either repository advances. The production environment
link points to the deployed API commit. Schema-only runs link to their workflow run.

Release review records the serving API and console versions beside the staged pair. Recheck
those versions under the production lease before dispatch. If the serving pair changed, refresh
the release review. An intentional downgrade goes through the reviewed rollback procedure.

## Signed-in release checks

Set `CONSOLE_SMOKE_EPHEMERAL=true` in the protected release environment once its storage
management service supports smoke tenants. Set its dedicated console Access service token
and `CONSOLE_SMOKE_OPERATOR_TOKEN` to the bearer that matches `OPERATOR_TOKEN_SHA256`.
The release mints a test invite, signs up through the console, creates a read-only workspace,
loads the signed-in pages, and verifies a scoped API token before and after revocation.
Cleanup runs even when a check fails and verifies the account and storage counts. To retry
an interrupted cleanup, pass the previous Actions run ID and attempt as `smoke_recover`
on the next release for the same environment, with the same operator token.

For a release using the standing fixture configuration, use a new, empty workspace with an active synthetic Owner and no storage keys or billing account.
Set `CONSOLE_SMOKE_WORKSPACE` to its ID in the protected release environment's secrets. The API
refuses new or widened upload keys for that workspace, keeping its storage at zero bytes while the
console still reads real storage. Keep this setting enabled for the lifetime of the fixture.

Store the fixture sign-in credentials and the console's dedicated Access service token in the same
protected environment. After verifying the fixture, set `CONSOLE_SMOKE_REQUIRED=true` there. The
optional one-shot `TOKEN_CANARY_CONFIG` must target that workspace and uses a short-lived read-only
API token to verify storage access and revocation.

## Onboarding probe

The `Onboarding probe` workflow (`tools/release/onboard-probe.mjs`) probes production every six
hours. It runs on demand for production or staging, in an environment with `CONSOLE_SMOKE_EPHEMERAL=true`. It uses the same settings as the
release fixture smoke. Each sample mints a test invite, opens the link, signs up, waits for the
workspace, creates a read-only API token and requests the bucket list. The run summary reports
p50, p95 and max for both elapsed time from opening the invite link and time in each phase. It
measures response headers and the first body byte separately. The run fails when the p95 from
opening the invite link to the first body byte exceeds `ONBOARD_PROBE_BUDGET_MS` (60 s when unset).
Each sample has a three-minute deadline from the invite request through the first response byte.
After each successful or failed journey, the probe has up to five minutes to erase the fixture.
A separate cleanup job, with its own time limit, erases anything left. To retry an interrupted
cleanup, pass the earlier run ID and attempt as `recover`. Test fixtures have zero storage quota, so this measures the API
bucket-list response. Measuring time to the first S3 object byte requires an upload-capable fixture.

For the marketing and billing event baseline, see the [self-serve funnel readback](docs/conversion-report.md).

## S3 first-byte probe

The `s3` check in the `Onboarding probe` workflow measures the signed public S3 path from a GitHub-hosted
runner every six hours. Each run uploads 32 synthetic bytes, checks the bytes returned by a full GET, deletes the object,
and verifies that a signed HEAD returns 404. The Actions summary and structured log report PUT response
headers, GET response headers, and the first GET body byte in milliseconds. This is a read immediately
after a write, so it measures the newly written object path.

Use an operator-managed tenant reserved for synthetic storage probes in each environment. Provision
a dedicated, empty bucket for this check through the existing storage management tools. Name it
`kofra-s3-probe-<environment>-<random-suffix>` with 8 to 24 lowercase alphanumeric characters in the
suffix. Create one S3 key with a single read-write grant on that bucket. Verify signed access to
the new bucket and verify that the key cannot access another existing bucket. Keep the key ID and secret in
`S3_TTFB_PROBE_KEY_ID` and `S3_TTFB_PROBE_KEY_SECRET` in the corresponding protected GitHub environment.
Set `S3_TTFB_PROBE_BUCKET` and `S3_TTFB_PROBE_ENDPOINT` there and enable sampling with
`S3_TTFB_PROBE_ENABLED=true` after staging verification and production release approval.

The workflow serializes runs per environment and only writes the reserved key `lanes/s3ttfbprobe/sample`.
It verifies cleanup before each sample and in a separate recovery job after failed or timed-out runs.
The cleanup readback verifies that the sample is absent through S3. Before enabling recurring samples,
verify that the gateway can reclaim retired backing data for this bucket. A successful S3 deletion
can leave retired data and catalogue records behind.
To retire the fixture, turn off sampling, let the active run finish, and dispatch the workflow with
`check=s3-cleanup`. After the cleanup readback, revoke the S3 key and remove both secrets. Retire the
bucket through the storage management tools once the gateway confirms its catalogue records are gone.

## Working on it

```sh
pnpm install
pnpm run build        # regenerate generated/ from openapi/ and errors/
pnpm run lint         # prettier, eslint, redocly lint
pnpm test             # contract, catalogue, registry, mock, deny-list tests
pnpm run f7           # deny-list over every tracked file
pnpm run mock         # mock server on 127.0.0.1:4010
cargo run -p xtask -- gen    # regenerate the Rust types after a contract change
cargo test --workspace
```

## The API core

`crates/kofra-api-core` answers one request at a time: `Api::handle(Request) -> Response`. It reaches
everything outside the process through the traits in `ports.rs` (its own database, the rate limiter, the
storage management plane, the clock and the random source), so the same code runs in tests on the in-memory
ports of `memory.rs` and in the Workers shell on real bindings.

Every request runs one pipeline: request ID, route (from the contract's route table), authentication, client
address, scopes and role, rate limits, validation, account state, idempotency, an audit row before any write,
the handler, then the standard headers. The integration tests in `crates/kofra-api-core/tests` check every
answer against the contract: the status and error code must be declared for the operation, and every success
body must round-trip through the contract's Rust type.

Credentials:

- **API tokens** on the public hostname: `kofra_tok_<id>_<secret><checksum>`. Only the SHA-256 is stored; the
  checksum lets scanners spot a leaked token and lets the API refuse a mistyped one without a lookup.
- **Console session assertions** only on the console's private service binding: the console signs which member
  of which workspace is signed in, per request, for at most 60 seconds. The console then uses the same API, with
  the same SDK, as every other client.

Effective permission is the credential's scopes limited by the member's role at every request:

| Role    | Scopes                                                                         |
| ------- | ------------------------------------------------------------------------------ |
| Owner   | all                                                                            |
| Admin   | all except `account:delete`                                                    |
| Billing | `account:read`, `usage:read`, `tokens:read`, `tokens:write`                    |
| Member  | all reads except `audit:read`; `buckets:write`, `keys:write`, `tokens:write`   |
| Viewer  | all reads except `audit:read`; `tokens:write` (for their own read-only tokens) |

Owners and Admins see and revoke every API token of the workspace; other members only their own.

The mock accepts any `Authorization: Bearer kofra_tok_<...>` token (a token ending in `_readonly` has only
read scopes), validates requests against the contract, and answers with the contract's examples. Pick another
answer with `Prefer: code=409` or `Prefer: example=bucket_not_empty`; `?dry_run=true` returns the plan.
The selector is a mock-only control: only top-level `code` and `example` preferences count (a `;` parameter of
another preference does not), and a selector the mock cannot honour gets a `text/plain` 400 with
`Kofra-Mock-Error: prefer`, not an API problem. That is the one 4xx the mock generates that is not
`application/problem+json`, so SDK tests that decode every 4xx as a problem must not send a bad selector.

## The contract and the Rust implementation

The contract is the source of truth, and the Rust code is generated from it rather than the other way round.
`xtask` runs [typify](https://github.com/oxidecomputer/typify) over `components.schemas` and writes a route
table of every operation (method, path, scopes, success status, dry-run). CI regenerates both and fails on any
difference, and a test round-trips every example in the contract through the Rust types. Generating the spec
from Rust annotations instead would make the Rust code the source, so a refactor could silently change the
public contract that the SDKs, CLI and MCP server are built from.

## Deny-list

Public material must not name how or where data is stored, internal project names, people or private paths.
`tools/f7/check.mjs` checks every tracked file, generated artefacts included. The terms are kept as SHA-256
hashes so that this repository does not publish the very words it guards; canary terms in the tests prove each
match class works.

## Licence

MIT
