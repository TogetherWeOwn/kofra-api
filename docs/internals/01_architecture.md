# Architecture

## The API core

`crates/kofra-api-core` answers one request at a time: `Api::handle(Request) -> Response`. It reaches
everything outside the process, the clock and the random source included, through the traits in
`ports.rs`, so the same code runs in tests on the in-memory ports of `memory.rs` and in the Workers shell
on real bindings.

Credentials:

- **API tokens** on the public hostname. Only the SHA-256 is stored; the checksum lets scanners spot a
  leaked token and lets the API refuse a mistyped one without a lookup.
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

## The contract and the Rust implementation

The contract is the source of truth, and the Rust code is generated from it rather than the other way round.
Generating the spec from Rust annotations instead would make the Rust code the source, so a refactor could
silently change the public contract that the SDKs, CLI and MCP server are built from.
