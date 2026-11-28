# Working on kofra-api

Read [CONTRIBUTING.md](CONTRIBUTING.md) for contribution rules and [README.md](README.md) for the
repository layout and API conventions.

## Contract changes

- Treat `openapi/openapi.src.yaml` and `errors/catalogue.yaml` as the sources of truth. Register new
  operations in `registry/operations.yaml`. Keep `/v1` changes additive and existing error codes
  stable.
- After a contract change, run `pnpm run build`, `cargo run --locked -p xtask -- gen`, and, when
  the SDKs or CLI are affected, `node tools/sdk/generate.mjs`. Commit the regenerated files with their
  sources. Edit the sources when generated files need to change.

## Verification and pull requests

- Run focused checks locally and leave full suites to CI. For docs, run
  `pnpm exec prettier --check <files>` and `node tools/f7/check.mjs <files>`. For code, run the tests
  that cover the change, such as `cargo test --locked -p <crate> <test-filter>`.
- Use synthetic data in examples and tests. Keep credentials, production configuration values,
  personal data, private paths, internal identifiers, and nonpublic storage details out of public
  files, commits, and PRs.
- Open a PR against `main` with a Conventional Commits title. Use the PR template and record the risk
  tier and verification evidence in the attestation. Squash-merge only after `ci-ok`, `gitleaks`,
  CodeQL, and the organization's `pr-standards` check pass on the reviewed head and every review
  thread is resolved. Follow the organization's contributing guide for required review replies.

Apply the path rules in the organization's [Attestation guide][attestation]. Classify a change at
the highest risk required by its paths or behavior.

| Risk tier | Changes                                             | Review before merge                                                                 |
| --------- | --------------------------------------------------- | ----------------------------------------------------------------------------------- |
| T2        | Ordinary documentation that meets the path rules    | Self-check                                                                          |
| T1        | Standard changes and sensitive guidance or CI files | One independent fresh-context cross-model review                                    |
| T0        | Critical paths or behavior                          | Two independent fresh-context cross-model reviews in parallel, one security-focused |

- T2 covers ordinary root or `docs/` Markdown and reStructuredText, and allowlisted text files,
  outside critical directories. Changes under `.github/` are at least T1.
- Changes to `AGENTS.md`, `CLAUDE.md`, `CONTRIBUTING.md`, `REVIEW.md`, and `.claude/` are at least T1.
- T0 includes auth, sessions, permissions, roles, billing, payments, crypto, concurrency,
  migrations, SQL, secrets, grants, data durability, erasure, backups, deploys, Wrangler configs,
  gateway, voice, and ingest.

[attestation]: https://github.com/TogetherWeOwn/.github/blob/main/CONTRIBUTING.md#5-attestation-in-the-pr-template

Use GPT-6.2 Sol at high effort for routine implementation and Claude Opus 5.5 for design,
high-risk work, and review of Sol changes. Use medium effort for routine Opus reviews and high
effort for production release reviews. Reserve extra-high effort for a specific need. Never use
max, ultra, or ultrathink. Select models and effort at runtime. Keep shared guidance in `AGENTS.md`
and use only `@AGENTS.md` in `CLAUDE.md`.

## Production releases

Treat each production change as separate release work. Verify the exact build and required reviews,
then deploy that build to staging and pass its smoke checks. Write down and rehearse the rollback.
Resolve any unknowns that would make recovery unsafe before applying the production change.
Before a production data or schema change, take a fresh backup, verify the restore on an isolated
copy, and rehearse the rollback there. For a first release to empty production, confirm it is empty
with a read-only check, take a snapshot before any schema change, and record how to turn off the
release. Keep restore copies private, disable outgoing activity, and remove the copy and its
credentials the same day. Keep member data out of logs and verify the copy without exporting its
data.
Before enabling permanent deletion of member files, prove it removes exactly the intended object.

Get independent approval of the release plan and evidence. Deploy through the protected release
workflow, monitor errors and health for at least 30 minutes, and roll back on regression. Record the
outcome.
