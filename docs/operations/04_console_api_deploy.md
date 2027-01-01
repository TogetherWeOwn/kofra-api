# Paired console and API deploy

A merge to `main` changes nothing in production. Once the `Check` of the head of `main` is green, tag that commit and start a deploy on the tag:

```sh
tag=production-$(date -u +%Y%m%d-%H%M%S) &&
gh api 'repos/{owner}/{repo}/git/refs' -f ref="refs/tags/$tag" -f sha="$(gh api 'repos/{owner}/{repo}/commits/main' --jq .sha)" &&
gh workflow run deploy-production.yml --ref "$tag"
```

The `production` environment gives its secrets only to a run on a `production-*` tag, and only the release app and organization owners can make or move one. So a run on `main`, also an old one that starts late, gets none of them.

Nothing else starts `deploy-production.yml` (`Deploy production`). `build-bundle.yml` builds the API Worker and the
[kofra-web](https://github.com/TogetherWeOwn/kofra-web) console (its `main`) into one archive, then a
15-minute job in the `production` environment applies the pending D1 migrations, deploys both Workers
and runs the checks of the deployed result. In that job `.github/scripts/release-gate.sh` runs before the job reads a secret and stops the run when `main` has moved on or its `Check` has not passed. Tag the new head and start again then; a rerun keeps the old commit. A deploy ships every merge since the live release, so `scripts/shared-check live-base` then asks two questions using [the repository check](../../.github/scripts/live-base.cjs). Cloudflare says which commit serves, also after a rollback by hand, and the database says which migrations it has. The pending migrations have to work with that code and with the new code. The deploy stops before it changes anything when they do not, when a pending `CREATE ... IF NOT EXISTS` would be skipped because the name is taken, or when production gives no clear answer.

The workflow repeats the check immediately before the deploy step. That narrows the window for drift but does not lock D1 or Worker traffic. Avoid manual changes during the release. A secret rotation can remove a version tag. The retained variable alone cannot identify the serving code. An untagged version needs a verified version-to-commit mapping or a rollback to a tagged release.

For a new unique index on an existing table, the check asks D1 whether duplicate non-null keys exist. A partial or expression index needs a separate data check. SQLite replay checks foreign keys on the migration data and cannot validate every production row.

A merged migration that production does not have can still be changed or taken out in a pull request. One that production has stays as it is. To drop or rename, first deploy code that no longer uses the name. The check in CI compares with `main` and only warns.

The deploy marks each version with its commit, as the variable `RELEASE_SHA` and as the version tag. A version that somebody uploaded by hand has no such mark. Roll back to a version from a deploy, then start again.

The database records the name of an applied migration, not its text. When a deploy stopped between its migrations and the upload, the serving code does not have that migration either. The check then accepts it only if `main` never had another text under that name. Otherwise it stops and names the file. Compare the production schema and data with each version of the file (`git log -p -- FILE`), then add `--applied FILE=BLOB` to the step in a pull request, with the blob from `git rev-parse COMMIT:FILE`. Never edit a migration after a deploy has started with it: add a new one.

A passing run sets the `deploy / production` commit status on the
deployed commit. `tools/release/deploy.mjs` generates the deployed Worker configuration; the checked-in
`workers/kofra-api/wrangler.toml` is for local development and tests only.

There is no staging run to promote, no commit to pin and no approval to wait for. A running deploy is
never cancelled. One more run can wait, and a newer one replaces it. Watch the run and the API and
console errors after a deploy, and fix forward or revert.

## Migrations

Every deploy snapshots D1 (Time Travel), applies all pending migrations, then deploys. The
migrations in `migrations/` and its `pending/` directories all apply, in that order. Because the
deploy cannot be taken back by redeploying the previous commit, a migration only expands the schema;
the `Compatibility` job in `ci.yml` warns about one that does not and names the fix, and the deploy
refuses it.

## Rollback

Revert the change on `main`, then deploy it. Migrations stay applied, which is safe because
they are additive. A new tag on `main` and a `Deploy production` run on it redeploy `main` after a variable or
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
Cleanup runs even when a check fails and verifies the account and storage counts. A re-run also
erases what its earlier attempts left, as long as `main` has not moved on. To retry the interrupted cleanup of another run, pass its
Actions run ID and attempt as `smoke_recover` on a manual `Deploy production` run. Both need the
operator token of the attempt that left the account, because its address depends on the token. With
another token, erase that account by its address with `workers/kofra-api/tools/fixture-erase.mjs`.

For a deploy using the standing fixture configuration, use a new, empty workspace with an active synthetic Owner and no storage keys or billing account.
Set `CONSOLE_SMOKE_WORKSPACE` to its ID in the environment's secrets. The API
refuses new or widened upload keys for that workspace, keeping its storage at zero bytes while the
console still reads real storage. Keep this setting enabled for the lifetime of the fixture.

Store the fixture sign-in credentials and the console's dedicated Access service token in the same
environment. After verifying the fixture, set `CONSOLE_SMOKE_REQUIRED=true` there. The
optional one-shot `TOKEN_CANARY_CONFIG` must target that workspace and uses a short-lived read-only
API token to verify storage access and revocation.
