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

## Deny-list

Public material must not name how or where data is stored, internal project names, people or private paths.
`tools/f7/check.mjs` checks every tracked file, generated artefacts included. The terms are kept as SHA-256
hashes so that this repository does not publish the very words it guards; canary terms in the tests prove each
match class works.

Working on the code: the [development runbook](./docs/operations/00_development.md). Releasing and deploying: the [release runbook](./docs/operations/03_release.md) and the [paired console and API deploy](./docs/operations/04_console_api_deploy.md).

## Documentation

- [API reference](https://kofra.app/docs/api)
- [Install the SDKs and CLI](./docs/user/install.md)
- [Worker settings and entry points](./workers/kofra-api/README.md)

[All docs](./docs/README.md) has the full list.

## Contributing

We have limited review capacity. Small, focused fixes are the most likely to be merged. Features need an approved discussion first.

- Read [CONTRIBUTING.md](./CONTRIBUTING.md) before you report a bug or open a pull request.
- Put feature requests in [Ideas](https://github.com/TogetherWeOwn/kofra-api/discussions/categories/ideas).
- Build from source with the [development runbook](./docs/operations/00_development.md#first-checkout). The [architecture overview](./docs/internals/01_architecture.md) explains how it works.

## License

The source code in this repository is licensed under the [MIT License](./LICENSE).

## Trademarks and forks

The MIT license applies **only to the source code**. It does not grant any rights to TODO(owner): legal entity's trademarks, branding, or trade dress, including the **Kofra API** name, wordmark, logos, and application icons.

If you fork, redistribute, or build on Kofra API's source code:

- **Use your own branding.** Replace the Kofra API name, wordmark, logos, and application icons in any public fork, redistributed build, website, package, or app store listing.
- **Be explicitly clear that your project is unofficial.** Do not use the Kofra API name, wordmark, logo, or branding in your own projects without making it unmistakably clear that your project is unofficial and not affiliated with or endorsed by TODO(owner): legal entity

Using our name, wordmark, logo, or branding in a way that suggests official status or affiliation is trademark infringement and unlawful. **Any project indicating or implying that it is an official version of Kofra API when it is not will be pursued to the full extent of the law.**

See [TRADEMARK.md](./TRADEMARK.md) for the full trademark and branding policy.
