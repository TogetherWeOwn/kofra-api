#!/usr/bin/env python3
"""Fast, affected-area checks for the commits Git is about to send."""

import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile

def git(*args):
    return subprocess.check_output(("git", *args))


def paths(*args):
    return [os.fsdecode(path) for path in git(*args).split(b"\0") if path]


def check(*args, **kwargs):
    print("pre-push:", *(arg if arg.isprintable() else repr(arg) for arg in args), flush=True)
    subprocess.run(args, check=True, **kwargs)


def scan_commits(base, revision):
    # Use the base policy, as CI does. Scan patches per commit so a secret
    # introduced and then deleted in the same push still fails.
    with tempfile.TemporaryDirectory(prefix="kofra-pre-push-") as directory:
        policy = Path(directory)
        for name in (".gitleaks.toml", ".gitleaksignore"):
            entry = git("ls-tree", "--name-only", base, "--", name)
            fallback = b"[extend]\nuseDefault = true\n" if name.endswith(".toml") else b""
            contents = git("show", f"{base}:{name}") if entry else fallback
            (policy / name).write_bytes(contents)
        # Gitleaks also loads an ignore file from its git source directory.
        # Point it at the Git directory so it cannot load the branch's file.
        source = os.fsdecode(git("rev-parse", "--absolute-git-dir").strip())
        check(
            "gitleaks", "git", source, "--redact", "--no-banner", "--verbose",
            "--ignore-gitleaks-allow", f"--config={policy / '.gitleaks.toml'}",
            f"--gitleaks-ignore-path={policy / '.gitleaksignore'}",
            f"--log-opts=--text --diff-merges=first-parent {revision}",
        )



HOOK_PATHS = {".github/scripts/potato.py", ".github/scripts/potato.sh",
              ".github/scripts/test-pre-push.py"}
WORKFLOWS = ".github/workflows/"
ACTIONS = ".github/actions/"
ACTIONLINT_CONFIG = {".github/actionlint.yaml", ".github/actionlint.yml"}
PNPM_INPUTS = {"package.json", "pnpm-lock.yaml", "pnpm-workspace.yaml", ".npmrc", ".node-version"}


def workflow_file(path):
    return path.startswith(WORKFLOWS) and Path(path).suffix in {".yml", ".yaml"}


def check_workflows(changed, head):
    workflows = sorted(path for path in changed if workflow_file(path))
    actions = any(path.startswith(ACTIONS) for path in changed)
    if not workflows and not actions and not changed & ACTIONLINT_CONFIG:
        return
    # Local actions, deleted workflows and lint configuration can affect
    # callers. Lint those callers as well when the checked-in definition moves.
    if actions or changed & ACTIONLINT_CONFIG or any(not Path(path).is_file() for path in workflows):
        workflows = [path for path in paths("ls-tree", "-r", "--name-only", "-z", head,
                                           "--", WORKFLOWS) if workflow_file(path)]
    if workflows:
        # Match the syntax and expression checks in the hosted workflow.
        check("actionlint", "-shellcheck=", "-pyflakes=", *workflows)
    manifests = [path for path in paths("ls-tree", "-r", "--name-only", "-z", head,
                                       "--", ACTIONS)
                 if Path(path).name in {"action.yml", "action.yaml"}] if actions else []
    if workflows or manifests:
        check("zizmor", "--offline", "--no-config", "--no-ignores", "--strict-collection",
              "--persona=auditor", *workflows, *manifests)


def check_hook(changed):
    for path in sorted(changed):
        if path.startswith(".githooks/") and Path(path).is_file():
            check("sh", "-n", path)
    if changed & HOOK_PATHS or any(path.startswith(".githooks/") for path in changed):
        check(sys.executable, "-I", ".github/scripts/test-pre-push.py")


def pnpm(*args, **kwargs):
    env = dict(os.environ, npm_config_offline="true", WRANGLER_SEND_METRICS="false")
    check("pnpm", *args, env=env, **kwargs)


def refresh_dependencies(changed):
    if changed & PNPM_INPUTS or any(Path(path).name == "package.json" for path in changed):
        pnpm("install", "--offline", "--frozen-lockfile", "--ignore-scripts")


CARGO = ("--locked", "--offline")
CARGO_INPUTS = {"Cargo.toml", "Cargo.lock", "rust-toolchain.toml", "rust-toolchain"}
RUST_DIRS = ("crates/", "workers/kofra-api/", "xtask/")
CONTRACT_DIRS = ("openapi/", "errors/", "registry/", "generated/")
WORKER = "kofra-api-worker"


def rust_input(path):
    return Path(path).suffix in {".rs", ".toml", ".sql", ".hex"} or "/fixtures/" in path


def rust_checks(changed):
    shared = changed & CARGO_INPUTS or any(path.startswith((".cargo/", "vendor/"))
                                           for path in changed)
    contract = any(path.startswith(CONTRACT_DIRS) for path in changed)
    schema = any(path.startswith("migrations/") and path.endswith(".sql") for path in changed)
    rust_paths = {path for path in changed if path.startswith(RUST_DIRS) and rust_input(path)}
    if not (shared or contract or schema or rust_paths):
        return

    metadata = json.loads(subprocess.check_output(
        ("cargo", "metadata", *CARGO, "--format-version=1", "--no-deps")
    ))
    packages = [pkg for pkg in metadata["packages"] if pkg["id"] in metadata["workspace_members"]]
    selected = {
        pkg["name"] for pkg in packages
        if shared or any(path.startswith(
            Path(pkg["manifest_path"]).parent.relative_to(Path.cwd()).as_posix() + "/"
        ) for path in rust_paths)
    }
    if contract:
        selected.update(("kofra-api-types", "xtask"))
    if schema:
        selected.add("kofra-store")
    if not selected:
        return
    fmt = [arg for pkg in sorted(selected) for arg in ("-p", pkg)]
    check("cargo", "fmt", *fmt, "--", "--check")
    if "xtask" in selected:
        check("cargo", "run", *CARGO, "-q", "-p", "xtask", "--", "check")

    # Check affected consumers as well as edited crates.
    affected = set(selected)
    while True:
        consumers = {
            pkg["name"] for pkg in packages
            if any(dep.get("path") and dep["name"] in affected for dep in pkg["dependencies"])
        }
        if consumers <= affected:
            break
        affected.update(consumers)
    native = [arg for pkg in sorted(affected) for arg in ("-p", pkg)]
    check("cargo", "clippy", *CARGO, *native, "--all-targets", "--", "-D", "warnings")
    if WORKER in affected:
        target = ("--lib", "--target", "wasm32-unknown-unknown")
        check("cargo", "check", *CARGO, "-p", WORKER, *target)
        wasm_packages = affected & {WORKER, "kofra-account", "kofra-api-core", "kofra-api-types",
                                    "kofra-store"}
        wasm = [arg for pkg in sorted(wasm_packages) for arg in ("-p", pkg)]
        check("cargo", "clippy", *CARGO, *wasm, *target, "--", "-D", "warnings")

    for pkg in packages:
        for target in pkg["targets"]:
            path = Path(target["src_path"]).relative_to(Path.cwd()).as_posix()
            if "test" in target["kind"] and path in rust_paths and Path(path).is_file():
                check("cargo", "test", *CARGO, "-p", pkg["name"], "--test", target["name"])


NODE_TEST_AREAS = {
    # Every setup-go step pins the go.mod release exactly (tools/ci/go-pins.mjs).
    ".github/workflows/": ("go-pins",),
    ".github/actions/": ("go-pins",),
    "sdk/go/go.mod": ("go-pins",),
    ".github/workflows/ci.yml": ("ci-routing",),
    ".github/workflows/gitleaks.yml": ("ci-routing",),
    ".github/workflows/release.yml": ("release", "release-promotion", "request-log"),
    "tools/build.mjs": ("catalogue", "contract"),
    "tools/mock/": ("contract", "mock", "registry", "sdk-generate"),
    "tools/f7/": ("f7",),
    "tools/release/billing.mjs": ("billing", "release", "pricing-calc", "stripe-provision"),
    "tools/release/deploy.mjs": ("release", "release-promotion"),
    "tools/release/signup.mjs": ("release",),
    "tools/release/fixture-smoke.mjs": ("fixture-erase-script", "fixture-smoke", "onboard-probe"),
    "tools/release/pricing.mjs": ("pricing-calc",),
    "tools/sdk/": ("sdk-generate",),
    "workers/kofra-api/cost-telemetry/": ("cost-telemetry", "spend-alert"),
    "workers/kofra-api/entry.mjs": ("credential-epoch", "request-log"),
    "workers/kofra-api/src/billing/": ("billing", "release"),
    "workers/kofra-api/src/billing/usage.rs": ("meter-rollout-report",),
    "workers/kofra-api/src/cost_samples/": ("cost-telemetry",),
    "workers/kofra-api/src/lib.rs": ("meter-rollout-report",),
    "workers/kofra-api/tools/fixture-erase.mjs": ("fixture-erase-script",),
    "workers/kofra-api/tools/invite.mjs": ("invite-script",),
    "migrations/": ("billing", "schema"),
    "migrations/pending/cost-telemetry/": ("cost-telemetry", "release"),
    "test/fixtures/billing.mjs": ("billing", "release"),
    "test/fixtures/cost-telemetry/": ("cost-telemetry",),
    "test/fixtures/pricing/": ("pricing-calc",),
}


def node_test_names(changed):
    tests = {
        Path(path).stem.removesuffix(".test") for path in changed
        if path.startswith(("test/", "tools/", "scripts/", "workers/kofra-api/"))
        and Path(path).suffix == ".mjs"
    }
    for area, names in NODE_TEST_AREAS.items():
        if area in changed or (area.endswith("/") and any(path.startswith(area) for path in changed)):
            tests.update(names)
    if any(path.startswith(CONTRACT_DIRS) for path in changed):
        tests.update(("catalogue", "contract", "mock", "registry", "sdk-generate"))
    if changed & PNPM_INPUTS:
        tests.update(("catalogue", "contract", "mock", "registry"))
    return tests


def check_project(changed, head):
    rust_checks(changed)
    contract = any(path.startswith(CONTRACT_DIRS) for path in changed)
    sdk = contract or changed & PNPM_INPUTS or any(
        path.startswith(("sdk/typescript/", "tools/sdk/")) for path in changed
    )
    tests = node_test_names(changed)
    refresh_dependencies(changed)
    if contract or "tools/build.mjs" in changed:
        pnpm("run", "build:check")
    matching = [path for path in paths("ls-tree", "-r", "--name-only", "-z", head, "test/")
                if path.endswith(".test.mjs") and Path(path).name.removesuffix(".test.mjs") in tests]
    if matching:
        pnpm("exec", "node", "--test", *matching)
    if contract or any(path.startswith(("sdk/", "tools/sdk/")) for path in changed):
        check_sdk_drift()
    if sdk:
        pnpm("--filter", "@kofra/sdk", "--fail-if-no-match", "run", "check")
        pnpm("--filter", "@kofra/sdk", "--fail-if-no-match", "test")


def check_sdk_drift():
    # The sdk CI job regenerates the SDKs and the CLI table and fails on any
    # difference. The tree is clean here, so any change is drift.
    try:
        pnpm("exec", "node", "tools/sdk/generate.mjs")
    except (OSError, subprocess.CalledProcessError):
        # The generator deletes its outputs before regenerating them. Put the
        # committed files back so a failed run (no uv or go) leaves no damage.
        git("restore", "--source=HEAD", "--staged", "--worktree", "--", "sdk/")
        git("clean", "-fdq", "--", "sdk/")
        raise
    drift = git("status", "--porcelain", "--untracked-files=normal").decode().strip()
    if drift:
        raise ValueError("SDK generation changed these files; review and commit them:\n" + drift)


def area(path):
    # A crate, worker, SDK or tool directory, or else the file itself.
    # Migrations are numbered in merge order, so they form one area.
    parts = Path(path).parts
    if parts[0] == "migrations":
        return "migrations"
    return "/".join(parts[:2]) if len(parts) > 2 else path


def check_base(base, changed):
    # Two PRs that each pass on their own base can break main together when
    # both touch the same code (#147 and #152 left an import unused). Reject
    # the push when main has moved on in the same area. This compares with the
    # last fetched origin/main; --prereview fetches first.
    main_changed = paths("diff", "--no-renames", "--name-only", "-z", base,
                         "refs/remotes/origin/main")
    overlap = sorted({area(path) for path in changed} & {area(path) for path in main_changed})
    if overlap:
        raise ValueError("origin/main changed " + ", ".join(overlap) + " since this branch's "
                         "base. Rebase onto origin/main so checks run on the combined code.")


def check_size(revision):
    # GitHub rejects files over 100 MiB. Check all blobs introduced by the
    # update, including a large file added and removed before the final tree.
    objects = git("rev-list", "--objects", "--no-object-names", revision)
    sizes = subprocess.check_output(
        ("git", "cat-file", "--batch-check=%(objectname) %(objecttype) %(objectsize)"),
        input=objects,
    )
    for entry in sizes.splitlines():
        oid, kind, size = entry.split()
        if kind == b"blob" and int(size) > 100 * 1024 * 1024:
            raise ValueError(f"Git blob {oid.decode()} exceeds GitHub's 100 MiB limit")


def prereview():
    # Run by t3-prereview-check before a review is requested: the pushed head
    # must still build together with the current main.
    if git("status", "--porcelain", "--untracked-files=normal"):
        raise ValueError("Commit and push local changes before requesting a review.")
    check("git", "fetch", "--quiet", "origin", "+refs/heads/main:refs/remotes/origin/main")
    head = git("rev-parse", "HEAD").decode().strip()
    base = git("merge-base", "refs/remotes/origin/main", head).decode().strip()
    check_base(base, set(paths("diff", "--no-renames", "--name-only", "-z", base, head)))
    if not Path("node_modules/yaml").is_dir():
        # A worktree cleanup can remove node_modules; restore it from the lockfile.
        pnpm("install", "--offline", "--frozen-lockfile", "--ignore-scripts")
    check("node", "tools/ci/go-pins.mjs")
    print(f"pre-review: passed at {head[:12]}", flush=True)


def main():
    if sys.argv[1:] == ["--prereview"]:
        return prereview()
    remote, url = sys.argv[1:]
    updates = [line.split() for line in sys.stdin if line.strip()]
    tips = {local for _, local, _, _ in updates if local.strip("0")}
    if not tips:
        return
    head = git("rev-parse", "HEAD").decode().strip()
    if any(git("rev-parse", tip + "^{commit}").decode().strip() != head for tip in tips):
        raise ValueError("Check out each ref being pushed so checks can run against its committed tree.")
    if git("status", "--porcelain", "--untracked-files=normal"):
        raise ValueError("Commit or stash local changes before pushing.")
    # Use the PR's whole patch on every update, including the first branch push.
    base = git("merge-base", "refs/remotes/origin/main", head).decode().strip()
    changed = set()
    # If pushing directly to main, the old advertised tip is also a base.
    ranges = {base}
    for _, local, target, previous in updates:
        if local.strip("0") and target == "refs/heads/main" and previous.strip("0"):
            ranges.add(git("merge-base", previous, head).decode().strip())
    for start in sorted(ranges):
        check("git", "diff", "--check", start, head)
        changed.update(paths("diff", "--no-renames", "--name-only", "-z", start, head))
    origin = os.fsdecode(git("remote", "get-url", "origin").strip())
    revisions = {f"{start}..{head}" for start in ranges}
    if url != origin:
        # Cached origin refs say nothing about a mirror or other push URL.
        # Use the advertised old commit when known. A new endpoint can receive
        # the entire reachable history, so scan it when no old tip is known.
        revisions = set()
        for _, local, _, previous in updates:
            if not local.strip("0"):
                continue
            known = previous.strip("0") and subprocess.run(
                ("git", "cat-file", "-e", previous + "^{commit}"), check=False
            ).returncode == 0
            revisions.add(f"{previous}..{head}" if known else head)
        if head in revisions:
            revisions = {head}
    for revision in sorted(revisions):
        check_size(revision)
        scan_commits(base, revision)
    check_base(base, changed)
    check_workflows(changed, head)
    check_hook(changed)
    check_project(changed, head)
    if git("rev-parse", "HEAD").decode().strip() != head or git("status", "--porcelain"):
        raise ValueError("The worktree changed during checks. Retry the push from the original clean tree.")
    print(f"pre-push: passed for {remote} at {head[:12]}", flush=True)


if __name__ == "__main__":
    try:
        main()
    except (OSError, ValueError, subprocess.CalledProcessError) as error:
        sys.exit(f"pre-push: {error}")
