const assert = require("node:assert/strict");
const { execFileSync, spawnSync } = require("node:child_process");
const {
  copyFileSync,
  mkdirSync,
  mkdtempSync,
  rmSync,
  writeFileSync,
} = require("node:fs");
const { tmpdir } = require("node:os");
const { join, resolve } = require("node:path");
const { test } = require("node:test");

const ROOT = resolve(__dirname, "../..");
const SCRIPT = join(ROOT, "scripts", "lint-python.sh");
const RUFF_TOML = join(ROOT, "ruff.toml");
const SWEEP_SCRIPT = join(ROOT, ".github", "scripts", "test_site_sweep.py");

const SYNTHETIC_TY_TOML = `[environment]
python-version = "3.11"
python-platform = "linux"
extra-paths = [".github/scripts"]
`;

function runLint(cwd, args = []) {
  return spawnSync("bash", ["scripts/lint-python.sh", ...args], {
    cwd,
    encoding: "utf8",
  });
}

function git(cwd, args) {
  return execFileSync("git", args, { cwd, encoding: "utf8" }).trim();
}

function makeSyntheticRepo(files) {
  const dir = mkdtempSync(join(tmpdir(), "py-lint-test-"));
  git(dir, ["init", "-q", "-b", "main"]);
  git(dir, ["config", "user.email", "test@example.com"]);
  git(dir, ["config", "user.name", "Test"]);
  git(dir, ["config", "commit.gpgsign", "false"]);
  mkdirSync(join(dir, "scripts"), { recursive: true });
  mkdirSync(join(dir, ".github", "scripts"), { recursive: true });
  copyFileSync(SCRIPT, join(dir, "scripts", "lint-python.sh"));
  copyFileSync(RUFF_TOML, join(dir, "ruff.toml"));
  writeFileSync(join(dir, "ty.toml"), SYNTHETIC_TY_TOML, "utf8");
  copyFileSync(
    SWEEP_SCRIPT,
    join(dir, ".github", "scripts", "test_site_sweep.py"),
  );
  for (const [relPath, content] of Object.entries(files)) {
    const absPath = join(dir, relPath);
    mkdirSync(resolve(absPath, ".."), { recursive: true });
    writeFileSync(absPath, content, "utf8");
  }
  git(dir, ["add", "."]);
  git(dir, ["commit", "-q", "-m", "init"]);
  return dir;
}

const GOOD_PROBE = `from __future__ import annotations

from collections.abc import Sequence
from dataclasses import dataclass
import json
from test_site_sweep import expect_object, require_nullable_int, require_str


def decode_json(raw: str) -> object:
    return json.loads(raw)


@dataclass(frozen=True)
class PageSummary:
    name: str
    total_count: int | None


def parse_summary(raw: str) -> PageSummary:
    row = expect_object(decode_json(raw), label="summary row")
    return PageSummary(
        name=require_str(row, "name", label="summary row", non_empty=True),
        total_count=require_nullable_int(row, "total_count", label="summary row"),
    )


def collect_totals(rows: Sequence[PageSummary]) -> list[int]:
    return [row.total_count for row in rows if row.total_count is not None]
`;

const BAD_3580_PROBE = `from __future__ import annotations

from dataclasses import dataclass
import json
from test_site_sweep import expect_object, require_str


def decode_json(raw: str) -> object:
    return json.loads(raw)


@dataclass(frozen=True)
class PageSummary:
    name: str
    total_count: int | None


def parse_summary(raw: str) -> PageSummary:
    row = expect_object(decode_json(raw), label="summary row")
    return PageSummary(
        name=require_str(row, "name", label="summary row", non_empty=True),
        total_count=row.get("total_count"),
    )
`;

const BAD_RAW_JSON_SUBSCRIPT = `import json


def decode_json(raw: str) -> object:
    return json.loads(raw)


def read_total_count(raw: str) -> object:
    data = decode_json(raw)
    return data["total_count"]
`;

const BAD_RUFF_BUG = `import subprocess


def unsafe_gate() -> bool:
    out = subprocess.run(["true"], capture_output=True)
    return out.returncode == 0
`;

test("repository passes pinned ruff and ty checks", () => {
  const res = runLint(ROOT);
  assert.equal(res.status, 0, `${res.stdout}\n${res.stderr}`);
});

test("test_site_sweep boundary unit tests pass", () => {
  const res = spawnSync(
    "python3",
    [
      "-B",
      "-m",
      "unittest",
      "discover",
      "-s",
      join(ROOT, ".github", "scripts", "tests"),
      "-p",
      "test_*.py",
    ],
    {
      cwd: ROOT,
      encoding: "utf8",
      env: { ...process.env, PYTHONPATH: join(ROOT, ".github", "scripts") },
    },
  );
  assert.equal(res.status, 0, `${res.stdout}\n${res.stderr}`);
});

test("staged check refuses #3580 missing-key pattern, unparsed JSON indexing, and ruff bug", () => {
  const dir = makeSyntheticRepo({ ".github/scripts/probe.py": GOOD_PROBE });
  try {
    writeFileSync(
      join(dir, ".github", "scripts", "probe.py"),
      BAD_3580_PROBE,
      "utf8",
    );
    git(dir, ["add", ".github/scripts/probe.py"]);
    const res3580 = runLint(dir, ["--staged"]);
    assert.notEqual(
      res3580.status,
      0,
      "expected #3580 row.get('total_count') to be refused by ty",
    );
    assert.match(res3580.stdout + res3580.stderr, /invalid-argument-type/);

    writeFileSync(
      join(dir, ".github", "scripts", "probe.py"),
      BAD_RAW_JSON_SUBSCRIPT,
      "utf8",
    );
    git(dir, ["add", ".github/scripts/probe.py"]);
    const resRaw = runLint(dir, ["--staged"]);
    assert.notEqual(
      resRaw.status,
      0,
      "expected raw decode_json subscript to be refused by ty",
    );
    assert.match(resRaw.stdout + resRaw.stderr, /not-subscriptable/);

    writeFileSync(
      join(dir, ".github", "scripts", "probe.py"),
      BAD_RUFF_BUG,
      "utf8",
    );
    git(dir, ["add", ".github/scripts/probe.py"]);
    const resRuff = runLint(dir, ["--staged"]);
    assert.notEqual(
      resRuff.status,
      0,
      "expected unchecked subprocess.run to be refused by ruff",
    );
    assert.match(resRuff.stdout + resRuff.stderr, /PLW1510/);
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
});

test("staged check inspects only staged contents and completes under 3 seconds", () => {
  const dir = makeSyntheticRepo({ ".github/scripts/probe.py": GOOD_PROBE });
  try {
    // Unstaged broken edit must not fail a staged clean edit.
    writeFileSync(
      join(dir, ".github", "scripts", "probe.py"),
      `${GOOD_PROBE}\n`,
      "utf8",
    );
    git(dir, ["add", ".github/scripts/probe.py"]);
    writeFileSync(
      join(dir, ".github", "scripts", "probe.py"),
      BAD_3580_PROBE,
      "utf8",
    );
    const t0 = performance.now();
    const resClean = runLint(dir, ["--staged"]);
    const elapsedMs = performance.now() - t0;
    assert.equal(resClean.status, 0, `${resClean.stdout}\n${resClean.stderr}`);
    assert.ok(
      elapsedMs < 3000,
      `staged check took ${elapsedMs.toFixed(1)} ms (>= 3000 ms)`,
    );

    // Unstaged clean edit must not hide a staged bug.
    git(dir, ["add", ".github/scripts/probe.py"]);
    writeFileSync(
      join(dir, ".github", "scripts", "probe.py"),
      GOOD_PROBE,
      "utf8",
    );
    const resDirty = runLint(dir, ["--staged"]);
    assert.notEqual(
      resDirty.status,
      0,
      "staged bug must still fail even when working tree is clean",
    );
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
});
