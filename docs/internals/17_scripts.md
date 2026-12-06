# Scripts

TODO(owner): rules for repository scripts.

- `tools/build.mjs` builds `generated/` from the contract; `--check` fails on drift.
- `tools/sdk/generate.mjs` regenerates the SDK layers and CLI table with pinned generators.
- `tools/release/` holds the deploy (`deploy.mjs`) and its smoke checks; `deploy.yml` runs them.
- `tools/ci/go-pins.mjs` checks that every `actions/setup-go` step pins the exact Go release in `sdk/go/go.mod`.
- `workers/kofra-api/build.sh` is the only way the Worker is built (local, e2e, CI, deploy).
