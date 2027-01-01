const assert = require("node:assert/strict");
const { spawnSync } = require("node:child_process");
const { cpSync, mkdtempSync, rmSync, writeFileSync, readFileSync } = require("node:fs");
const { join } = require("node:path");
const { tmpdir } = require("node:os");
const { test } = require("node:test");

test("Python checks read one snapshot and refuse new baseline entries", (t) => {
  const cwd = mkdtempSync(join(tmpdir(), "python-check-"));
  t.after(() => rmSync(cwd, { recursive: true, force: true }));
  function run(command, ...args) {
    return spawnSync(command, args, { cwd, encoding: "utf8", env: { ...process.env, PYTHON_LINT_CACHE: join(cwd, "unused") } });
  }
  function git(...args) {
    const result = run("git", "-c", "user.name=test", "-c", "user.email=test", ...args);
    assert.equal(result.status, 0, result.stderr);
  }
  for (const file of ["scripts/check-python", "scripts/shared-check", ".python-check.toml", ".python-check.json", ".github/scripts/json_boundary.py"]) {
    cpSync(join(__dirname, "../..", file), join(cwd, file));
  }
  git("init", "-qb", "main");
  git("add", ".");
  git("commit", "-qm", "base");
  const check = (...args) => run("scripts/shared-check", "python", ...args);
  const write = (source) => writeFileSync(join(cwd, "reader.py"), source);
  write('answer = row["field"]');
  git("add", "reader.py");
  write('answer = row.get("field")');
  for (let attempt = 0; attempt < 2; attempt++) {
    const result = check("--staged");
    assert.equal(result.status, 1);
    assert.match(result.stderr, /unchecked read/);
  }
  git("commit", "-qm", "reader");
  assert.match(check("--tree", "HEAD").stderr, /unchecked read/);
  assert.equal(check("--staged").status, 0, "nothing staged");
  for (const expr of ['row[f"field_{key}"]', '"{0[field]}".format(row)', 'row["field"] if isinstance(row, dict) else None']) {
    write("answer = " + expr);
    assert.match(check().stderr, /unchecked read/);
  }
  const file = join(cwd, ".python-check.json");
  const original = readFileSync(file, "utf8");
  const debt = JSON.parse(original);
  debt["reader.py"] = { rules: { TID251: 1 } };
  writeFileSync(file, JSON.stringify(debt));
  assert.match(check().stderr, /debt increased/);
  writeFileSync(file, original);
  writeFileSync(join(cwd, ".github/scripts/json_boundary.py"), "# changed");
  assert.match(check().stderr, /Unexpected change/);
  assert.equal(run("scripts/shared-check", "unknown").status, 2);
  assert.equal(check("--staged", "--tree", "HEAD").status, 2);
});
