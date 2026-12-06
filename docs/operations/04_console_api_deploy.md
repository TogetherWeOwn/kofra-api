# Paired console and API deploy

The protected `deploy.yml` workflow (`Deploy console and API`) builds the API Worker and the
[kofra-web](https://github.com/TogetherWeOwn/kofra-web) console into one archive, deploys it to
staging, and promotes that exact archive to production. `tools/release/deploy.mjs` generates the
deployed Worker configuration; the checked-in `workers/kofra-api/wrangler.toml` is for local
development and tests only.

## Paired API and console releases

Dispatch `deploy.yml` from `main` with `target=staging`. The stage logs the two source commits
and verifies the paired archive. Record the successful staging run ID, API commit SHA, and
`sha256:` archive digest for release review.

Dispatch production from `main` with `staging_run`, `staging_sha`, and `staging_digest` set to the
reviewed values. Production checks the staging run and archive, uses the deployment scripts from
the staged API commit, and can proceed while either repository advances. The production environment
link points to the deployed API commit. Schema-only runs link to their workflow run.

Release review records the serving API and console versions beside the staged pair. Recheck
those versions under the production lease before dispatch. If the serving pair changed, refresh
the release review. An intentional downgrade goes through the reviewed rollback procedure.

## Signed-in release checks

Set `CONSOLE_SMOKE_EPHEMERAL=true` in the protected release environment once its storage
management service supports smoke tenants. Set its dedicated console Access service token
and `CONSOLE_SMOKE_OPERATOR_TOKEN` to the bearer that matches `OPERATOR_TOKEN_SHA256`.
The release mints a test invite, signs up through the console, creates a read-only workspace,
loads the signed-in pages, and verifies a scoped API token before and after revocation.
Cleanup runs even when a check fails and verifies the account and storage counts. To retry
an interrupted cleanup, pass the previous Actions run ID and attempt as `smoke_recover`
on the next release for the same environment, with the same operator token.

For a release using the standing fixture configuration, use a new, empty workspace with an active synthetic Owner and no storage keys or billing account.
Set `CONSOLE_SMOKE_WORKSPACE` to its ID in the protected release environment's secrets. The API
refuses new or widened upload keys for that workspace, keeping its storage at zero bytes while the
console still reads real storage. Keep this setting enabled for the lifetime of the fixture.

Store the fixture sign-in credentials and the console's dedicated Access service token in the same
protected environment. After verifying the fixture, set `CONSOLE_SMOKE_REQUIRED=true` there. The
optional one-shot `TOKEN_CANARY_CONFIG` must target that workspace and uses a short-lived read-only
API token to verify storage access and revocation.
