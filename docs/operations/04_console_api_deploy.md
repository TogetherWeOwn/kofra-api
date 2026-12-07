# Paired console and API deploy

Every merge to `main` deploys production. `deploy-production.yml` (`Deploy production`) runs on each
push to `main`: `build-bundle.yml` builds the API Worker and the
[kofra-web](https://github.com/TogetherWeOwn/kofra-web) console (its `main`) into one archive, then a
15-minute job in the `production` environment applies the pending D1 migrations, deploys both Workers
and runs the checks of the deployed result. A passing run sets the `deploy / production` commit status on the
merged commit. `tools/release/deploy.mjs` generates the deployed Worker configuration; the checked-in
`workers/kofra-api/wrangler.toml` is for local development and tests only.

There is no staging run to promote, no commit to pin and no approval to wait for. A run for a newer
merge queues behind the running one and is never cancelled. Watch the run and the API and console
errors after a merge, and fix forward or revert.

## Migrations

Every deploy snapshots D1 (Time Travel), applies all pending migrations, then deploys. The
migrations in `migrations/` and its `pending/` directories all apply, in that order. Because the
deploy cannot be taken back by redeploying the previous commit, a migration only expands the schema:

- add tables, columns (nullable or with a `DEFAULT`) and indexes;
- stop using a table or column in one release and drop or rename it in a later one;
- never `DROP`, `RENAME` or add a `NOT NULL` column without a `DEFAULT` in the release that stops using it.

The `Migrations` job in `ci.yml` (part of `Check`) enforces this on a pull request with
`.github/scripts/check-migration-safety.cjs`. A reviewed exception is a `-- rollback-safe: <reason>`
comment on the statement.

## Rollback

Revert the change on `main`; the revert deploys itself. Migrations stay applied, which is safe because
they are additive. `workflow_dispatch` of `Deploy production` redeploys `main` after a variable or
secret change. Its optional inputs are for one-off operations: `prepaid_catalog` (`provision` or
`archive`, see [billing-go-live.md](billing-go-live.md)) and `smoke_recover` (the run and attempt of
an interrupted smoke fixture, as `run-id:attempt`).

## Previews

Label a same-repository pull request `preview` to deploy it, merged with `main`, to the `staging` environment with
`deploy-preview.yml`; each push to the PR redeploys. There is one staging slot, so the newest preview
replaces the last. It runs the staging checks against the deployed result, including the check that the
staging console redirects to Access. Closing the PR clears the label (`deploy-preview-cleanup.yml`);
the slot keeps its last build until the next preview.

## Signed-in release checks

Set `CONSOLE_SMOKE_EPHEMERAL=true` in the `production` and `staging` environments once their storage
management service supports smoke tenants. Set the dedicated console Access service token
and `CONSOLE_SMOKE_OPERATOR_TOKEN` to the bearer that matches `OPERATOR_TOKEN_SHA256`.
The deploy mints a test invite, signs up through the console, creates a read-only workspace,
loads the signed-in pages, and verifies a scoped API token before and after revocation.
Cleanup runs even when a check fails and verifies the account and storage counts. To retry
an interrupted cleanup, pass the previous Actions run ID and attempt as `smoke_recover`
on a manual `Deploy production` run, with the same operator token.

For a deploy using the standing fixture configuration, use a new, empty workspace with an active synthetic Owner and no storage keys or billing account.
Set `CONSOLE_SMOKE_WORKSPACE` to its ID in the environment's secrets. The API
refuses new or widened upload keys for that workspace, keeping its storage at zero bytes while the
console still reads real storage. Keep this setting enabled for the lifetime of the fixture.

Store the fixture sign-in credentials and the console's dedicated Access service token in the same
environment. After verifying the fixture, set `CONSOLE_SMOKE_REQUIRED=true` there. The
optional one-shot `TOKEN_CANARY_CONFIG` must target that workspace and uses a short-lived read-only
API token to verify storage access and revocation.
