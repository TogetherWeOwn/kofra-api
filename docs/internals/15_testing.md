# Testing

## What to test

- **Proof is not a permanent test.** Every fix needs proof in the PR: a repro command, a temporary test, an e2e run or a before/after answer. Delete temporary proof tests unless they clear the keep bar. Zero new tests is a valid outcome for a narrow fix.
- **Keep bar.** Commit a new test only when both are true:
  1. It catches a realistic regression that the contract checks, types, lint and existing tests miss.
  2. Customers would hit it and we would drop work to hotfix it, or it guards a high-consequence area: auth, roles and tokens, data loss or leaks between workspaces, billing and usage, migrations, or `/v1` compatibility.
- **Leave out:** what the contract or types already guarantee, trivial logic, mock-call mirrors, exotic edges with harmless outcomes, copy changes, and dev or CI tooling scripts.
- **Extend before you add.** Add a row or assertion to an existing test before writing a new one. Test at the lowest layer that fails on `main`.
- **No sleeps.** A test that needs a timeout or a retry to pass is wrong; fix the flake.

## Where tests live

- Rust: unit tests beside the code and integration tests under `crates/*/tests`. `crates/kofra-api-core/tests` checks every answer against the contract: the status and error code must be declared for the operation, and every success body must round-trip through the contract's Rust type. `crates/kofra-store` runs the account service's suites against a real SQLite.
- Node: `test/*.test.mjs` covers the contract build, catalogue, registry, mock server, deny-list and the release and deploy scripts.
- Worker: `workers/kofra-api/e2e` runs the built Worker on the local Workers runtime with a fresh local D1 (CI runs it on pushes to `main`).
- SDKs: each SDK's tests run against the mock server.

## Test data

Use synthetic data in examples and tests. A test fails if any unbuilt storage feature appears in the contract, and the F7 tests use canary terms to prove each deny-list match class works.
