# Release runbook

How Kofra API is versioned. A merge to `main` changes nothing in production; a maintainer starts each deploy by hand (see [04_console_api_deploy.md](04_console_api_deploy.md)). `.github/workflows/release.yml` only tags and publishes a version of a commit on `main`, which may not be live yet. Nothing in it deploys. This page explains the parts a person has to know or set up once.

## Channels

| Channel | Trigger | What it produces |
| --- | --- | --- |
| nightly | Scheduled (`17 9 * * *`) or manual `nightly` | A prerelease tagged `vX.Y.Z-nightly.YYYYMMDD.N`, only when `main` is at least 20 hours and one commit past the last nightly |
| stable | Push a `vX.Y.Z` tag, or manual `stable` | The latest nightly's exact commit, labeled stable |
| preview | Manual only | An untagged draft release for any branch, never published |

Set the repository variable `PAUSE_NIGHTLY=true` to stop scheduled nightlies. Manual runs still work.

Anyone with write access may start a manual `nightly`, `stable` or `preview` run of `release.yml`; it needs no separate approval and deploys nothing.

## How a version is decided

The version comes from the tag and is stamped into the build in memory. Nothing is committed before or after the release: the tag is the version.

## One-time setup

1. Create an environment named `production` that admits only `main`, with no reviewers or wait timer. The production deploy uses it.
2. Optional: add `DISCORD_RELEASE_WEBHOOK_URL` for announcements.

## Cutting a stable release

1. Confirm the latest nightly is healthy.
2. Run the workflow with channel `stable` (or push the tag).
3. Watch the `release` job.

## Recovering

- A failed publisher is never cancelled by a newer run. Fix the cause and re-run the failed jobs.
- A release stuck as a draft holds no tag. Delete it and start again.
