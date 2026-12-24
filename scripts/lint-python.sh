#!/usr/bin/env bash
set -euo pipefail

RUFF_VERSION="0.17.8"
TY_VERSION="1.5.0"
UV_VERSION="0.13.6"

root=$(git rev-parse --show-toplevel)
cd "$root"

staged=0
tree=""
while [[ $# -gt 0 ]]; do
  case "$1" in
    --staged)
      staged=1
      shift
      ;;
    --tree)
      [[ $# -ge 2 && -n "$2" ]] || { echo "usage: $0 [--staged] [--tree <tree-ish>]" >&2; exit 2; }
      tree="$2"
      shift 2
      ;;
    *)
      echo "usage: $0 [--staged] [--tree <tree-ish>]" >&2
      exit 2
      ;;
  esac
done

sha256_check() {
  local expected="$1" file="$2"
  if command -v sha256sum >/dev/null 2>&1; then
    printf '%s  %s\n' "$expected" "$file" | sha256sum -c - >/dev/null
  else
    printf '%s  %s\n' "$expected" "$file" | shasum -a 256 -c - >/dev/null
  fi
}

sha256_file() {
  local file="$1"
  if command -v sha256sum >/dev/null 2>&1; then
    sha256sum "$file" | awk '{print $1}'
  else
    shasum -a 256 "$file" | awk '{print $1}'
  fi
}

cache_root="${PYTHON_LINT_CACHE:-${RUNNER_TEMP:-${XDG_CACHE_HOME:-$HOME/.cache}}/python-lint}"

platform_target() {
  local os arch
  os=$(uname -s)
  arch=$(uname -m)
  case "${os}_${arch}" in
    Linux_x86_64|Linux_amd64)   printf '%s\n' "x86_64-unknown-linux-gnu" ;;
    Linux_aarch64|Linux_arm64)  printf '%s\n' "aarch64-unknown-linux-gnu" ;;
    Darwin_x86_64|Darwin_amd64) printf '%s\n' "x86_64-apple-darwin" ;;
    Darwin_arm64|Darwin_aarch64) printf '%s\n' "aarch64-apple-darwin" ;;
    *) echo "unsupported platform for python lint tools: ${os}_${arch}" >&2; exit 1 ;;
  esac
}

resolve_astral_tool() {
  local tool="$1" version="$2" repo="$3"
  local target asset sha url dir bin tmp_dir
  if [[ -z "${GITHUB_ACTIONS:-}" ]] && command -v "$tool" >/dev/null 2>&1; then
    if [[ "$("$tool" --version 2>/dev/null | awk '{print $1, $2}')" == "$tool $version" ]]; then
      command -v "$tool"
      return 0
    fi
  fi
  dir="$cache_root/${tool}-${version}"
  bin="$dir/$tool"
  if [[ -x "$bin" ]] && [[ "$("$bin" --version 2>/dev/null | awk '{print $1, $2}')" == "$tool $version" ]]; then
    printf '%s\n' "$bin"
    return 0
  fi
  target=$(platform_target)
  asset="${tool}-${target}.tar.gz"
  case "${tool}_${target}" in
    ruff_x86_64-unknown-linux-gnu)  sha="eb8f0373b712c82e328f85665d1db98ca3442c7e3a7bf6ba64bc9cbaaf94d5d5" ;;
    ruff_aarch64-unknown-linux-gnu) sha="331d7d3e4a1c2f2faf54336f796c5b77f31befd57fab370b9eeec02b29c46e19" ;;
    ruff_x86_64-apple-darwin)       sha="5e195932481573e33ff329a081bf115d0f6aa551d81375810e6a23dcdedf6fb4" ;;
    ruff_aarch64-apple-darwin)      sha="4a03725c823daa642e533db3a50b8d76b11149626ec39b0bcc1ad4b356704f5b" ;;
    ty_x86_64-unknown-linux-gnu)    sha="de0fbbcdecc1de7c6afc6f27719e342786113836ee1dc493c998b5a311e95e2e" ;;
    ty_aarch64-unknown-linux-gnu)   sha="c36bc9968dcc9dd8788bd220eef0b3d988e9e160cb4326ef43fb2796466eddd2" ;;
    ty_x86_64-apple-darwin)         sha="64919a4531c11e0af258d966fd0f87cb8e9db60d708885be50be695f2dce80ca" ;;
    ty_aarch64-apple-darwin)        sha="96d7d389ffea673a1e5e2c4123a47eb59ea5726af0ffa120f9f7e3925afc2d0b" ;;
    uv_x86_64-unknown-linux-gnu)    sha="f29c3e94ffabd7e6f3ba521dba169a9b7ec12100bf3257087f0f24f6123f3645" ;;
    uv_aarch64-unknown-linux-gnu)   sha="229e194255c7958d86d56e8790d969a6f74736592133f0dfd0076f754c642c1d" ;;
    uv_x86_64-apple-darwin)         sha="63ba17fdda55ad1a230d4b37fc6017ffa10c23688c83818bd3bfdf914c652a02" ;;
    uv_aarch64-apple-darwin)        sha="60fbd5c8a1ed681845eea28d9d622fcde03c51e91a43465b64a1e17db1ed3472" ;;
    *) echo "no pinned checksum for ${tool} on ${target}" >&2; exit 1 ;;
  esac
  url="https://github.com/${repo}/releases/download/${version}/${asset}"
  mkdir -p "$dir"
  tmp_dir=$(mktemp -d "$dir/tmp.XXXXXX")
  if ! curl -fsSL --retry 3 -o "$tmp_dir/pkg.tgz" "$url" \
    || ! sha256_check "$sha" "$tmp_dir/pkg.tgz" \
    || ! tar -xzf "$tmp_dir/pkg.tgz" -C "$tmp_dir" "${tool}-${target}/${tool}"; then
    rm -rf "$tmp_dir"
    exit 1
  fi
  chmod +x "$tmp_dir/${tool}-${target}/${tool}"
  mv -f "$tmp_dir/${tool}-${target}/${tool}" "$bin"
  rm -rf "$tmp_dir"
  printf '%s\n' "$bin"
}

ensure_stdlib_venv() {
  local venv="$cache_root/stdlib-venv-3.11"
  if [[ ! -f "$venv/pyvenv.cfg" || ! -d "$venv/lib/python3.11/site-packages" ]]; then
    mkdir -p "$venv/lib/python3.11/site-packages"
    cat > "$venv/pyvenv.cfg" <<'CFG'
home = /usr/bin
include-system-site-packages = false
version = 3.11.0
CFG
  fi
  printf '%s\n' "$venv"
}

ensure_sdk_venv() {
  local workdir="$1"
  local lock="$workdir/sdk/python/uv.lock"
  local hash venv uv_bin tmp_venv lock_dir
  hash=$(sha256_file "$lock")
  venv="$cache_root/sdk-venv-${hash}"
  if [[ -f "$venv/.ready" && -f "$venv/pyvenv.cfg" ]]; then
    printf '%s\n' "$venv"
    return 0
  fi
  uv_bin=$(resolve_astral_tool "uv" "$UV_VERSION" "astral-sh/uv")
  mkdir -p "$cache_root"
  tmp_venv=$(mktemp -d "$cache_root/sdk-venv-tmp.XXXXXX")
  if ! UV_PROJECT_ENVIRONMENT="$tmp_venv" "$uv_bin" sync --locked --no-install-project --quiet --project "$workdir/sdk/python" >/dev/null; then
    rm -rf "$tmp_venv"
    exit 1
  fi
  : > "$tmp_venv/.ready"
  lock_dir="$cache_root/.sdk-venv-${hash}.lock"
  if mkdir "$lock_dir" 2>/dev/null; then
    if [[ ! -f "$venv/.ready" ]]; then
      rm -rf "$venv"
      mv "$tmp_venv" "$venv"
    else
      rm -rf "$tmp_venv"
    fi
    rmdir "$lock_dir" 2>/dev/null || true
    printf '%s\n' "$venv"
    return 0
  fi
  # Another process holds the finalization lock; return the ready temp venv or wait for $venv.
  if [[ -f "$venv/.ready" ]]; then
    rm -rf "$tmp_venv"
    printf '%s\n' "$venv"
  else
    printf '%s\n' "$tmp_venv"
  fi
}

list_py_files() {
  local workdir="$1"
  (
    cd "$workdir"
    find . \
      \( -name .git -o -name .venv -o -name .t3 -o -name .wrangler -o -name .idea \
         -o -name node_modules -o -name target -o -name __pycache__ \
         -o -name .pytest_cache -o -name .ruff_cache -o -name build -o -name dist \) -prune \
      -o -type f -name '*.py' -print
  ) | sed 's|^\./||' | LC_ALL=C sort
}

run_checks() {
  local workdir="$1"
  shift
  local ruff_bin ty_bin stdlib_venv sdk_venv
  ruff_bin=$(resolve_astral_tool "ruff" "$RUFF_VERSION" "astral-sh/ruff")
  ty_bin=$(resolve_astral_tool "ty" "$TY_VERSION" "astral-sh/ty")
  stdlib_venv=$(ensure_stdlib_venv)

  local full_mode=0
  if [[ "$#" -eq 0 || ( "$#" -eq 1 && "$1" == "." ) ]]; then
    full_mode=1
  fi

  local other_py=()
  local sdk_py=()
  local has_sdk=0
  local path

  if [[ "$full_mode" -eq 1 ]]; then
    while IFS= read -r path; do
      [[ -n "$path" ]] || continue
      case "$path" in
        sdk/python/*) has_sdk=1 ;;
        *) other_py+=("$path") ;;
      esac
    done < <(list_py_files "$workdir")
    (
      cd "$workdir"
      "$ruff_bin" check --no-cache -- .
      if [[ "${#other_py[@]}" -gt 0 ]]; then
        env -u VIRTUAL_ENV -u CONDA_PREFIX "$ty_bin" check --no-progress \
          --project "$workdir" --python "$stdlib_venv" -- "${other_py[@]}"
      fi
      if [[ "$has_sdk" -eq 1 ]]; then
        if [[ -f "$workdir/sdk/python/uv.lock" ]]; then
          sdk_venv=$(ensure_sdk_venv "$workdir")
        else
          sdk_venv="$stdlib_venv"
        fi
        env -u VIRTUAL_ENV -u CONDA_PREFIX "$ty_bin" check --no-progress \
          --project "$workdir" --python "$sdk_venv" -- sdk/python
      fi
    )
    return 0
  fi

  for path in "$@"; do
    case "$path" in
      sdk/python/*) sdk_py+=("$path") ;;
      *) other_py+=("$path") ;;
    esac
  done

  (
    cd "$workdir"
    "$ruff_bin" check --no-cache -- "$@"
    if [[ "${#other_py[@]}" -gt 0 ]]; then
      env -u VIRTUAL_ENV -u CONDA_PREFIX "$ty_bin" check --no-progress \
        --project "$workdir" --python "$stdlib_venv" -- "${other_py[@]}"
    fi
    if [[ "${#sdk_py[@]}" -gt 0 ]]; then
      if [[ -f "$workdir/sdk/python/uv.lock" ]]; then
        sdk_venv=$(ensure_sdk_venv "$workdir")
      else
        sdk_venv="$stdlib_venv"
      fi
      env -u VIRTUAL_ENV -u CONDA_PREFIX "$ty_bin" check --no-progress \
        --project "$workdir" --python "$sdk_venv" -- "${sdk_py[@]}"
    fi
  )
}

if [[ "$staged" -eq 0 ]]; then
  run_checks "$root" .
  exit 0
fi

if [[ -z "$tree" ]]; then
  tree=$(git write-tree)
fi

changed_py=()
config_changed=0

collect_changed() {
  if git rev-parse --verify -q HEAD >/dev/null 2>&1; then
    git diff-tree -r --no-commit-id --name-only --diff-filter=ACMR -z HEAD "$tree"
  else
    git ls-tree -r --name-only -z "$tree"
  fi
}

while IFS= read -r -d '' path; do
  case "$path" in
    ruff.toml|ty.toml|scripts/lint-python.sh|sdk/python/pyproject.toml|sdk/python/uv.lock)
      config_changed=1
      ;;
    *.py)
      changed_py+=("$path")
      ;;
  esac
done < <(collect_changed)

if [[ "$config_changed" -eq 0 && "${#changed_py[@]}" -eq 0 ]]; then
  exit 0
fi

copy=$(git rev-parse --absolute-git-dir)/python-lint-staged
mkdir -p "$copy"
GIT_INDEX_FILE="$copy.index" git --work-tree="$copy" read-tree --reset -u "$tree"

if [[ "$config_changed" -eq 1 ]]; then
  run_checks "$copy" .
else
  run_checks "$copy" "${changed_py[@]}"
fi
