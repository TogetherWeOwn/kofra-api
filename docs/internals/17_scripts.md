# Scripts

Repository scripts are Node ESM (`.mjs`) run by the pinned Node, or POSIX shell for thin wrappers. Each one does one job, exits non-zero on failure, and prints what it changed. Scripts that touch production run only from CI. No new script languages or CLI-parsing libraries.

- `tools/build.mjs` builds `generated/` from the contract; `--check` fails on drift.
- `tools/sdk/generate.mjs` regenerates the SDK layers and CLI table with pinned generators.
- `tools/release/` holds the deploy (`deploy.mjs`) and its smoke checks; `deploy-production.yml` and `deploy-preview.yml` run them. `.github/scripts/check-migration-safety.cjs` fails a pull request whose migration is not rollback-safe.
- `tools/ci/go-pins.mjs` checks that every `actions/setup-go` step pins the exact Go release in `sdk/go/go.mod`.
- `workers/kofra-api/build.sh` is the only way the Worker is built (local, e2e, CI, deploy).
