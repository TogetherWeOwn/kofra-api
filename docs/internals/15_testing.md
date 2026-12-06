# Testing

## What to test

TODO(owner): the keep bar for new tests, and what is not worth testing.

## Where tests live

- Rust: unit tests beside the code and integration tests under `crates/*/tests`. `crates/kofra-api-core/tests` checks every answer against the contract: the status and error code must be declared for the operation, and every success body must round-trip through the contract's Rust type. `crates/kofra-store` runs the account service's suites against a real SQLite.
- Node: `test/*.test.mjs` covers the contract build, catalogue, registry, mock server, deny-list and the release and deploy scripts.
- Worker: `workers/kofra-api/e2e` runs the built Worker on the local Workers runtime with a fresh local D1 (CI runs it on pushes to `main`).
- SDKs: each SDK's tests run against the mock server.

## Test data

Use synthetic data in examples and tests. A test fails if any unbuilt storage feature appears in the contract, and the F7 tests use canary terms to prove each deny-list match class works.
