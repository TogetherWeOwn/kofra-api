#!/usr/bin/env bash
set -euo pipefail

# Bump the version and checksum together using the release checksum file.
GITLEAKS_VERSION=8.30.1
GITLEAKS_SHA256=551f6fc83ea457d62a0d98237cbad105af8d557003051f41f3e7ca7b3f2470eb

archive="$RUNNER_TEMP/gitleaks_${GITLEAKS_VERSION}_linux_x64.tar.gz"
curl -sSfL --connect-timeout 10 --max-time 30 --retry 3 -o "$archive" \
  "https://github.com/gitleaks/gitleaks/releases/download/v${GITLEAKS_VERSION}/gitleaks_${GITLEAKS_VERSION}_linux_x64.tar.gz"
echo "${GITLEAKS_SHA256}  ${archive}" | sha256sum --check -
tar -xzf "$archive" -C "$RUNNER_TEMP" gitleaks
chmod 0755 "$RUNNER_TEMP/gitleaks"
"$RUNNER_TEMP/gitleaks" version

GITLEAKS_BIN="$RUNNER_TEMP/gitleaks"
# On pull_request use the base branch's policy AND the base
# branch's ignore file. Gitleaks reads <source>/.gitleaksignore
# from the scanned checkout (the PR branch) IN ADDITION to
# --gitleaks-ignore-path, so pinning the flag alone still lets a
# PR-added ignore silence its own scan (reproduced with 8.30.1:
# key commit + root-ignore commit exits 0 with the flag pinned
# to an empty file). Both layers below come from the base ref:
# the flag AND the working-tree file are forced to the base
# policy. The history scan reads git objects, so replacing the
# working copy hides nothing; a PR-added ignore takes effect
# only after merge — and the merge itself required this scan to
# pass first.
if [ "$GITHUB_EVENT_NAME" = pull_request ]; then
  base="refs/remotes/origin/${GITHUB_BASE_REF}"
  scratch="$(mktemp -d "$RUNNER_TEMP/gitleaks-base-policy.XXXXXX")"
  if git cat-file -e "${base}:.gitleaks.toml" 2>/dev/null; then
    git show "${base}:.gitleaks.toml" > "${scratch}/gitleaks.toml"
  else
    printf '[extend]\nuseDefault = true\n' > "${scratch}/gitleaks.toml"
  fi
  if git cat-file -e "${base}:.gitleaksignore" 2>/dev/null; then
    git show "${base}:.gitleaksignore" > "${scratch}/.gitleaksignore"
    git show "${base}:.gitleaksignore" > .gitleaksignore
  else
    : > "${scratch}/.gitleaksignore"
    rm -f .gitleaksignore
  fi
  if git diff --name-only "${base}...HEAD" -- .gitleaksignore | grep -q .; then
    echo "::warning::PR touches .gitleaksignore; it is NOT in effect for this scan (base ignore pinned). Review the ignore change itself before merge."
  fi
  "$GITLEAKS_BIN" git . --redact --verbose --exit-code 1 \
    --log-opts="--text --diff-merges=first-parent HEAD" --ignore-gitleaks-allow \
    --config "${scratch}/gitleaks.toml" \
    --gitleaks-ignore-path "${scratch}/.gitleaksignore"
else
  "$GITLEAKS_BIN" git . --redact --verbose --exit-code 1 \
    --log-opts="--text --diff-merges=first-parent HEAD" --ignore-gitleaks-allow \
    --config .gitleaks.toml
fi
