// Cloudflare's answers have the shape and the marks that a throwaway Worker gave on December 28, 2026: a changed secret keeps
// the variable and loses the tag, a rollback by hand brings the old version back with both, an upload by hand has neither.
const assert = require("node:assert/strict");
const { spawnSync } = require("node:child_process");
const { mkdirSync, mkdtempSync, rmSync, writeFileSync } = require("node:fs");
const { tmpdir } = require("node:os");
const { dirname, join } = require("node:path");
const { test } = require("node:test");
const { LEDGER, SCHEMA, main } = require("./live-base.cjs");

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
      if (body.sql === SCHEMA) {
        if (live.onSchema) await live.onSchema();
        const sql = live.schema ?? "CREATE TABLE things(id TEXT, rank TEXT)";
        return [{ success: true, results: [{ type: "table", name: "things", tbl_name: "things", sql }] }];
      }
      if (body.sql.startsWith("SELECT 1 AS duplicate")) {
        live.probe = body.sql;
        return [{ success: true, results: live.duplicates ? [{ duplicate: 1 }] : [] }];
      }
      assert.deepEqual(body, { sql: LEDGER });
      if (!live.applied) throw new Error("Cloudflare answered 400");
      return [{ success: true, results: live.applied.map((name) => ({ name })) }];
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
  return { live, merge, deploy, blob: (path) => git("rev-parse", `HEAD:${path}`) };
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

test("a secret rotation requires a verified version when the tag was lost", async (t) => {
  const { live, merge, deploy } = production(t);
  merge({ ...stopsReading, ...drop });
  Object.assign(live, { by: "secret", tag: false });
  assert.match(await deploy(), unmarked);
  assert.match(await deploy("--known", live.serves + "=" + live.serves), unsafe);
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
  assert.match(await deploy("--known", "none=main"), /full commit ID/);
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
  live.schema = "CREATE TABLE things(id TEXT)";
  assert.equal(await deploy(), true, "a deploy stopped after its migrations, or somebody rolled back past a drop");
  merge({ [second]: null });
  assert.match(await deploy(), /Production has 0002_second\.sql/, "an applied migration is gone");
  live.applied.pop();
  live.schema = undefined;
  assert.equal(await deploy(), true, "one that no deploy applied may go");
});

test("a migration can change until it is applied", async (t) => {
  const { live, merge, deploy } = production(t);
  merge({ [second]: "ALTER TABLE things ADD COLUMN extra TEXT NOT NULL;" });
  assert.match(await deploy(), unsafe);
  merge({ [second]: "ALTER TABLE things ADD COLUMN extra TEXT;" });
  assert.equal(await deploy(), true);
  live.applied.push("0002_second.sql");
  live.schema = "CREATE TABLE things(id TEXT, rank TEXT, extra TEXT)";
  live.serves = merge({});
  assert.equal(await deploy(), true);
  merge({ [second]: "ALTER TABLE things ADD COLUMN other TEXT;" });
  assert.match(await deploy(), /do not reproduce the D1 schema/);
  live.schema = "CREATE TABLE things(id TEXT, rank TEXT, other TEXT)";
  assert.match(await deploy(), /had .* versions/);
});

// The database has the name of a migration, and the serving code is older than that migration.
test("a deploy that stopped after its migrations does not hide what they were", async (t) => {
  const { live, merge, deploy, blob } = production(t);
  const adds = (column) => ({ [second]: `ALTER TABLE things ADD COLUMN ${column} TEXT;` });
  const unclear = /0002_second\.sql had 2 versions/;
  merge(adds("extra"));
  live.applied.push("0002_second.sql");
  live.schema = "CREATE TABLE things(id TEXT, rank TEXT, extra TEXT)";
  const first = blob(second);
  assert.equal(await deploy(), true, "the same commit again");
  merge({ "app.js": "SELECT extra FROM things" });
  assert.equal(await deploy(), true, "a later commit with the same migration");
  merge({ ...adds("other"), "app.js": "SELECT other FROM things" });
  assert.match(await deploy(), /do not reproduce the D1 schema/);
  live.schema = "CREATE TABLE things(id TEXT, rank TEXT, other TEXT)";
  assert.match(await deploy(), unclear);
  assert.match(await deploy("--applied", `${second}=${first}`), /0002_second\.sql already shipped/);
  assert.equal(await deploy("--applied", `${second}=${blob(second)}`), true, "somebody looked, and it was the new text");
  assert.match(await deploy("--applied", `${second}=${"c".repeat(40)}`), unclear, "a text that main never had");
  assert.match(await deploy("--applied", `${things}=${first}`), /Unrecognized applied revision for migrations\/0001_things/, "stated for another migration");
  merge(adds("extra"));
  live.schema = "CREATE TABLE things(id TEXT, rank TEXT, extra TEXT)";
  assert.match(await deploy(), unclear, "changed back, but the other text can be the applied one");
});

test("a migration that came back in another text is not certain either", async (t) => {
  const { live, merge, deploy } = production(t);
  merge({ [second]: "ALTER TABLE things ADD COLUMN extra TEXT;" });
  merge({ [second]: null });
  merge({ "migrations/later/0002_second.sql": "ALTER TABLE things ADD COLUMN other TEXT;" });
  live.applied.push("0002_second.sql");
  live.schema = "CREATE TABLE things(id TEXT, rank TEXT, other TEXT)";
  assert.match(await deploy(), /0002_second\.sql had 2 versions/);
});

// 0003 is taken out, so the renamed table still has the index by_id, and production would skip the new one without a word.
test("a create that production would skip stops the deploy, however it is written", async (t) => {
  const { merge, deploy } = production(t);
  const [dropped, unique] = ["migrations/0003_drop.sql", "migrations/0004_unique.sql"];
  merge({ [second]: "CREATE TABLE old_logs(id TEXT); CREATE INDEX by_id ON old_logs(id); ALTER TABLE old_logs RENAME TO history;" });
  const skipped = /0004_unique\.sql does not apply .*(creates nothing|by_id already exists)/;
  for (const create of [
    "CREATE UNIQUE INDEX by_id ON things(id);",
    "CREATE UNIQUE INDEX IF NOT EXISTS by_id ON things(id);",
    "CREATE UNIQUE INDEX IF /* allow; retry */ NOT EXISTS by_id ON things(id);",
    "CREATE UNIQUE INDEX IF NOT -- it's fine; really\n EXISTS by_id ON things(id);",
    "/* one; */ -- two;\n ; create/**/unique index if not/**/exists by_id ON things(id)",
    "\uFEFFCREATE INDEX IF NOT/**/EXISTS by_id ON things(id);",
    "-- one;\n CREATE INDEX IF NOT/**/EXISTS by_id ON things(id);",
    "/* one;\n two */ CREATE INDEX IF NOT/**/EXISTS by_id ON things(id);",
    "CREATE TABLE IF NOT/**/EXISTS history(other TEXT);",
    "INSERT INTO things VALUES ('it''s; CREATE', '--'); CREATE INDEX IF NOT/**/EXISTS by_id ON things(id);",
    "CREATE TRIGGER t AFTER INSERT ON things BEGIN SELECT 1; END; CREATE INDEX IF NOT/**/EXISTS by_id ON things(id);",
  ]) {
    merge({ [unique]: create });
    assert.match(await deploy(), skipped, create);
  }
  merge({ [unique]: "CREATE UNIQUE INDEX IF /* allow retry */ NOT EXISTS by_id ON things(id);", [dropped]: "DROP TABLE history;" });
  assert.equal(await deploy(), true, "with the drop the index is new");
});

test("text that only looks like a create is no create", async (t) => {
  const { merge, deploy } = production(t);
  merge({
    [second]: `-- CREATE TABLE things(id TEXT);
/* CREATE TABLE IF NOT EXISTS things(id TEXT); */
INSERT INTO things VALUES ('CREATE TABLE IF NOT EXISTS things(id TEXT);', 'a -- b /* c');
CREATE TABLE "if not exists; things"(id TEXT DEFAULT 'IF NOT EXISTS');
CREATE TRIGGER copies AFTER INSERT ON things BEGIN
  INSERT INTO "if not exists; things" VALUES (CASE WHEN NEW.id = ';' THEN 'END;' ELSE NEW.id END);
END;
UPDATE things SET rank = 'x' WHERE id = 'nobody';
-- the end; without a line break`,
  });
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

test("an accented migration moved from another folder still has a history", async (t) => {
  const { merge, live, deploy } = production(t);
  const old = "old/0002_café.sql";
  merge({ [old]: "UPDATE things SET rank='a';" });
  merge({ [old]: null, "migrations/0002_café.sql": "UPDATE things SET rank='b';" });
  live.applied.push("0002_café.sql");
  assert.match(await deploy(), /0002_café.sql had 2 versions/);
});

test("a schema mismatch stops a repeated deploy even when the ledger agrees", async (t) => {
  const { live, deploy } = production(t);
  live.schema = "CREATE TABLE things(id TEXT)";
  assert.match(await deploy(), /do not reproduce the D1 schema/);
  assert.match(await deploy(), /do not reproduce the D1 schema/);
  live.schema = undefined;
  assert.equal(await deploy(), true);
});

test("the ledger must stay stable while the schema answer is delayed", async (t) => {
  const { live, deploy } = production(t);
  live.onSchema = async () => {
    await new Promise((resolve) => setImmediate(resolve));
    live.applied.push("0002_second.sql");
  };
  assert.match(await deploy(), /D1 changed during the check/);
});

test("nested migration sets follow deploy order and include already applied files", async (t) => {
  const { merge, live, deploy } = production(t);
  merge({
    "migrations/pending/cost-telemetry/0007_cost.sql": "UPDATE things SET rank='ok';",
    "migrations/pending/signup-legal/0008_legal.sql": "CREATE TABLE legal(id TEXT);",
    "migrations/pending/audit-retention/0009_audit.sql": "INSERT INTO legal VALUES ('a');",
  });
  live.applied.push("0007_cost.sql");
  assert.equal(await deploy(), true);
  merge({ "migrations/pending/audit-retention/0009_audit.sql": drop[second] });
  assert.match(await deploy(), /0009_audit.sql.*not rollback-safe/);
});

test("foreign key violations stop pending migrations", async (t) => {
  const { merge, deploy } = production(t);
  merge({ [second]: "CREATE TABLE parent(id INTEGER PRIMARY KEY); CREATE TABLE child(id REFERENCES parent(id)); INSERT INTO child VALUES(1);" });
  assert.match(await deploy(), /FOREIGN KEY constraint failed/);
});

test("a schema-only change during preflight invalidates the result", async (t) => {
  const { live, deploy } = production(t);
  let calls = 0;
  live.onSchema = () => {
    if (++calls === 2) live.schema = "CREATE TABLE things(id TEXT)";
  };
  assert.match(await deploy(), /D1 changed/);
});

test("a rollback during preflight invalidates the result", async (t) => {
  const { live, deploy, merge } = production(t);
  const old = live.serves;
  live.serves = merge(stopsReading);
  live.onSchema = () => { live.serves = old; };
  assert.match(await deploy(), /traffic changed/);
});

test("confirmed applied text takes precedence over a stale serving copy", async (t) => {
  const { live, deploy, merge, blob } = production(t);
  live.serves = merge({ [second]: "UPDATE things SET rank='old';" });
  const old = blob(second);
  merge({ [second]: "UPDATE things SET rank='new';" });
  live.applied.push("0002_second.sql");
  assert.match(await deploy(), /had 2 versions/);
  assert.equal(await deploy("--applied", second + "=" + blob(second)), true);
  assert.match(await deploy("--applied", second + "=" + old), /already shipped/);
});

test("a unique index checks existing non-null keys with the index collation", async (t) => {
  const { merge, live, deploy } = production(t);
  merge({ [second]: "CREATE UNIQUE INDEX unique_rank ON things(rank COLLATE NOCASE, id);" });
  live.duplicates = true;
  assert.match(await deploy(), /Existing rows conflict with unique index unique_rank/);
  assert.match(live.probe, /"rank" IS NOT NULL AND "id" IS NOT NULL/);
  assert.match(live.probe, /GROUP BY "rank" COLLATE "NOCASE", "id" COLLATE "BINARY" HAVING COUNT/);
  live.duplicates = false;
  assert.equal(await deploy(), true);
});

test("an existing WITHOUT ROWID primary key needs no duplicate scan", async (t) => {
  const { merge, live, deploy } = production(t);
  live.schema = "CREATE TABLE things(id TEXT PRIMARY KEY, rank TEXT) WITHOUT ROWID";
  live.serves = merge({ [things]: live.schema + ";" });
  assert.equal(await deploy(), true);
  assert.equal(live.probe, undefined);
});
