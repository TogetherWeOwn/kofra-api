#!/usr/bin/env bash
# Runs the paired console and API deploy (deploy.yml) for a release and waits for it.
#
#   release-deploy.sh staging     nightly: deploy.yml target=staging on main, which must
#                                 still be at $RELEASE_SHA (deploy.yml builds main's HEAD)
#   release-deploy.sh production  stable: promote the staging run of $RELEASE_SHA, with its
#                                 console-api-bundle artifact digest, to production
#
# Called by release.yml with GH_TOKEN (actions: write), RELEASE_SHA and GITHUB_REPOSITORY.
# deploy.yml keeps its own checks (CI and CodeQL green, reviewed staging run and digest).
set -euo pipefail

target="${1:-}"
if [[ "$target" != staging && "$target" != production ]]; then
  echo "usage: release-deploy.sh staging|production" >&2
  exit 2
fi
: "${GH_TOKEN:?GH_TOKEN is required}"
: "${GITHUB_REPOSITORY:?GITHUB_REPOSITORY is required}"
if ! [[ "${RELEASE_SHA:-}" =~ ^[a-f0-9]{40}$ ]]; then
  echo "RELEASE_SHA must be a full commit SHA" >&2
  exit 2
fi

repo="$GITHUB_REPOSITORY"
dispatch_args=(-f "target=$target")

if [[ "$target" == staging ]]; then
  main_sha="$(gh api "repos/$repo/commits/main" --jq .sha)"
  if [[ "$main_sha" != "$RELEASE_SHA" ]]; then
    echo "main moved to $main_sha after this release resolved $RELEASE_SHA; deploy.yml deploys main's HEAD, so start a new nightly." >&2
    exit 1
  fi
else
  # The newest successful deploy.yml run on main for this commit whose "Deploy staging" job passed.
  staging_run=""
  while read -r run_id; do
    [[ -n "$run_id" ]] || continue
    if gh api "repos/$repo/actions/runs/$run_id/jobs" \
      --jq 'any(.jobs[]; .name == "Deploy staging" and .conclusion == "success")' | grep -qx true; then
      staging_run="$run_id"
      break
    fi
  done < <(gh api "repos/$repo/actions/workflows/deploy.yml/runs?branch=main&event=workflow_dispatch&status=success&head_sha=$RELEASE_SHA&per_page=50" \
    --jq '.workflow_runs | sort_by(.created_at) | reverse | .[].id')
  if [[ -z "$staging_run" ]]; then
    echo "No successful staging deploy of $RELEASE_SHA found; a stable release promotes the latest nightly's staging deploy." >&2
    exit 1
  fi
  staging_digest="$(gh api "repos/$repo/actions/runs/$staging_run/artifacts?name=console-api-bundle" \
    --jq '[.artifacts[] | select(.expired == false)] | if length == 1 then .[0].digest else empty end')"
  if ! [[ "$staging_digest" =~ ^sha256:[a-f0-9]{64}$ ]]; then
    echo "Staging run $staging_run has no unexpired console-api-bundle artifact (kept 7 days); run a new nightly first." >&2
    exit 1
  fi
  echo "Promoting staging run $staging_run ($staging_digest)."
  dispatch_args+=(-f "staging_run=$staging_run" -f "staging_sha=$RELEASE_SHA" -f "staging_digest=$staging_digest")
fi

# A little before now, so runner clock skew cannot hide the new run.
started="$(date -u -d '-10 seconds' +%Y-%m-%dT%H:%M:%SZ)"
gh workflow run deploy.yml --repo "$repo" --ref main "${dispatch_args[@]}"

# The dispatch does not return the run id; take the first deploy.yml run on main created
# since the dispatch (the console-api-release concurrency group queues any other one).
run_id=""
for _ in $(seq 1 30); do
  run_id="$(gh api "repos/$repo/actions/workflows/deploy.yml/runs?branch=main&event=workflow_dispatch&created=%3E%3D$started&per_page=20" \
    --jq '.workflow_runs | sort_by(.created_at) | .[0].id // empty')"
  [[ -n "$run_id" ]] && break
  sleep 5
done
if [[ -z "$run_id" ]]; then
  echo "deploy.yml was dispatched but its run did not appear within 150 seconds." >&2
  exit 1
fi
echo "deploy.yml run: ${GITHUB_SERVER_URL:-https://github.com}/$repo/actions/runs/$run_id"
if [[ "$target" == staging ]]; then
  run_sha="$(gh api "repos/$repo/actions/runs/$run_id" --jq .head_sha)"
  if [[ "$run_sha" != "$RELEASE_SHA" ]]; then
    echo "main moved to $run_sha before the dispatch; that run deploys it, not $RELEASE_SHA. Start a new nightly." >&2
    exit 1
  fi
fi
gh run watch "$run_id" --repo "$repo" --exit-status --interval 30
