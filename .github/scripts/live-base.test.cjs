// Cloudflare's answers have the shape and the marks that a throwaway Worker gave on December 28, 2026: a changed secret keeps
// the variable and loses the tag, a rollback by hand brings the old version back with both, an upload by hand has neither.
const assert = require("node:assert/strict");
const { spawnSync } = require("node:child_process");
const { mkdirSync, mkdtempSync, rmSync, writeFileSync } = require("node:fs");
const { tmpdir } = require("node:os");
const { dirname, join } = require("node:path");
const { test } = require("node:test");
const { LEDGER, main } = require("./live-base.cjs");

const CHECK = ["node", join(__dirname, "check-migration-safety.cjs"), "{base}", "migrations/"];
const things = "migrations/0001_things.sql";
const second = "migrations/0002_second.sql";
const reads = { "app.js": "SELECT rank FROM things" };
const stopsReading = { "app.js": "SELECT id FROM things" };
const drop = { [second]: "ALTER TABLE things DROP COLUMN rank;" };

function production(t) {
  const repo = mkdtempSync(join(tmpdir(), "live-base-test-"));
  const [before, print] = [process.cwd(), console.log];
  process.chdir(repo);
  t.after(() => {
    process.chdir(before);
    rmSync(repo, { recursive: true });
  });
  const git = (...args) => {
    const done = spawnSync("git", ["-c", "user.name=t", "-c", "user.email=t", ...args], { encoding: "utf8" });
    assert.equal(done.status, 0, done.stderr);
    return done.stdout.trim();
  };
  git("init", "-qb", "main");
  const live = { serves: null, tag: true, by: "upload", applied: ["0001_things.sql"] };
  const merge = (files) => {
    for (const [path, text] of Object.entries(files)) {
      mkdirSync(dirname(path), { recursive: true });
      if (text === null) rmSync(path);
      else writeFileSync(path, `${text}\n`);
    }
    git("add", "-A");
    git("commit", "-q", "--allow-empty", "-m", "x");
    return git("rev-parse", "HEAD");
  };
  const ask = async (path, body) => {
    if (body) {
      assert.deepEqual(body, { sql: LEDGER });
      if (!live.applied) throw new Error("Cloudflare answered 400");
      return [{ results: live.applied.map((name) => ({ name })) }];
    }
    if (path.endsWith("/deployments")) {
      const shares = typeof live.serves === "string" ? { [live.serves]: 100 } : live.serves;
      const versions = Object.entries(shares).map(([version_id, percentage]) => ({ version_id, percentage }));
      return { deployments: [{ versions }, { versions: [{ version_id: "older", percentage: 100 }] }] };
    }
    const sha = path.split("/").at(-1);
    const mark = sha === "none" ? [] : [{ type: "plain_text", name: "RELEASE_SHA", text: sha }];
    return {
      number: 7,
      annotations: { "workers/triggered_by": live.by, ...(live.tag && { "workers/tag": sha }) },
      resources: { bindings: [{ type: "secret_text", name: "LAB" }, ...mark] },
    };
  };
  // What the deploy says: true, or the text of what stopped it.
  const deploy = async (...more) => {
    const said = [];
    console.log = (text) => said.push(text);
    try {
      const safe = await main(["--worker", "w", ...more, "--d1", "migrations/=db", "--", ...CHECK], live.ask ?? ask);
      return safe || said.join("\n");
    } catch (problem) {
      return problem.message;
    } finally {
      console.log = print;
      assert.equal(git("worktree", "list").split("\n").length, 1);
    }
  };
  live.serves = merge({ [things]: "CREATE TABLE things(id TEXT, rank TEXT);", ...reads });
  return { live, merge, deploy };
}
const unsafe = /0002_second\.sql.* not rollback-safe/;
const unmarked = /version 7, which no deploy marked with its commit/;

test("a pending drop waits until no serving code reads the column", async (t) => {
  const { live, merge, deploy } = production(t);
  assert.equal(await deploy(), true, "nothing is pending");
  const reader = live.serves;
  const stopped = merge(stopsReading);
  merge(drop);
  assert.match(await deploy(), unsafe, "several merges ship together");
  live.serves = stopped;
  assert.equal(await deploy(), true);
  live.serves = reader;
  assert.match(await deploy(), unsafe, "a rollback by hand brings the reader back");
  assert.match(await deploy(), unsafe, "an old run starts again");
  live.serves = { [reader]: 1, [stopped]: 99 };
  assert.match(await deploy(), unsafe, "one percent still reads it");
  live.serves = { [reader]: 0, [stopped]: 100 };
  assert.equal(await deploy(), true);
});

test("a changed secret does not hide the serving commit", async (t) => {
  const { live, merge, deploy } = production(t);
  merge({ ...stopsReading, ...drop });
  Object.assign(live, { by: "secret", tag: false });
  assert.match(await deploy(), unsafe);
});

test("a version without a certain commit stops the deploy", async (t) => {
  const { live, deploy } = production(t);
  const sha = live.serves;
  for (const by of ["upload", "secret"]) {
    Object.assign(live, { serves: "none", by, tag: false });
    assert.match(await deploy(), unmarked, by);
  }
  Object.assign(live, { serves: sha, by: "version_upload" });
  assert.match(await deploy(), unmarked, "an upload by hand kept the variable of other code");
  Object.assign(live, { serves: "main", tag: true });
  assert.match(await deploy(), unmarked, "a mark that is no commit");
  live.serves = "c".repeat(40);
  assert.match(await deploy(), /not on main/);
});

test("a known commit counts for its exact version only", async (t) => {
  const { live, merge, deploy } = production(t);
  const sha = live.serves;
  merge({ ...stopsReading, ...drop });
  Object.assign(live, { serves: "none", tag: false });
  assert.match(await deploy("--known", `none=${sha}`), unsafe);
  assert.match(await deploy("--known", `other=${sha}`), unmarked);
  assert.match(await deploy("--known", `none=${"c".repeat(40)}`), /not on main/);
});

test("the code of the deploy itself has to work with the drop", async (t) => {
  const { live, merge, deploy } = production(t);
  live.serves = merge(stopsReading);
  const shipped = merge({ ...reads, ...drop });
  const said = await deploy();
  assert.match(said, unsafe);
  for (const sha of [live.serves, shipped]) assert.ok(said.includes(`with the code of ${sha}`), "one of the two is not checked");
});

test("only the database says which migrations are applied", async (t) => {
  const { live, merge, deploy } = production(t);
  live.serves = merge(drop);
  assert.match(await deploy(), unsafe, "the live code has a migration that the database lacks");
  live.applied.push("0002_second.sql");
  assert.equal(await deploy(), true, "a deploy stopped after its migrations, or somebody rolled back past a drop");
  merge({ [second]: null });
  assert.match(await deploy(), /Production has 0002_second\.sql/, "an applied migration is gone");
  live.applied.pop();
  assert.equal(await deploy(), true, "one that no deploy applied may go");
});

test("a migration can change until it is applied", async (t) => {
  const { live, merge, deploy } = production(t);
  merge({ [second]: "ALTER TABLE things ADD COLUMN extra TEXT NOT NULL;" });
  assert.match(await deploy(), unsafe);
  merge({ [second]: "ALTER TABLE things ADD COLUMN extra TEXT;" });
  assert.equal(await deploy(), true);
  live.applied.push("0002_second.sql");
  assert.equal(await deploy(), true);
  live.serves = merge({});
  merge({ [second]: "ALTER TABLE things ADD COLUMN other TEXT;" });
  assert.match(await deploy(), /0002_second\.sql already shipped/);
});

test("a create that production would skip stops the deploy", async (t) => {
  const { merge, deploy } = production(t);
  merge({
    [second]: "CREATE TABLE old_logs(id TEXT); CREATE INDEX by_id ON old_logs(id); ALTER TABLE old_logs RENAME TO history;",
    "migrations/0004_unique.sql": "CREATE UNIQUE INDEX IF NOT EXISTS by_id ON things(id);",
  });
  assert.match(await deploy(), /0004_unique\.sql does not apply .*by_id already exists/);
  merge({ "migrations/0003_drop.sql": "DROP TABLE history;" });
  assert.equal(await deploy(), true);
});

test("no answer stops the deploy", async (t) => {
  const { live, deploy } = production(t);
  live.applied = null;
  assert.match(await deploy(), /answered 400/);
  live.applied = [];
  assert.match(await deploy(), /no migration at all/);
  for (const answer of [undefined, {}, { deployments: [] }, { deployments: [{ versions: [] }] }]) {
    live.ask = async () => answer;
    assert.notEqual(await deploy(), true, JSON.stringify(answer));
  }
  live.ask = undefined;
  live.serves = {};
  assert.match(await deploy(), /serves nothing/);
});
