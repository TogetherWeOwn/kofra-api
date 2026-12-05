# Contributing

The organisation-wide guide applies: see
[TogetherWeOwn/.github CONTRIBUTING.md](https://github.com/TogetherWeOwn/.github/blob/main/CONTRIBUTING.md).

In short, for this repository:

1. Work on a branch and open a pull request against `main`. Direct pushes and force pushes to `main` are
   blocked; pull requests are squash-merged.
2. The PR title is a Conventional Commits header, for example `feat(contract): add bucket usage`.
3. Before merging, require `ci-ok`, `gitleaks`, CodeQL and `pr-standards` and resolve every review
   thread. PR CI checks affected suites and scans for new dependency advisories. Main CI also
   runs the full dependency scan, release-mode Wasm builds and the local Worker/D1 integration tests.
4. A contract change edits `openapi/openapi.src.yaml` or `errors/catalogue.yaml`, then runs `pnpm run build`
   and `cargo run -p xtask -- gen`, and commits the regenerated files. A new operation also needs a row in
   `registry/operations.yaml`.
5. Changes inside `/v1` are additive only. Never rename or remove an error `code`.
6. Never commit secrets, `.env` or `.dev.vars` files, or production configuration values.

## Pre-push gate

Agent checkouts must run `./.githooks/install` once per clone. This works in linked worktrees and
supports a shared hook dispatcher. Put Python 3 and Gitleaks 8 on PATH, and use the
[checksummed actionlint and Zizmor releases from CI](.github/workflows/ci.yml) for offline workflow
lint. Run `pnpm install --frozen-lockfile` before the first push that needs pnpm.

Push from a clean checkout of the commit being sent with a current `origin/main` reference. The
hook scans outgoing commits for secrets and oversized Git blobs, then runs checks for changed
paths in the branch diff. A missing tool or a failed check aborts the push. Full CI is still
required.

Rust changes run formatting, Clippy and, for Worker inputs, a wasm32 check. Contract and SDK
changes trigger their local build or typecheck and relevant tests. Run `cargo fetch --locked`
once to populate the Cargo cache if needed.
