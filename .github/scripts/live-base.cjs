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
const { mkdtempSync, rmSync } = require("node:fs");
const { tmpdir } = require("node:os");
const { basename, join } = require("node:path");
const { parseArgs } = require("node:util");

const LEDGER = "SELECT name FROM d1_migrations ORDER BY id";

async function cloudflare(path, body) {
  const answer = await fetch(`https://api.cloudflare.com/client/v4/accounts/${process.env.CLOUDFLARE_ACCOUNT_ID}/${path}`, {
    method: body ? "POST" : "GET",
    headers: { Authorization: `Bearer ${process.env.CLOUDFLARE_API_TOKEN}`, "Content-Type": "application/json" },
    body: body && JSON.stringify(body),
    signal: AbortSignal.timeout(20_000),
  });
  if (!answer.ok) throw new Error(`Cloudflare answered ${answer.status}`);
  return (await answer.json()).result;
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
    if (percentage === 0) continue;
    let commit = known.get(id);
    if (!commit) {
      const { number, annotations, resources } = await ask(`workers/scripts/${worker}/versions/${id}`);
      commit = resources.bindings.find(({ type, name }) => type === "plain_text" && name === "RELEASE_SHA")?.text;
      // A changed secret keeps the variable and loses the tag. An upload by hand can keep the variable of other code.
      const byHand = annotations["workers/triggered_by"] !== "secret" && annotations["workers/tag"] !== commit;
      if (byHand || !/^[0-9a-f]{40}$/.test(commit)) {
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
    const [meta, path] = entry.split("\t");
    if (!path?.endsWith(".sql")) continue;
    if (found.has(basename(path))) throw new Error(`${folder} has two migrations named ${basename(path)}`);
    found.set(basename(path), { path, blob: meta.split(" ")[2] });
  }
  return found;
}

// The text of an applied migration that the serving code does not have, because a deploy stopped before its upload. Every
// deploy runs a commit of main, so the text is certain when main never had another one.
function appliedText(folder, name, { path, blob }, stated) {
  const log = git(["log", "--full-history", "-m", "--no-renames", "--format=", "--raw", "--no-abbrev", "HEAD", "--", folder]);
  const had = new Set([blob]);
  for (const line of log.split("\n")) {
    const [meta, changed] = line.split("\t");
    if (changed && basename(changed) === name) had.add(meta.split(" ")[3]);
  }
  had.delete("0".repeat(40));
  if (had.size === 1) return { path, blob };
  if (had.has(stated.get(path))) return { path, blob: stated.get(path) };
  throw new Error(`${path} had ${had.size} versions on main, and the database does not say which one it applied. Compare its schema and data with them, then state the right one with --applied ${path}=BLOB`);
}

// Production skips a pending CREATE in silence when the name is taken and the statement allows it. So SQLite runs the pending
// files one statement at a time, and each statement that starts with CREATE has to add something to the schema.
const APPLY = String.raw`import json, re, sqlite3, sys
START = re.compile(r"(?:[\s\ufeff]|--[^\n]*|/\*.*?\*/)*+create\b", re.I | re.S)
database = sqlite3.connect(":memory:", isolation_level=None)

def statements(sql):
    start = 0
    for semicolon in re.finditer(";", sql):
        if sqlite3.complete_statement(sql[start:semicolon.end()]):
            yield sql[start:semicolon.end()]
            start = semicolon.end()
    yield sql[start:]

def size():
    return database.execute("SELECT (SELECT count(*) FROM sqlite_schema) + (SELECT count(*) FROM sqlite_temp_schema)").fetchone()

applied, pending = json.load(sys.stdin)
path = "An applied migration"
try:
    for sql in applied:
        database.executescript(sql)
    for path, sql in pending:
        for statement in statements(sql):
            before = size()
            database.execute(statement)
            if START.match(statement) and size() == before:
                raise ValueError("this creates nothing, because the name is taken: " + " ".join(statement.split())[:200])
except (sqlite3.Error, sqlite3.Warning, ValueError) as problem:
    sys.exit(f"{path} does not apply to the production schema: {problem}")`;

function skippedCreates(applied, files) {
  const text = ({ blob }) => git(["cat-file", "blob", blob]);
  const pending = [...files].filter(([name]) => !applied.includes(name)).map(([, file]) => file);
  pending.sort((a, b) => (a.path < b.path ? -1 : 1));
  const input = JSON.stringify([applied.map((name) => text(files.get(name))), pending.map((file) => [file.path, text(file)])]);
  run("python3", ["-I", "-c", APPLY], { input });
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
      const { path, blob } = then.get(name) ?? appliedText(folder, name, now.get(name), stated);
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

  const commits = new Set([git(["rev-parse", "HEAD"]).trim()]);
  for (const worker of values.worker) for (const commit of await serving(worker, new Map(pairs(values.known)), ask)) commits.add(commit);
  const databases = new Map();
  for (const [folder, id] of pairs(values.d1)) {
    const applied = (await ask(`d1/database/${id}/query`, { sql: LEDGER }))[0].results.map(({ name }) => name);
    databases.set(folder, applied);
    const files = migrations("HEAD", folder);
    const gone = applied.filter((name) => !files.has(name));
    if (gone.length || !applied.length) throw new Error(`Production has ${gone.join(", ") || "no migration at all"} in ${folder}, and this commit does not`);
    skippedCreates(applied, files);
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
      rmSync(scratch, { recursive: true, force: true });
      git(["worktree", "prune"]);
    }
  }
  return safe;
}

module.exports = { LEDGER, main, migrations, skippedCreates };

if (require.main === module) {
  main(process.argv.slice(2)).then(
    (safe) => {
      if (!safe) process.exitCode = 1;
    },
    (problem) => {
      console.log(`::error::The deploy stops, because production gave no clear answer or cannot take this commit: ${problem.message}.`);
      process.exitCode = 1;
    },
  );
}
