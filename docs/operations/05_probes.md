# Probes

## Onboarding probe

The `Onboarding probe` workflow (`tools/release/onboard-probe.mjs`) probes production every six
hours. The scheduler on `main` dispatches both probes with three onboarding samples on the tag
from the last successful [production deploy](04_console_api_deploy.md). The scheduled probes check
the release again before their production jobs start. A deploy in progress or one that completed
after the schedule started prevents that schedule from running. A deploy that failed during or
after the production update can leave production on a different version. The probe reports the
failed deploy and waits for a successful release. To recover a missed scheduled probe after
checking the serving version, use a fresh dispatch with `check=both` and `samples=3`. Leave
`schedule_run` empty. Neither a full rerun nor a [partial job rerun](https://docs.github.com/en/actions/how-tos/manage-workflow-runs/re-run-workflows-and-jobs)
can dispatch the scheduled probe again or reuse an earlier release check. Use a fresh manual
dispatch for cleanup too. Start on-demand probes on a `production-*` tag for production and
on `main` for staging. Onboarding runs when `CONSOLE_SMOKE_EPHEMERAL=true`. It uses the same settings as the
release fixture smoke. Each sample mints a test invite, opens the link, signs up, waits for the
workspace, creates a read-only API token and requests the bucket list. The run summary reports
p50, p95 and max for both elapsed time from opening the invite link and time in each phase. It
measures response headers and the first body byte separately. The run fails when the p95 from
opening the invite link to the first body byte exceeds `ONBOARD_PROBE_BUDGET_MS` (60 s when unset).
A separate cleanup job, with its own time limit, erases anything left. To retry an interrupted
cleanup, pass the earlier run ID and attempt as `recover`. Test fixtures have zero storage quota, so this measures the API
bucket-list response. Measuring time to the first S3 object byte requires an upload-capable fixture.

For the marketing and billing event baseline, see the [self-serve funnel readback](conversion-report.md).

## S3 first-byte probe

The S3 check in the `Onboarding probe` workflow measures the signed public S3 path from a GitHub-hosted
runner every six hours and on demand with `check=s3` or `check=both`, when `S3_TTFB_PROBE_ENABLED=true`.
Each run uploads synthetic bytes, checks the bytes returned by a full GET, deletes the object,
and verifies that a signed HEAD returns 404. The Actions summary and structured log report PUT response
headers, GET response headers, and the first GET body byte in milliseconds. This is a read immediately
after a write, so it measures the newly written object path.

Use an operator-managed tenant reserved for synthetic storage probes in each environment. Provision
a dedicated, empty bucket for this check through the existing storage management tools. Name it
`kofra-s3-probe-<environment>-<random-suffix>` with 8 to 24 lowercase alphanumeric characters in the
suffix. Create one S3 key with a single read-write grant on that bucket. Verify signed access to
the new bucket and verify that the key cannot access another existing bucket. Keep the key ID and secret in
`S3_TTFB_PROBE_KEY_ID` and `S3_TTFB_PROBE_KEY_SECRET` in the corresponding protected GitHub environment.
Set `S3_TTFB_PROBE_BUCKET` and `S3_TTFB_PROBE_ENDPOINT` there and enable sampling with
`S3_TTFB_PROBE_ENABLED=true` after staging verification and production release approval.

The workflow serializes runs per environment and only writes the reserved key `lanes/s3ttfbprobe/sample`.
It verifies cleanup before each sample and in a separate recovery job after failed or timed-out runs.
The cleanup readback verifies that the sample is absent through S3. Before enabling recurring samples,
verify that the gateway can reclaim retired backing data for this bucket. A successful S3 deletion
can leave retired data and catalogue records behind.
To retire the fixture, turn off sampling, let the active run finish, and dispatch the workflow with
`check=s3-cleanup`. After the cleanup readback, revoke the S3 key and remove both secrets. Retire the
bucket through the storage management tools once the gateway confirms its catalogue records are gone.

## Billing dunning probe

The `Billing dunning probe` workflow proves in Stripe test mode that one subscription dunning episode
gives one payment-failure notice on staging. It runs by hand, on staging only, with billing enabled
there first ([billing go-live](billing-go-live.md)).

## Test site sweep

The `Test site sweep` workflow runs hourly and deletes expired test-site Workers and D1 databases
whose pull request is merged or closed (`.github/scripts/test_site_sweep.py`).
