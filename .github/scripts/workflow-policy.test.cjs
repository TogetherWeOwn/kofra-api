const assert = require("node:assert/strict");
const { spawnSync } = require("node:child_process");
const { mkdtempSync, readFileSync, readdirSync, rmSync, writeFileSync } = require("node:fs");
const { tmpdir } = require("node:os");
const { join } = require("node:path");
const { test } = require("node:test");

const dir = join(__dirname, "..", "workflows");
const workflows = readdirSync(dir)
  .filter((f) => /\.ya?ml$/.test(f))
  .map((f) => ({
    file: f,
    text: readFileSync(join(dir, f), "utf8").replace(/^\s*#.*\n/gm, ""),
  }));

function jobs(text) {
  const body = text.split(/^jobs:\n/m)[1] ?? "";
  const found = {};
  for (const block of body.split(/^(?=  [\w-]+:\n)/m)) {
    const name = /^  ([\w-]+):\n/.exec(block)?.[1];
    if (name) found[name] = block;
  }
  return found;
}

const workflow = (file) => workflows.find((w) => w.file === file).text;
// A shell other than bash can skip a script and still succeed.
const otherShell = (text) => /^ *["']?shell["']?\s*:(?! *bash *$)/m.test(text);
const header = (block) => block.split(/^ {4}steps:\n/m)[0];
const steps = (block) => block.split(/^ {6}- /m).slice(1);
const canWrite = (block) =>
  /contents: write|write-all|create-github-app-token|packages: write/.test(block);
const runsProjectCode = (block) =>
  /setup-ci-deps|setup-vp@|\b(?:vp|pnpm|npm|npx|yarn|bun|cargo|uv|pip|poetry|go|make) (?:install|i|ci|run|build|test|exec|sync|get|generate)\b/.test(
    block,
  );
const triggers = (text) => text.split(/^on:/m)[1]?.split(/^\S/m)[0] ?? "";
const runsOn = (block) => /^ {4}runs-on:(.*(?:\n {6,}\S.*)*)/m.exec(header(block))?.[1].trim() ?? "";
const forkGuard =
  "(github.event_name != 'pull_request' || github.event.pull_request.head.repo.full_name == github.repository) &&";

for (const { file, text } of workflows) {
  test(`${file}: third-party actions are pinned to a full commit SHA`, () => {
    for (const m of text.matchAll(/^\s*-?\s*uses:\s*([^\s#]+)/gm)) {
      const ref = m[1];
      if (ref.startsWith("./") || ref.startsWith("$/") || ref.startsWith("docker://")) continue;
      assert.match(ref, /@[0-9a-f]{40}$/, `${ref} is not pinned to a commit SHA`);
    }
  });

  test(`${file}: permissions are declared, at the top or on every job`, () => {
    if (/^permissions:/m.test(text)) return;
    for (const [name, block] of Object.entries(jobs(text))) {
      assert.match(header(block), /^ {4}permissions:/m, `${name} has no permissions block`);
    }
  });

  test(`${file}: secrets reach steps, never the whole workflow or job`, () => {
    const top = text.split(/^jobs:\n/m)[0];
    assert.doesNotMatch(top, /\$\{\{(?:(?!\}\}).)*\bsecrets\b/i, "workflow-level env holds a secret");
    for (const [name, block] of Object.entries(jobs(text))) {
      if (/^ {4}uses: /m.test(block)) continue;
      const env = /^ {4}env:\n((?: {6}.*\n)*)/m.exec(header(block))?.[1] ?? "";
      assert.doesNotMatch(env, /\$\{\{(?:(?!\}\}).)*\bsecrets\b/i, `${name} puts a secret in job-level env`);
    }
  });

  test(`${file}: no job both holds a write token and installs or runs project code`, () => {
    for (const [name, block] of Object.entries(jobs(text))) {
      if (/^ {4}uses: /m.test(block)) continue;
      assert.ok(!(canWrite(block) && runsProjectCode(block)), `${name} can write and runs code`);
    }
  });

  if (/\b(?:pull_request|workflow_call)\b/.test(triggers(text))) {
    test(`${file}: a fork's pull request never reaches the self-hosted boat pool`, () => {
      for (const [name, block] of Object.entries(jobs(text))) {
        const value = runsOn(block);
        if (!/\bboat\b|self-hosted/.test(value)) continue;
        assert.ok(
          value.startsWith(`\${{ ${forkGuard}`),
          `${name} can run a fork's code on boat, which also deploys production: start its runs-on with \${{ ${forkGuard}`,
        );
      }
    });
  }

  if (/^\s*pull_request_target:/m.test(text)) {
    test(`${file}: pull_request_target never checks out the pull request's code`, () => {
      assert.doesNotMatch(
        text,
        /ref:\s*\$\{\{\s*github\.event\.pull_request\.head\.(?:sha|ref)/,
        "pull_request_target runs with secrets; checking out the PR head runs untrusted code with them",
      );
    });
  }
}

// The names under `on:`, in any of the forms that GitHub accepts. An inline mapping also returns its inner keys.
function startsOn(text) {
  const [, inline, block] = /^["']?on["']?:(.*)\n((?:(?: .*)?\n)*)/m.exec(text);
  const flow = inline.replace(/#.*/, "").trim();
  if (flow) return `${flow}\n${block.replace(/#.*/g, "")}`.match(/\w+/g) ?? [];
  const indent = /^ +/.exec(block)[0];
  return [...block.matchAll(new RegExp(`^${indent}(?:- *)?["']?(\\w+)`, "gm"))].map((m) => m[1]);
}

// A job reaches production through the environment that holds its credentials, or by starting a workflow that does.
// A workflow that names a production deploy counts, however it would start one. A message about it does not.
const reachesProduction = (text) =>
  Object.values(jobs(text)).some((block) =>
    /production|\$\{\{/i.test(/^ {4}environment:(.*\n(?: {6}.*\n)*)/m.exec(block)?.[1] ?? ""),
  ) || /deploy(?:-[\w-]*| )production/i.test(text.replace(/^name:.*$|^ *#.*$|^ *echo "(?:[^"$`]|\$\{?\w)*"(?: >&2)?$/gm, ""));

// These hold a production credential and run on a schedule. None of them publishes code.
const scheduled = {
  // Times one signup and API request, then erases its own fixtures.
  "onboard-probe.yml": ["schedule", "workflow_dispatch"],
};

test("only a manual run starts a workflow that can reach production", () => {
  const reaching = workflows.filter(({ text }) => reachesProduction(text));
  assert.ok(reaching.some(({ file }) => file === "deploy-production.yml"), "deploy-production.yml is not recognized");
  for (const { file, text } of reaching) {
    assert.deepEqual(startsOn(text), scheduled[file] ?? ["workflow_dispatch"], `${file} can reach production without a manual run`);
  }
});

test("the manual-run rule sees every way to name a production deploy", () => {
  for (const command of [
    "gh workflow run deploy-production.yml --ref main",
    "gh workflow run \\\n            deploy-production.yml",
    "gh workflow run --ref main deploy-production.yml",
    "gh workflow run -R o/r 'Deploy production'",
    "gh api -X POST repos/o/r/actions/workflows/deploy-production.yml/dispatches",
    'echo "$(gh workflow run --ref main deploy-production.yml)"',
  ]) {
    assert.equal(reachesProduction(`on: push\njobs:\n  a:\n    steps:\n      - run: |\n            ${command}\n`), true, command);
  }
  assert.equal(reachesProduction('on: push\njobs:\n  a:\n    steps:\n      # deploy-production.yml\n      - run: |\n          echo "Start deploy-production.yml."\n'), false);
});

test("no automatic workflow has a token that can start another workflow", () => {
  const starts = (text) => /actions["']?: *["']?write|write-all/.test(text) || !/^permissions:/m.test(text);
  // Closes issues without an answer; it needs the permission for its own saved state.
  const allowed = ["stale-needs-more-info.yml"];
  const found = workflows.filter(({ file, text }) => starts(text) && startsOn(text).some((name) => name !== "workflow_dispatch") && !allowed.includes(file));
  assert.deepEqual(found.map(({ file }) => file), []);
});

test("the manual-run rule sees an automatic trigger in every form", () => {
  for (const on of [
    "on:\n  push:\n    branches:\n      - main\n  workflow_dispatch:\n",
    "on:\n  workflow_dispatch:\n  schedule:\n    - cron: \"17 9 * * *\"\n",
    "on:\n  workflow_run: # after CI\n    workflows: [CI]\n",
    "on:\n  - workflow_dispatch\n  - push\n",
    "on: [push, workflow_dispatch]\n",
    "on: [workflow_dispatch,\n  push]\n",
    "on: [\n  workflow_dispatch, push]\n",
    "on: push\n",
    "on: { push: { branches: [main] } }\n",
  ]) {
    assert.notDeepEqual(startsOn(`name: x\n\n${on}\njobs:\n`), ["workflow_dispatch"], on);
  }
  assert.deepEqual(startsOn("on:\n  workflow_dispatch:\n    inputs:\n      push:\n        type: string\n\njobs:\n"), [
    "workflow_dispatch",
  ]);
});

test("a release stops unless its commit is the head of main with a passed Check", (t) => {
  const bin = mkdtempSync(join(tmpdir(), "release-gate-"));
  t.after(() => rmSync(bin, { recursive: true }));
  writeFileSync(
    join(bin, "gh"),
    '#!/usr/bin/env bash\ncase $2 in\n  */commits/main) cat "$MAIN" ;;\n  */check-runs\\?check_name=Check*) echo "$CHECKS"; [[ -z $NEXT ]] || echo "$NEXT" > "$MAIN" ;;\n  *) exit 1 ;;\nesac\n',
    { mode: 0o755 },
  );
  const sha = "a".repeat(40);
  // `next` is where main moves to while the gate reads the Check.
  const gateWhile = (next, main, ...check_runs) => {
    writeFileSync(join(bin, "main"), main && JSON.stringify({ sha: main }));
    return spawnSync("bash", [join(__dirname, "release-gate.sh")], {
      encoding: "utf8",
      env: {
        PATH: `${bin}:${process.env.PATH}`,
        GITHUB_REPOSITORY: "o/r",
        GITHUB_SHA: sha,
        MAIN: join(bin, "main"),
        NEXT: next && JSON.stringify({ sha: next }),
        CHECKS: JSON.stringify({ check_runs }),
      },
    });
  };
  const gate = (...answers) => gateWhile("", ...answers);
  const passed = { status: "completed", conclusion: "success" };
  assert.equal(gate(sha, passed).status, 0);
  const moved = gate("b".repeat(40), passed);
  assert.equal(moved.status, 1);
  assert.match(moved.stdout, /main is at b{40}/);
  assert.equal(gateWhile("b".repeat(40), sha, passed).status, 1, "main moved while the gate read the Check");
  for (const [name, stopped] of Object.entries({
    failed: gate(sha, { status: "completed", conclusion: "failure" }),
    "still running": gate(sha, { status: "in_progress", conclusion: null }),
    "one of two failed": gate(sha, passed, { status: "completed", conclusion: "failure" }),
    missing: gate(sha),
    "unreadable main": gate("", passed),
  })) {
    assert.notEqual(stopped.status, 0, `a release starts with a Check that is ${name}`);
  }
});

test("Check waits for every other job and accepts only an intended skip", () => {
  // A new advisory can fail the dependency scan without a change here, so it does not hold a release.
  const { check, deps, ...others } = jobs(workflow("ci.yml"));
  const needs = /^ {4}needs:\s*\[([^\]]*)\]/m.exec(check)[1].match(/[\w-]+/g);
  assert.deepEqual(needs.sort(), Object.keys(others).sort(), "a job that Check does not wait for can fail unseen");

  const script = /^ {8}run: \|\n((?: {10}.*\n)+)/m.exec(check)[1].replace(/^ {10}/gm, "");
  const passes = (event, results = {}, outputs = {}) => {
    const all = Object.fromEntries(needs.map((name) => [name, { result: results[name] ?? "success", outputs: {} }]));
    all.changes.outputs = { typecheck: "true", build: "true", test: "true", ...outputs };
    const { status, stderr } = spawnSync("bash", ["-e", "-c", script], {
      encoding: "utf8",
      env: { PATH: process.env.PATH, EVENT_NAME: event, RESULTS: JSON.stringify(all) },
    });
    // jq exits with 1 for a refused result. Anything else is a script that broke.
    assert.ok(status === 0 || status === 1, stderr);
    return status === 0;
  };

  assert.ok(passes("push"));
  for (const event of ["push", "pull_request"]) {
    for (const name of needs) {
      for (const result of ["failure", "cancelled"]) assert.ok(!passes(event, { [name]: result }), `${event}: ${name} ${result}`);
    }
    for (const name of needs.filter((name) => name !== "worker_e2e")) {
      assert.ok(!passes(event, { [name]: "skipped" }), `${event}: ${name} skipped without a reason`);
    }
    const unaffected = { typecheck: "false", build: "false", test: "false" };
    assert.ok(passes(event, { build: "skipped", sdk: "skipped", test: "skipped" }, unaffected), `${event}: nothing to build`);
  }
  assert.ok(passes("pull_request", { worker_e2e: "skipped" }), "a pull request does not run the Worker suite");
  assert.ok(!passes("push", { worker_e2e: "skipped" }), "main went without the Worker suite");
});

// The gate counts only as a step of its own that always runs and whose failure stops the job.
const gateStep = (step) =>
  /^ {8}run: bash \.github\/scripts\/release-gate\.sh$/m.test(step) && !otherShell(step) && !/^(?: {8})?["']?(?:if|continue-on-error)["']?\s*:/m.test(step);

function ungatedJobs(text) {
  return Object.entries(jobs(text))
    .filter(([, block]) => {
      const all = steps(block);
      const secret = all.findIndex((step) => /\$\{\{(?:(?!\}\}).)*\bsecrets\b/i.test(step));
      const gate = all.findIndex(gateStep);
      return /^ {4}["']?continue-on-error["']?\s*:/m.test(header(block)) || otherShell(text.split(/^jobs:/m)[0]) || otherShell(header(block)) || (secret >= 0 && (gate < 0 || gate >= secret));
    })
    .map(([name]) => name);
}

test("each production job checks its commit before it reads a secret", () => {
  const text = workflow("deploy-production.yml");
  assert.deepEqual(ungatedJobs(text), []);
  const run = "        run: bash .github/scripts/release-gate.sh\n";
  for (const broken of [
    "",
    `        if: false\n${run}`,
    `        continue-on-error: true\n${run}`,
    `        shell: echo {0}\n${run}`,
    `        "continue-on-error": true\n${run}`,
    `        'if': false\n${run}`,
    `${run}        env:\n          TOKEN: \${{ secrets.TOKEN }}\n`,
    `${run}        env:\n          TOKEN: \${{ secrets['TOKEN'] }}\n`,
    `${run}        env:\n          ALL: \${{ toJSON(secrets) }}\n`,
  ]) {
    assert.notDeepEqual(ungatedJobs(text.replace(run, broken)), [], broken || "the gate removed");
  }
  const shell = "defaults:\n  run:\n    shell: echo {0}\n";
  for (const broken of [text.replace(/^jobs:/m, `${shell}$&`), text.replace(/^ {4}steps:/gm, `${shell.replace(/^/gm, "    ").trimEnd()}\n$&`)]) {
    assert.notDeepEqual(ungatedJobs(broken), [], "a shell that does not run the gate");
  }
});

test("a deploy asks production before it changes anything", () => {
  const block = jobs(workflow("deploy-production.yml"))["deploy_production"];
  assert.match(block, /fetch-depth: 0/, "the live commit is not in a shallow checkout");
  const all = steps(block);
  const check = all.findIndex((step) => step.includes("scripts/shared-check live-base "));
  assert.ok(check > all.findIndex((step) => step.includes("release-gate.sh")), "no check follows the release gate");
  assert.doesNotMatch(all[check], /^(?: {8})?["']?(?:if|continue-on-error|shell)["']?\s*:|\|\||set \+e/m);
  assert.ok(all.slice(0, check).every((step) => !/\$\{\{(?:(?!\}\}).)*\bsecrets\b/i.test(step)), "a step before the check reads a secret");
  const named = (step) => [...new Set(step.match(/\bsecrets\.\w+_WORKER\b/g))].sort();
  const deploy = all.find((step) => step.includes("Apply the database migrations and deploy"));
  assert.deepEqual(named(all[check]), named(deploy), "the check asks about other Workers than the deploy changes");
  for (const name of named(deploy)) assert.ok(all[check].includes(`--worker "$${name.slice("secrets.".length)}"`), name);
  assert.match(all[check], /--d1 "migrations\/=\$D1_DATABASE_ID" -- node \.github\/scripts\/check-migration-safety\.cjs \{base\} migrations\//);
});

test("ci.yml: a migration finding only warns, and a check that crashed fails", (t) => {
  const step = steps(jobs(workflow("ci.yml"))["migrations"]).find((text) => text.includes("check-migration-safety.cjs"));
  const script = /^ {8}run: \|\n((?: {10}.*\n)+)/m.exec(step)[1].replace(/^ {10}/gm, "");
  const root = mkdtempSync(join(tmpdir(), "migration-warning-"));
  t.after(() => rmSync(root, { recursive: true }));
  writeFileSync(join(root, "node"), '#!/usr/bin/env bash\n[[ $1 == --test ]] && exit 0\nprintf "%s" "$SAID"\nexit "$FOUND"\n', { mode: 0o755 });
  const run = (FOUND, SAID) => spawnSync("bash", ["-e", "-c", script], { cwd: root, encoding: "utf8", env: { PATH: `${root}:${process.env.PATH}`, BASE_SHA: "a", FOUND, SAID } });
  const finding = "::error file=a.sql::drops a\n";
  assert.equal(run("0", "Checked 1 migration file(s): rollback-safe.\n").status, 0);
  const warned = run("1", `${finding}Migrations are not safe to deploy.\n`);
  assert.equal(warned.status, 0);
  assert.equal(warned.stdout, "::warning file=a.sql::drops a\nMigrations are not safe to deploy.\n");
  // Node also exits with 1 when the check crashes, before or after its first finding.
  for (const [code, said] of [["1", ""], ["1", finding], ["2", ""], ["137", finding]]) {
    assert.notEqual(run(code, said).status, 0, `a check that stopped with ${code} passes`);
  }
});

test("every job that checks out code does not keep the token unless it pushes", () => {
  for (const { file, text } of workflows) {
    for (const [name, block] of Object.entries(jobs(text))) {
      for (const step of steps(block)) {
        if (!/uses: actions\/checkout@/.test(step)) continue;
        if (/persist-credentials: true/.test(step)) {
          assert.ok(canWrite(block), `${file} ${name} keeps checkout credentials but never writes`);
        }
      }
    }
  }
});

const actions = readdirSync(join(__dirname, "..", "actions")).map((d) => ({
  file: `actions/${d}/action.yml`,
  text: readFileSync(join(__dirname, "..", "actions", d, "action.yml"), "utf8").replace(/^\s*#.*\n/gm, ""),
}));
const items = (text) => text.split(/^\s*- (?=(?:name|uses|id|if|run|shell|with|env|continue-on-error):)/m).slice(1);
const onMain = /refs\/heads\/main|default_branch/;
const jobIf = (block) => {
  const m = /^ {4}if: (?:[>|]-?\n((?: {6}.*\n)+)|(.*))/m.exec(header(block));
  return m ? (m[1] ?? m[2]) : "";
};

test("a pull request never saves a cache that main later restores", () => {
  const reachable = [
    ...workflows.filter(({ text }) => /\b(?:pull_request|pull_request_target|workflow_call)\b/.test(triggers(text))),
    ...actions,
  ];
  for (const { file, text } of reachable) {
    for (const step of items(text)) {
      const where = `${file}: ${/name: (.*)/.exec(step)?.[1] ?? step.split("\n")[0]}`;
      assert.doesNotMatch(step, /uses: actions\/cache@/, `${where} saves on every branch: use cache/restore and a main-only cache/save`);
      if (/uses: actions\/cache\/save@/.test(step)) assert.match(/^\s*if: (.*)/m.exec(step)?.[1] ?? "", onMain, `${where} must save only on main`);
      if (/uses: Swatinem\/rust-cache@/.test(step)) assert.match(/save-if: (.*)/.exec(step)?.[1] ?? "", onMain, `${where} needs a main-only save-if`);
      if (/uses: astral-sh\/setup-uv@/.test(step)) assert.match(/save-cache: (.*)/.exec(step)?.[1] ?? "", onMain, `${where} needs a main-only save-cache`);
      if (/uses: actions\/setup-node@/.test(step)) assert.match(step, /package-manager-cache: false/, `${where} caches on every branch`);
      if (/uses: actions\/setup-go@/.test(step)) assert.match(step, /cache: false/, `${where} caches on every branch`);
    }
  }
});

test("deploy-preview.yml deploys only a same-repository pull request", () => {
  const { text } = workflows.find(({ file }) => file === "deploy-preview.yml");
  const all = jobs(text);
  const needs = (block) => /^ {4}needs: \[?([\w-]+)/m.exec(block)?.[1];
  assert.match(jobIf(all.confirm), /head\.repo\.full_name == github\.repository/, "confirm must refuse a fork's pull request");
  for (const [name, block] of Object.entries(all)) {
    assert.doesNotMatch(jobIf(block), /always\(\)|!cancelled\(\)/, `${name} must not run when confirm refused`);
    let at = name;
    for (let hops = 0; at !== "confirm" && hops < 10; hops++) at = needs(all[at]);
    assert.equal(at, "confirm", `${name} must need confirm, directly or through another job`);
  }
});

test("build-bundle.yml builds without any deploy credential", () => {
  const { text } = workflows.find(({ file }) => file === "build-bundle.yml");
  assert.doesNotMatch(text, /\$\{\{(?:(?!\}\}).)*\bsecrets\b/i, "the build holds no secret: the deploy job downloads the archive");
  assert.doesNotMatch(text, /: write\b|write-all/, "the build needs no write permission");
});

test("release.yml never cancels or drops a queued release, and announcing never fails one", () => {
  const { text } = workflows.find(({ file }) => file === "release.yml");
  const top = /^concurrency:\n((?: {2}.*\n)+)/m.exec(text)?.[1] ?? "";
  assert.match(top, /cancel-in-progress: false/, "a running publisher must never be cancelled");
  assert.match(top, /queue: max/, "every pending release must stay queued");
  const announce = items(text).find((step) => /DISCORD_RELEASE_WEBHOOK_URL/.test(step) && /run: /.test(step));
  assert.match(announce ?? "", /continue-on-error: true/, "announcing must never fail a public release");
});

test("a probe's cleanup job runs whatever happened to the probe", () => {
  for (const { file, text } of workflows) {
    for (const [name, block] of Object.entries(jobs(text))) {
      if (!/^ {4}needs: probe$/m.test(block)) continue;
      assert.match(/^ {4}if: (.*)/m.exec(header(block))?.[1] ?? "", /^always\(\)/, `${file} ${name} must start its if with always()`);
    }
  }
});

test("osv-scanner.toml accepts an advisory only with a reason and a review date", () => {
  const text = readFileSync(join(__dirname, "..", "..", "osv-scanner.toml"), "utf8");
  for (const entry of text.split(/^\[\[IgnoredVulns\]\]$/m).slice(1)) {
    assert.match(entry, /^reason = "\S/m, `${entry.trim()}: no reason`);
    assert.match(entry, /^ignoreUntil = \d{4}-\d{2}-\d{2}/m, `${entry.trim()}: no ignoreUntil`);
  }
});
