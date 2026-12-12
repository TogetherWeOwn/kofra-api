# Testing

## What to test

- **Proof is not a permanent test.** Every fix needs proof in the PR: a repro command, a temporary test, an e2e run or a before/after answer. Delete temporary proof tests unless they clear the keep bar. Zero new tests is a valid outcome for a narrow fix.
- **Keep bar.** Commit a new test only when both are true:
  1. It catches a realistic regression that the contract checks, types, lint and existing tests miss.
  2. Customers would hit it and we would drop work to hotfix it, or it guards a high-consequence area: auth, roles and tokens, data loss or leaks between workspaces, billing and usage, migrations, or `/v1` compatibility.
- **Leave out:** what the contract or types already guarantee, trivial logic, mock-call mirrors, exotic edges with harmless outcomes, copy changes, and dev or CI tooling scripts.
- **Extend before you add.** Add a row or assertion to an existing test before writing a new one. Test at the lowest layer that fails on `main`.
- **No sleeps.** A test that needs a timeout or a retry to pass is wrong; fix the flake.

## Test data

Use synthetic data in examples and tests.
