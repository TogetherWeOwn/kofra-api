// Checks the pending migrations against production as it is: Cloudflare says which commit serves, the database says which
// migrations it has. Run it right before the deploy changes anything. No clear answer stops the deploy.
//
//   live-base.cjs --worker NAME... [--known VERSION=COMMIT]... --d1 DIR=DATABASE_ID... [--applied FILE=BLOB]... -- CHECK {base}
//
// CHECK runs once for each serving commit and once for this commit, in a worktree of this commit. {base} is a commit with
// that code and only the migrations that the database has, so its diff to HEAD is what the deploy will apply.
// Needs the full history, CLOUDFLARE_ACCOUNT_ID and CLOUDFLARE_API_TOKEN. The deploy uploads each Worker with its commit as
// the variable RELEASE_SHA and as the version tag. --known names the commit of one exact version from before that.
// The database records the name of a migration and not its text. --applied states the text after somebody has looked.
const { spawnSync } = require("node:child_process");
const { existsSync, mkdtempSync, rmSync } = require("node:fs");
const { tmpdir } = require("node:os");
const { basename, join } = require("node:path");
const { parseArgs } = require("node:util");

const SCHEMA = "SELECT type, name, tbl_name, sql FROM sqlite_schema WHERE sql IS NOT NULL AND name NOT GLOB 'sqlite_*' AND name NOT GLOB '_cf_*' AND name != 'd1_migrations' ORDER BY type, name";
const LEDGER = "SELECT name FROM d1_migrations ORDER BY id";

async function cloudflare(path, body) {
  const answer = await fetch(`https://api.cloudflare.com/client/v4/accounts/${process.env.CLOUDFLARE_ACCOUNT_ID}/${path}`, {
    method: body ? "POST" : "GET",
    headers: { Authorization: `Bearer ${process.env.CLOUDFLARE_API_TOKEN}`, "Content-Type": "application/json" },
    body: body && JSON.stringify(body),
    signal: AbortSignal.timeout(20_000),
  });
  if (!answer.ok) throw new Error(`Cloudflare answered ${answer.status}`);
  const envelope = await answer.json();
  if (envelope.success !== true) throw new Error("Cloudflare did not confirm the request");
  return envelope.result;
}

function run(command, args, options = {}) {
  const done = spawnSync(command, args, { encoding: "utf8", maxBuffer: 64 * 1024 * 1024, ...options });
  if (done.status !== 0) throw new Error(`${command} ${args[0]} failed: ${done.stderr?.trim()}`);
  return done.stdout;
}
const git = (args, options) => run("git", args, options);

// The commits that a Worker serves now, also after a rollback by hand or a changed secret.
async function serving(worker, known, ask) {
  const commits = new Set();
  for (const { percentage, version_id: id } of (await ask(`workers/scripts/${worker}/deployments`)).deployments[0].versions) {
    if (!Number.isFinite(percentage) || percentage < 0 || percentage > 100 || !id) throw new Error("Invalid Worker traffic");
    if (percentage === 0) continue;
    let commit = known.get(id);
    if (!commit) {
      const { number, annotations, resources } = await ask(`workers/scripts/${worker}/versions/${id}`);
      commit = resources.bindings.find(({ type, name }) => type === "plain_text" && name === "RELEASE_SHA")?.text;
      // A secret rotation can inherit a stale variable from a manual upload.
      // An untagged version needs an exact --known mapping.
      if (annotations["workers/tag"] !== commit || !/^[0-9a-f]{40}$/.test(commit)) {
        throw new Error(`${worker} serves version ${number}, which no deploy marked with its commit. Roll back to a version from a deploy, then start again`);
      }
    }
    if (spawnSync("git", ["merge-base", "--is-ancestor", commit, "HEAD"]).status !== 0) {
      throw new Error(`${worker} serves ${commit}, which is not on main`);
    }
    commits.add(commit);
  }
  if (commits.size === 0) throw new Error(`${worker} serves nothing`);
  return [...commits];
}

// File name -> path and blob of each migration below a folder. Databases record only the file name.
function migrations(commit, folder) {
  const found = new Map();
  for (const entry of git(["ls-tree", "-rz", commit, "--", folder]).split("\0")) {
    const [meta, ...parts] = entry.split("\t");
    const path = parts.join("\t");
    if (!path?.endsWith(".sql")) continue;
    if (found.has(basename(path))) throw new Error(`${folder} has two migrations named ${basename(path)}`);
    found.set(basename(path), { path, blob: meta.split(" ")[2] });
  }
  return found;
}

// The text of an applied migration that the serving code does not have, because a deploy stopped before its upload. Every
// deploy runs a commit of main, so the text is certain when main never had another one.
function appliedText(name, { path, blob }, stated) {
  // A directory can move and Git quotes non-ASCII names without -z.
  const log = git(["log", "--full-history", "-m", "--no-renames", "--format=", "--raw", "--no-abbrev", "-z", "HEAD", "--", "*.sql"]).split("\0");
  const had = new Set([blob]);
  for (let i = 0; i + 1 < log.length; i += 2) {
    if (basename(log[i + 1]) === name) had.add(log[i].split(" ")[3]);
  }
  had.delete("0".repeat(40));
  if (had.size === 1) {
    if (stated.has(path) && stated.get(path) !== blob) throw new Error("Unrecognized applied revision for " + path);
    return { path, blob };
  }
  if (had.has(stated.get(path))) return { path, blob: stated.get(path) };
  throw new Error(`${path} had ${had.size} versions on main, and the database does not say which one it applied. Compare its schema and data with them, then state the right one with --applied ${path}=BLOB`);
}

// Production skips a pending CREATE in silence when the name is taken and the statement allows it. So SQLite runs the pending
// files one statement at a time, and each statement that starts with CREATE has to add something to the schema.
const APPLY = String.raw`import json, re, sqlite3, sys
START = re.compile(r"(?:[\s\ufeff]|--[^\n]*|/\*.*?\*/)*+create\b", re.I | re.S)
database = sqlite3.connect(":memory:", isolation_level=None)
database.execute("PRAGMA foreign_keys=ON")

def statements(sql):
    start = 0
    for semicolon in re.finditer(";", sql):
        if sqlite3.complete_statement(sql[start:semicolon.end()]):
            yield sql[start:semicolon.end()]
            start = semicolon.end()
    yield sql[start:]

def size():
    return database.execute("SELECT (SELECT count(*) FROM sqlite_schema) + (SELECT count(*) FROM sqlite_temp_schema)").fetchone()

applied, pending, query, schema = json.load(sys.stdin)
path = "An applied migration"
try:
    for sql in applied:
        database.executescript(sql)
    if [list(row) for row in database.execute(query)] != schema:
        raise ValueError("the applied files do not reproduce the D1 schema")
    existing = {name for kind, name, _, _ in schema if kind == "table"}
    def unique_indexes():
        for table in sorted(existing):
            for name, partial in database.execute('SELECT name, partial FROM pragma_index_list(?) WHERE "unique"', (table,)):
                yield table, name, partial
    indexes = set(unique_indexes())
    for path, sql in pending:
        for statement in statements(sql):
            before = size()
            database.execute(statement)
            if START.match(statement) and size() == before:
                raise ValueError("this creates nothing, because the name is taken: " + " ".join(statement.split())[:200])
    # Only existing tables can contain production rows. Return metadata, never row values.
    probes = []
    for table, name, partial in sorted(set(unique_indexes()) - indexes):
        keys = list(database.execute("SELECT name, coll FROM pragma_index_xinfo(?) WHERE key ORDER BY seqno", (name,)))
        if partial or not keys or any(column is None for column, _ in keys):
            raise ValueError(f"{name} needs a data check for its predicate or expression")
        probes.append([table, name, keys])
    print(json.dumps(probes))
except (sqlite3.Error, sqlite3.Warning, ValueError) as problem:
    sys.exit(f"{path} does not apply to the production schema: {problem}")`;

function skippedCreates(applied, files, schema) {
  const text = ({ blob }) => git(["cat-file", "blob", blob]);
  const pending = [...files].filter(([name]) => !applied.includes(name)).map(([, file]) => file);
  // deploy.mjs applies the root first, then each separate Wrangler directory.
  const order = ["cost-telemetry", "signup-legal", "audit-retention"];
  const rank = (file) => order.indexOf(file.path.split("/").at(-2));
  pending.sort((a, b) => rank(a) - rank(b) || (a.path < b.path ? -1 : 1));
  const input = JSON.stringify([applied.map((name) => text(files.get(name))), pending.map((file) => [file.path, text(file)]), SCHEMA, schema]);
  return JSON.parse(run("python3", ["-I", "-c", APPLY], { input }));
}

async function checkUnique(query, probes) {
  const quote = (name) => '"' + name.replaceAll('"', '""') + '"';
  for (const [table, index, keys] of probes) {
    const present = keys.map(([column]) => quote(column) + " IS NOT NULL").join(" AND ");
    const columns = keys.map(([column, collation]) => quote(column) + " COLLATE " + quote(collation)).join(", ");
    const rows = await query(`SELECT 1 AS duplicate FROM ${quote(table)} WHERE ${present} GROUP BY ${columns} HAVING COUNT(*) > 1 LIMIT 1`);
    if (rows.length) throw new Error(`Existing rows conflict with unique index ${index}`);
  }
}

const commitTree = (tree, ...parents) =>
  git(["-c", "user.name=live-base", "-c", "user.email=none", "commit-tree", tree, ...parents.flatMap((parent) => ["-p", parent]), "-m", "live base"]).trim();

// A commit with the code of one commit and only the migrations that are applied.
function base(code, databases, stated, scratch) {
  const env = { ...process.env, GIT_INDEX_FILE: join(scratch, "index") };
  git(["read-tree", code], { env });
  for (const [folder, applied] of databases) {
    const [then, now] = [migrations(code, folder), migrations("HEAD", folder)];
    for (const { path } of then.values()) git(["update-index", "--force-remove", path], { env });
    for (const name of applied) {
      const current = now.get(name);
      const prior = then.get(name);
      const { path, blob } = prior?.blob === current.blob && !stated.has(current.path)
        ? current : appliedText(name, current, stated);
      git(["update-index", "--add", "--cacheinfo", `100644,${blob},${path}`], { env });
    }
  }
  return commitTree(git(["write-tree"], { env }).trim());
}

async function main(argv, ask = cloudflare) {
  const list = { type: "string", multiple: true, default: [] };
  const { values, positionals: check } = parseArgs({ args: argv, allowPositionals: true, options: { worker: list, known: list, d1: list, applied: list } });
  const pairs = (texts) => texts.map((text) => [text.slice(0, text.indexOf("=")), text.slice(text.indexOf("=") + 1)]);
  if (!values.worker.length || !values.d1.length || !check.includes("{base}")) throw new Error("name a Worker, a database and a check");

  const known = new Map();
  for (const [version, sha] of pairs(values.known)) {
    if (!version || !/^[0-9a-f]{40}$/.test(sha) || known.has(version)) throw new Error("Expected a unique version and full commit ID");
    known.set(version, sha);
  }
  const traffic = async () => {
    const active = [];
    for (const worker of values.worker) active.push((await serving(worker, known, ask)).sort());
    return active;
  };
  const initial = await traffic();
  const commits = new Set([git(["rev-parse", "HEAD"]).trim(), ...initial.flat()]);
  const confirm = [];
  const databases = new Map();
  for (const [folder, id] of pairs(values.d1)) {
    const query = async (sql) => {
      const result = await ask(`d1/database/${id}/query`, { sql });
      if (result.length !== 1 || result[0].success !== true || !Array.isArray(result[0].results)) throw new Error("Invalid D1 answer");
      return result[0].results;
    };
    const applied = (await query(LEDGER)).map(({ name }) => name);
    if (new Set(applied).size !== applied.length) throw new Error("Duplicate migration in D1");
    databases.set(folder, applied);
    const files = migrations("HEAD", folder);
    const gone = applied.filter((name) => !files.has(name));
    if (gone.length || !applied.length) throw new Error(`Production has ${gone.join(", ") || "no migration at all"} in ${folder}, and this commit does not`);
    const readSchema = async () => (await query(SCHEMA)).map(({ type, name, tbl_name, sql }) => [type, name, tbl_name, sql]);
    const schema = await readSchema();
    const probes = skippedCreates(applied, files, schema);
    await checkUnique(query, probes);
    confirm.push(async () => {
      const current = await readSchema();
      const names = (await query(LEDGER)).map(({ name }) => name);
      if (JSON.stringify([current, names]) !== JSON.stringify([schema, applied])) throw new Error("D1 changed during the check");
    });
  }

  let safe = true;
  for (const commit of commits) {
    const scratch = mkdtempSync(join(tmpdir(), "live-base-"));
    const tree = join(scratch, "head");
    try {
      const made = base(commit, databases, new Map(pairs(values.applied)), scratch);
      git(["worktree", "add", "--quiet", "--detach", tree, commitTree("HEAD^{tree}", made)]);
      console.log(`Checking the pending migrations with the code of ${commit}.`);
      const [command, ...args] = check.map((word) => (word === "{base}" ? made : word));
      const done = spawnSync(command, args, { cwd: tree, encoding: "utf8" });
      console.log(`${done.stdout}${done.stderr}`.trim());
      if (done.status !== 0) safe = false;
    } finally {
      if (existsSync(tree)) git(["worktree", "remove", "--force", tree]);
      rmSync(scratch, { recursive: true, force: true });
    }
  }
  for (const verify of confirm) await verify();
  if (JSON.stringify(await traffic()) !== JSON.stringify(initial)) throw new Error("Worker traffic changed during the check");
  return safe;
}

module.exports = { LEDGER, SCHEMA, main };

if (require.main === module) {
  main(process.argv.slice(2)).then(
    (safe) => {
      if (!safe) process.exitCode = 1;
    },
    (problem) => {
      console.log(`::error::The deploy stops, because production gave no clear answer or cannot take this commit: ${problem.message}.`);
      process.exitCode = 2;
    },
  );
}
