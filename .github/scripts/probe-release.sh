#!/usr/bin/env bash
# Prints the tag and commit to probe. Needs read access to repository contents and Actions.
set -euo pipefail

schedule_run=$1
if [[ ! "$schedule_run" =~ ^[0-9]+$ ]]; then
  echo "::error::Scheduled probe run ID must be numeric." >&2
  exit 1
fi

api="repos/$GH_REPO/actions"
if ! scheduled_at=$(gh api "$api/runs/$schedule_run" |
  jq -er 'select(.event == "schedule" and .head_branch == "main" and .path == ".github/workflows/onboard-probe.yml") | .created_at'); then
  echo "::error::Unable to verify scheduled probe run $schedule_run." >&2
  exit 1
fi
runs=$(gh api --paginate "$api/workflows/deploy-production.yml/runs?event=workflow_dispatch&per_page=100" |
  jq -sc '[.[].workflow_runs[] | select((.head_branch // "") | test("^production-[^/]*$"))]
    | sort_by(.updated_at, .id) | reverse')

if jq -e 'any(.[]; .status != "completed")' <<< "$runs" >/dev/null; then
  echo "::notice::A tagged production deploy is still active." >&2
  exit 0
fi

skipped_update='def skipped_update: .conclusion == "skipped" or any(.steps[]?;
  .name == "Apply the database migrations and deploy" and .conclusion == "skipped");'
candidates=$(jq -r '.[] | [.id, .head_branch, .head_sha, .updated_at, .run_attempt // 1] | @tsv' <<< "$runs")
while IFS=$'\t' read -r deploy_run tag sha deployed_at attempt; do
  [[ -n "$deploy_run" ]] || break
  if ! deploy=$(gh api "$api/runs/$deploy_run/jobs?per_page=100" |
    jq -ec '[.jobs[] | select(.name == "Deploy production")] | select(length == 1) | .[0]'); then
    echo "::error::Unable to verify the production job for run $deploy_run." >&2
    exit 1
  fi
  if jq -e "$skipped_update skipped_update" <<< "$deploy" >/dev/null; then
    if (( attempt > 1 )) && ! gh api --paginate "$api/runs/$deploy_run/jobs?filter=all&per_page=100" |
      jq -se --argjson attempt "$attempt" "$skipped_update
        [.[].jobs[] | select(.name == \"Deploy production\")] | length == \$attempt and all(.[]; skipped_update)" >/dev/null; then
      echo "::error::An earlier attempt of run $deploy_run may have changed production." >&2
      exit 1
    fi
    continue
  fi
  if ! jq -e '.conclusion == "success" and any(.steps[]; .name == "Apply the database migrations and deploy"
      and .conclusion == "success")' <<< "$deploy" >/dev/null; then
    echo "::error::Run $deploy_run may have changed production before it failed." >&2
    exit 1
  fi
  if [[ "$deployed_at" > "$scheduled_at" ]]; then
    echo "::notice::Production was deployed after this schedule started. The next schedule can probe it." >&2
    exit 0
  fi
  tag_path=$(jq -nr --arg tag "$tag" '$tag | @uri')
  tagged_sha=$(gh api "repos/$GH_REPO/commits/tags/$tag_path" | jq -er .sha)
  if [[ "$tagged_sha" != "$sha" ]]; then
    echo "::error::Production tag $tag has moved since its successful deploy." >&2
    exit 1
  fi
  printf '%s\t%s\n' "$tag" "$sha"
  exit 0
done <<< "$candidates"

echo "::notice::No production tag has a successful deploy job." >&2
