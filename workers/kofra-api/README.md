# kofra-api Worker

The Kofra API on Cloudflare Workers: the shell around `kofra-api-core` (the
management API, `/v1/*`) and `kofra-account` (the account interface,
`/account/v1/*`), on D1 (`kofra-store`) and the Email Service.

## Entry points

| Entry point                 | Reached by                                               | Serves                                                       |
| --------------------------- | -------------------------------------------------------- | ------------------------------------------------------------ |
| default                     | the public hostname, when one is routed                  | `/v1/*` with API tokens only                                 |
| `Console` (named, no route) | the console's service binding (`entrypoint = "Console"`) | `/v1/*` with console session assertions, and `/account/v1/*` |

`entry.mjs` marks console requests by handing the Rust handler an environment
with a function under `KOFRA_CONSOLE_INGRESS`. No variable, secret or binding
can hold a function, so no configuration can turn a public request into a
console one. The account interface does not exist on the public entry point
(`404`).

`POST /account/v1/workspaces` takes an optional `Idempotency-Key` header (1 to
255 printable ASCII characters). The console sends a new key with each creation
form and the same key when that form is sent again. A person who repeats a key
gets the workspace it already made, even when the name in the form has changed.
The key does not expire. It makes a new workspace only after the first one has
closed. Without a key, each request makes a workspace.

## Settings

| Name                                                | Kind        | Value                                                                                                                                                                                       |
| --------------------------------------------------- | ----------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `KOFRA_ENV`                                         | var         | `production`, `staging` or `local`                                                                                                                                                          |
| `CONSOLE_ORIGIN`                                    | var         | the console's origin; mail links and the passkey RP ID                                                                                                                                      |
| `S3_ENDPOINT`                                       | var         | the S3 endpoint shown to customers                                                                                                                                                          |
| `SIGNUP_MODE`                                       | var         | `closed`, `invite` or `open` (open needs `TURNSTILE_SECRET` and `SIGNUP_DAILY_CAP`; in production also `MAIL_MODE=send` and, with an allow list, `MAIL_OTHERS=send`)                        |
| `TURNSTILE_SECRET`, `SIGNUP_DAILY_CAP`              | secret, var | open sign-up only: Turnstile's secret key, and sign-ups without an invite accepted per day (1 to 10,000)                                                                                    |
| `MAIL_MODE`                                         | var         | `send` (the `EMAIL` binding), `log` (one line, no content), `outbox` (table `account_mail_outbox`; refused in production) or `capture` (POST to `MAIL_CAPTURE_URL` on loopback; local only) |
| `MAIL_ALLOW`, `MAIL_OTHERS`                         | var         | optional: only these addresses or `@domains` get `MAIL_MODE`; every other recipient gets `MAIL_OTHERS`                                                                                      |
| `MAIL_FROM`, `MAIL_FROM_NAME`, `MAIL_REPLY_TO`      | var         | sender address (must be allowed by the binding), name (default `Kofra`), reply address                                                                                                      |
| `BREACH_CHECK`                                      | var         | `on` (default); `off` only with `KOFRA_ENV=local`                                                                                                                                           |
| `ACCOUNT_SECRET_KEY`, `ASSERTION_KEY`, `CURSOR_KEY` | secret      | 32 random bytes each, as 64 hex digits, all different. `ASSERTION_KEY` is shared with the console                                                                                           |
| `OPERATOR_TOKEN_SHA256`                             | secret      | optional: the SHA-256 (64 lowercase hex digits) of the operator's bearer token; turns on the operator interface (below)                                                                     |

Bindings: `DB` (D1, the repository's `migrations/`) and, for `MAIL_MODE=send`,
`EMAIL` (a `send_email` binding). A missing or malformed setting refuses every
request with `500 internal_error`, and the log names the setting, never its
value. A missing `EMAIL` binding while mail is sent refuses the account
interface (the only part that sends mail).

The `provisioning_retries` log counts the results returned by provisioning
attempts in a completed batch. An `active` result follows a successful tenant
creation response and workspace update call. A `closed` result follows a
permanent storage refusal and workspace close call. A `pending` result leaves
the outcome undecided by this attempt, including when another request claimed
the retry. Use the workspace state to check whether a specific workspace is
ready. Empty batches log once an hour.

### Values that a release refuses

`tools/release/deploy.mjs` is stricter than the Worker. The Worker accepts both
values below, for example in a local run. A release that has one stops with
`Invalid setting` before it changes anything.

- `@domain` entries in `MAIL_ALLOW`. The Worker applies `MAIL_MODE` to every
  address at that domain. A release needs each full address. While sign-up is by
  invite, it sends mail only to the addresses on the list.
- `SIGNUP_MODE=closed`. The Worker refuses every sign-up, even with a valid
  invite. A release accepts only `invite` (the default) and `open`. The release
  check that signs up a test account needs an invite to work.

## Storage

The management plane is off by default. New workspaces stay `setting_up`
until the plane provisions them; the Worker does not issue placeholder tenant
IDs. With management off, the storage stub answers reads for existing tenant
IDs and refuses writes with `503 service_unavailable` and `Retry-After`.

A deployment with `STORAGE_PLANE=mgmt` needs the `STORAGE_MGMT` service
binding and distinct standard and confirmed service credentials. Workspace
creation sends the workspace ID to `POST /v1/tenants`; a retry uses the same
ID and activates the workspace when the tenant ID is recorded. The initial
rollout does not register member principals.

## Public API hostname

Set the GitHub environment variable `PUBLIC_API_HOST` to
`api-staging.kofra.app` for staging or `api.kofra.app` for production. The
protected release accepts only the hostname assigned to its environment,
attaches it to the API's default entry point, and verifies the API's Bearer
challenge. The API hostname must accept requests without Cloudflare Access.

To disable public ingress, clear `PUBLIC_API_HOST` and redeploy the approved
artifact through the protected workflow. If the custom domain still resolves,
`GET /v1/tokens/verify` must return 404 on it. The console uses its named service
binding.

## Working on it

Build and test it as the [development runbook](../../docs/operations/00_development.md#the-worker-locally)
describes. `e2e/caller.mjs` stands in for the console in the local tests only. It is
never deployed.

Invites (`SIGNUP_MODE=invite`): `node tools/invite.mjs` (it prints its usage)
calls the operator interface, `POST /operator/v1/invites` on the public
hostname. That interface exists only while the secret `OPERATOR_TOKEN_SHA256`
holds the SHA-256 (64 lowercase hex digits) of the operator's bearer token,
which the script reads from `KOFRA_OPERATOR_TOKEN` or an owner-only
`--token-file`. Without the token it answers `401`; while the secret is unset,
`404`. Each invite works once, and the invite and its audit row (workspace
`_operator`, target the invite ID, no address) are written together. The link
goes to a new file with mode 0600, never to the terminal.

`--smoke` mints an invite for a release smoke fixture: an address in the
reserved domain `fixtures.kofra.invalid`, generated when none is given, valid
5 to 1440 minutes (default 60), with an ID starting `inv_smoke_`. Only such an
invite can create an account in
that domain, in every sign-up mode, and no address can be changed into or
out of it. The account is verified at sign-up and never receives mail. Its
workspaces cannot issue or widen upload keys and cannot start a checkout. An
invite for a person is valid 1 hour to 30 days (default 7 days) and is never
for that domain.

`node tools/fixture-erase.mjs --api <origin> --email <fixture address>` erases
a release smoke fixture right after its check, through `POST
/operator/v1/fixtures/erase` (same token). It acts only on an address in
`fixtures.kofra.invalid` (any other: `403 fixture_required`) whose workspaces
have no other member (`409 fixture_workspace_shared`). For an address with no
account, it deletes the invites minted for it (a sign-up that never happened)
with an audit row, in one request, and answers `404 fixture_not_found` when
there are none. A tenant with a bucket refuses the erase (`409 fixture_storage_not_empty`): this
path never deletes stored data. The script succeeds only on `200` with every after count, key and
bucket at zero. Customer deletion stays a request (`account.delete`).
