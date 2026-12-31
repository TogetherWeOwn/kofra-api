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

test("only a manual run starts a workflow that can reach production", () => {
  const reaching = workflows.filter(({ text }) => reachesProduction(text));
  assert.ok(reaching.some(({ file }) => file === "deploy-production.yml"), "deploy-production.yml is not recognized");
  for (const { file, text } of reaching) {
    // Its schedule has one job without an environment, tested below.
    const events = file === "onboard-probe.yml" ? ["schedule", "workflow_dispatch"] : ["workflow_dispatch"];
    assert.deepEqual(startsOn(text), events, `${file} can reach production without a manual run`);
  }
});

const productionTag = "refs/tags/production-20261228-180000";
const ownIf = (block) =>
  (/^ {4}if:(.*\n(?: {6,}.*\n)*)/m.exec(header(block))?.[1] ?? "true").replace(/^\s*[>|]-?\s*\n/, "").replace(/\$\{\{|\}\}/g, "").trim();
const needed = (block) => {
  const [, inline, list] = /^ {4}needs:(.*)\n((?: {6}- .*\n)*)/m.exec(header(block)) ?? [null, "", ""];
  return `${inline}\n${list}`.match(/[\w-]+(?=[\s,\]]|$)/g)?.filter((name) => name !== "-") ?? [];
};
// A condition that reads a value this test doesn't vary fails the test instead of passing unseen.
const strict = (context, values) =>
  new Proxy(values, {
    get(target, key) {
      assert.ok(key in target, `Give this test values for ${context}.${String(key)}`);
      return target[key];
    },
  });
// Whether a job can start on `ref` for some event, attempt and result of the jobs it needs. A job that needs a skipped
// one is skipped too, unless its own condition asks for the state of the run.
function canStart(all, name, ref, inputs = {}, events = ["workflow_dispatch", "schedule", "push"], attempts = [1, 2], fixedNeeds = {}) {
  const condition = ownIf(all[name]);
  const needs = needed(all[name]);
  const asks = /\b(?:always|cancelled|failure|success)\(\)/.test(condition);
  // A partial rerun keeps the result and outputs of each prerequisite it skipped.
  const succeeded = (need) => fixedNeeds[need]
    ? fixedNeeds[need].result === "success"
    : canStart(all, need, ref, inputs, events, attempts, fixedNeeds);
  if (!asks && !needs.every(succeeded)) return false;
  const evaluate = new Function("github", "inputs", "needs", "startsWith", "always", "cancelled", "failure", `return (${condition})`);
  const [, type, refName] = /^refs\/(head|tag)s\/(.+)$/.exec(ref);
  const known = { repository: "TogetherWeOwn/kofra-api", ref, ref_name: refName, ref_type: type === "head" ? "branch" : "tag" };
  const runs = events.flatMap((event_name) =>
    attempts.flatMap((run_attempt) => [true, false].map((ref_protected) => ({ ...known, event_name, run_attempt, ref_protected }))),
  );
  return runs.some((github) => ["success", "failure"].some((result) =>
    evaluate(
      strict("github", github),
      strict("inputs", inputs),
      Object.fromEntries(needs.map((need) => [need, fixedNeeds[need] ?? { result, outputs: { pending: "true", attempt: 1, tag: productionTag } }])),
      (value, prefix) => value.startsWith(prefix),
      () => true,
      () => false,
      () => result === "failure",
    ),
  ));
}
const environmentName = (block) => {
  const [, inline, nested] = /^ {4}environment:(.*)\n((?: {6}.*\n)*)/m.exec(block) ?? [null, "", ""];
  const value = `${inline}\n${nested}`;
  return (/\bname["']?: *["']?(\$\{\{.*?\}\}[\w-]*|[\w-]+)/.exec(value)?.[1] ?? value).trim();
};
// An expression can be `production`.
const productionJobs = (all) =>
  all.flatMap(({ file, text }) =>
    Object.entries(jobs(text))
      .filter(([, block]) => /production|\$\{\{/i.test(environmentName(block)))
      .map(([name]) => ({ file, name, all: jobs(text) })),
  );

test("a job gets a production environment only on a production- tag", () => {
  for (const [environment, count] of [
    [" production", 1],
    ["\n      name: production", 1],
    ["\n      name: 'production'", 1],
    ['\n      "name": "production"', 1],
    [" 'production'", 1],
    [" {\n      name: production }", 1],
    [" { name: production, deployment: false }", 1],
    [" ${{ inputs.target }}", 1],
    ["\n      url: https://example.com\n      name: ${{ inputs.target || 'production' }}", 1],
    [" staging", 0],
    ["\n      name: staging\n      url: ${{ steps.x.outputs.url }}", 0],
  ]) {
    const text = `on: workflow_dispatch\njobs:\n  new:\n    environment:${environment}\n    steps:\n      - run: true\n`;
    const found = productionJobs([{ file: "new.yml", text }]);
    assert.equal(found.length, count, environment);
    for (const { all, name } of found) assert.equal(canStart(all, name, "refs/heads/main"), true, "a job without a condition passes");
  }
  const tagOr = (more) => ({ new: `    if: startsWith(github.ref, 'refs/tags/production-') || ${more}\n    steps:\n` });
  for (const more of ["github.run_attempt > 1", "github.event_name == 'schedule'", "github.ref_name == 'main'", "!github.ref_protected"]) {
    assert.equal(canStart(tagOr(more), "new", "refs/heads/main"), true, more);
  }
  assert.throws(() => canStart(tagOr("github.actor == 'x'"), "new", "refs/heads/main"), /values for github\.actor/);
  const found = productionJobs(workflows);
  assert.deepEqual(found.map(({ file, name }) => `${file} ${name}`).sort(), [
    "deploy-production.yml deploy_production",
    "onboard-probe.yml erase",
    "onboard-probe.yml probe",
    "onboard-probe.yml s3_cleanup",
    "onboard-probe.yml s3_probe",
  ]);
  const checks = ["onboarding", "s3", "s3-cleanup", "both"];
  const production = checks.map((check) => ({ check, target: "production", schedule_run: undefined }));
  for (const { file, name, all } of found) {
    assert.ok(production.some((input) => canStart(all, name, productionTag, input)), `${file} ${name} refuses the tag`);
    for (const ref of ["refs/heads/main", "refs/heads/production-x", "refs/tags/main", "refs/tags/v2026.1228.0", "refs/tags/preproduction-1", "refs/tags/production", "refs/tags/productionTest"]) {
      for (const input of production) assert.equal(canStart(all, name, ref, input), false, `${file} ${name} gets production on ${ref}`);
    }
  }
  const probe = jobs(workflow("onboard-probe.yml"));
  for (const name of ["probe", "erase", "s3_probe", "s3_cleanup"]) {
    const starts = (ref) => checks.some((check) => canStart(probe, name, ref, { check, target: "staging", schedule_run: undefined }));
    assert.equal(starts("refs/heads/main"), true, `${name} does not probe staging from main`);
    assert.equal(starts(productionTag), false, `${name} probes staging from a tag`);
  }
  for (const target of ["production", "staging"]) {
    for (const ref of ["refs/heads/main", productionTag]) {
      const right = (target === "production") === (ref === productionTag);
      assert.equal(canStart(probe, "wrong_ref", ref, { check: "s3", target }), !right, `${target} on ${ref}`);
    }
  }
  for (const [target, ref] of [["production", productionTag], ["staging", "refs/heads/main"]]) {
    for (const name of ["probe", "erase", "s3_probe", "s3_cleanup"]) {
      assert.equal(canStart(probe, name, ref, { check: "both", target, schedule_run: undefined }), true, `${name} skips the combined probe`);
    }
  }
});

test("a deploy on the wrong ref fails without entering the production jobs", () => {
  const all = jobs(workflow("deploy-production.yml"));
  const enabled = (ref) => Object.keys(all).filter((name) => canStart(all, name, ref));
  assert.deepEqual(enabled(productionTag), ["build", "deploy_production"]);
  for (const ref of ["refs/heads/main", "refs/heads/production-1", "refs/tags/main"]) {
    assert.deepEqual(enabled(ref), ["wrong_ref"]);
  }
  const script = all.wrong_ref.split(/^ {6}- run: \|\n/m)[1].replace(/^ {10}/gm, "");
  const result = spawnSync("bash", ["-e", "-c", script], { encoding: "utf8" });
  assert.equal(result.status, 1);
  assert.match(result.stdout, /::error::.*production- tag/);
  assert.doesNotMatch(all.wrong_ref, /environment:|\bsecrets\b|\buses:/m);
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
  const found = workflows.filter(({ file, text }) => {
    if (allowed.includes(file)) return false;
    if (file === "onboard-probe.yml") {
      const start = jobs(text).scheduled_start;
      text = text.replace(start, start.replace(/^      actions: write$/m, ""));
    }
    return starts(text) && startsOn(text).some((name) => name !== "workflow_dispatch");
  });
  assert.deepEqual(found.map(({ file }) => file), []);
});

test("the schedule only dispatches both probes after the read-only release lookup", () => {
  const all = jobs(workflow("onboard-probe.yml"));
  const none = { check: undefined, target: undefined, schedule_run: undefined };
  assert.deepEqual(Object.keys(all).filter((name) => canStart(all, name, "refs/heads/main", none, ["schedule"])), ["scheduled_target", "scheduled_start"]);
  assert.equal(canStart(all, "scheduled_start", "refs/heads/main", none, ["workflow_dispatch", "push"]), false);
  assert.equal(canStart(all, "scheduled_start", "refs/heads/main", none, ["schedule"], [2]), false);
  assert.equal(canStart(all, "scheduled_start", productionTag, none, ["schedule"]), false);
  assert.equal(canStart(all, "scheduled_start", "refs/heads/main", none, ["schedule"], [1], {
    scheduled_target: { result: "success", outputs: { tag: "" } },
  }), false);
  assert.deepEqual(Object.keys(all).filter((name) => /^ {6}\S+: write/m.test(header(all[name]))), ["scheduled_start"]);
  const start = all.scheduled_start;
  assert.match(start, /^ {4}permissions:\n {6}actions: write\n {6}contents: read\n {4}steps:/m);
  assert.doesNotMatch(start, /^ {4}environment:|\bsecrets\b|\buses:/m);
  for (const name of ["scheduled_target", "verify_schedule"]) {
    assert.match(all[name], /^ {6}actions: read$/m);
    assert.doesNotMatch(all[name], /environment:|\bsecrets\b|\bwrite\b/m);
    assert.match(all[name], /\.github\/scripts\/probe-release\.sh/);
  }
  const input = { check: "both", target: "production", schedule_run: "401" };
  for (const job of ["probe", "erase", "s3_probe", "s3_cleanup"]) {
    assert.equal(canStart(all, job, productionTag, input, ["workflow_dispatch"], [1], {
      verify_schedule: { result: "success" },
    }), true, job);
    for (const result of ["failure", "skipped", "cancelled"]) {
      assert.equal(canStart(all, job, productionTag, input, ["workflow_dispatch"], [1], {
        verify_schedule: { result },
      }), false, `${job} can use production after verification ${result}`);
    }
  }
});

test("retrying only the dispatcher cannot send the scheduled probe twice", () => {
  const all = jobs(workflow("onboard-probe.yml"));
  const retained = { scheduled_target: { result: "success", outputs: { tag: "production-20261228-180000" } } };
  const dispatch = (attempt) => canStart(all, "scheduled_start", "refs/heads/main", {}, ["schedule"], [attempt], retained);
  assert.equal(dispatch(1), true);
  assert.equal(dispatch(2), false);
  assert.equal(dispatch(3), false);
});

for (const name of ["probe", "erase", "s3_probe", "s3_cleanup"]) {
  test(`${name} refuses a retained scheduled verification on a partial rerun`, () => {
    const all = jobs(workflow("onboard-probe.yml"));
    const retained = { verify_schedule: { result: "success" }, s3_probe: { result: "failure" } };
    const start = (attempt, schedule_run, check = "both") =>
      canStart(all, name, productionTag, { check, target: "production", schedule_run }, ["workflow_dispatch"], [attempt], retained);
    assert.equal(start(1, "401"), true);
    assert.equal(start(2, "401"), false);
    assert.equal(start(2, undefined), true);
    if (name === "s3_cleanup") assert.equal(start(2, undefined, "s3-cleanup"), true);
  });
}

test("scheduled probes use a deployed tag and recheck it before entering production", () => {
  const all = jobs(workflow("onboard-probe.yml"));
  const shell = (job) => all[job].split(/^ {8}run: \|\n/m)[1].replace(/^ {10}/gm, "");
  const cwd = join(__dirname, "..", "..");
  const bin = mkdtempSync(join(tmpdir(), "probe-start-"));
  try {
    const log = join(bin, "log");
    writeFileSync(
      join(bin, "gh"),
      `#!/bin/bash
case "$*" in
  "api repos/o/r/actions/runs/401") echo "$SCHEDULE" ;;
  "api --paginate repos/o/r/actions/workflows/deploy-production.yml/runs?event=workflow_dispatch&per_page=100")
    [[ $DEPLOYS != fail ]] || exit 1
    printf '%s\\n' "$DEPLOYS"
    ;;
  "api repos/o/r/actions/runs/400/jobs?per_page=100") echo "$OLD_JOB" ;;
  "api repos/o/r/actions/runs/402/jobs?per_page=100") echo "$LATEST_JOB" ;;
  "api --paginate repos/o/r/actions/runs/402/jobs?filter=all&per_page=100") echo "$ALL_JOBS" ;;
  "api repos/o/r/commits/tags/$TAG_PATH") echo "$TAGGED" ;;
  "workflow run onboard-probe.yml --ref "*) echo "$*" >> "$LOG"; exit "$DISPATCH_EXIT" ;;
  *) echo "Unexpected gh call: $*" >&2; exit 1 ;;
esac
`,
      { mode: 0o755 },
    );
    const tag = "production-20261231-000000";
    const sha = "a".repeat(40);
    const deployed = { id: 400, status: "completed", head_branch: tag, head_sha: sha, updated_at: "2026-12-31T00:01:00Z" };
    const later = { ...deployed, id: 402, head_branch: "production-20261231-060000", updated_at: "2026-12-31T06:02:00Z" };
    const hotfix = { ...later, head_branch: "production-hotfix#1", updated_at: "2026-12-31T00:02:00Z" };
    const unrecognized = [null, "main", "preproduction-1", "production-nested/path"].map((head_branch) => ({ ...later, head_branch }));
    const page = (...workflow_runs) => JSON.stringify({ workflow_runs });
    const job = (conclusion, step) => JSON.stringify({
      jobs: [{ name: "Deploy production", conclusion, steps: [{ name: "Apply the database migrations and deploy", conclusion: step }] }],
    });
    const successfulJob = job("success", "success");
    const failedPreflight = job("failure", "skipped");
    const failedAfterUpdate = job("failure", "success");
    const retried = (...attempts) => JSON.stringify({ jobs: attempts.flatMap((attempt) => JSON.parse(attempt).jobs) });
    const env = {
      PATH: `${bin}:${process.env.PATH}`, LOG: log, GH_REPO: "o/r", GITHUB_RUN_ID: "401",
      SCHEDULE: JSON.stringify({ event: "schedule", head_branch: "main", path: ".github/workflows/onboard-probe.yml", created_at: "2026-12-31T06:00:00Z" }),
      OLD_JOB: successfulJob, LATEST_JOB: successfulJob, TAGGED: JSON.stringify({ sha }), TAG_PATH: tag,
    };
    const run = (args, overrides) => spawnSync("bash", args, { cwd, env: { ...env, ...overrides }, encoding: "utf8" });
    const select = (overrides) => run([".github/scripts/probe-release.sh", "401"], overrides);
    for (const [label, overrides, code, expected] of [
      ["no tagged success", { DEPLOYS: page(...unrecognized) }, 0, ""],
      ["most recent deployed tag across pages", { DEPLOYS: `${page(...unrecognized)}\n${page(deployed)}` }, 0, tag],
      ["allowed hotfix tag", { DEPLOYS: page(deployed, hotfix), TAG_PATH: encodeURIComponent(hotfix.head_branch) }, 0, hotfix.head_branch],
      ["delayed across a newer deploy", { DEPLOYS: page(deployed, later) }, 0, ""],
      ["new release still applying", { DEPLOYS: page(deployed, { ...later, status: "in_progress" }) }, 0, ""],
      ["green run with a skipped deploy", { DEPLOYS: page(deployed, later), LATEST_JOB: job("skipped", "skipped") }, 0, tag],
      ["failed preflight keeps the previous deploy", { DEPLOYS: page(deployed, later), LATEST_JOB: failedPreflight }, 0, tag],
      ["newer failure after a production write", { DEPLOYS: page(deployed, later), LATEST_JOB: failedAfterUpdate }, 1, ""],
      ["repeated preflight failure keeps the previous deploy", { DEPLOYS: page(deployed, { ...later, run_attempt: 2 }), LATEST_JOB: failedPreflight, ALL_JOBS: retried(failedPreflight, failedPreflight) }, 0, tag],
      ["failed preflight after an earlier production write", { DEPLOYS: page(deployed, { ...later, run_attempt: 2 }), LATEST_JOB: failedPreflight, ALL_JOBS: retried(failedAfterUpdate, failedPreflight) }, 1, ""],
      ["interrupted production write", { DEPLOYS: page(deployed, later), LATEST_JOB: job("cancelled", "cancelled") }, 1, ""],
      ["unrecognized deploy steps", { DEPLOYS: page(deployed, later), LATEST_JOB: JSON.stringify({ jobs: [{ name: "Deploy production", conclusion: "failure", steps: [] }] }) }, 1, ""],
      ["moved tag", { DEPLOYS: page(deployed), TAGGED: JSON.stringify({ sha: "b".repeat(40) }) }, 1, ""],
      ["API failed", { DEPLOYS: "fail" }, 1, ""],
    ]) {
      const { status, stderr, stdout } = select(overrides);
      assert.equal(status, code, `${label}: ${stderr}`);
      assert.equal(stdout, expected ? `${expected}\t${sha}\n` : "", label);
    }
    const selected = select({ DEPLOYS: page(deployed) }).stdout.trim().split("\t")[0];
    for (const code of [0, 1]) {
      writeFileSync(log, "");
      assert.equal(run(["-e", "-c", shell("scheduled_start")], { PRODUCTION_TAG: selected, DISPATCH_EXIT: String(code) }).status, code);
      assert.equal(readFileSync(log, "utf8"), `workflow run onboard-probe.yml --ref ${tag} -f check=both -f target=production -f samples=3 -f schedule_run=401\n`);
    }
    const child = (overrides) => run(["-e", "-c", shell("verify_schedule")], {
      SCHEDULE_RUN: "401", GITHUB_REF: `refs/tags/${tag}`, GITHUB_REF_NAME: tag, GITHUB_SHA: sha,
      PROBE_CHECK: "both", PROBE_TARGET: "production", ...overrides,
    });
    assert.equal(child({ DEPLOYS: page(deployed) }).status, 0);
    assert.equal(child({ DEPLOYS: page(deployed, later) }).status, 1);
    assert.equal(child({ DEPLOYS: page(deployed, later), LATEST_JOB: job("failure", "success") }).status, 1);
    assert.equal(child({ DEPLOYS: page(deployed), GITHUB_SHA: "c".repeat(40) }).status, 1);
    assert.equal(child({ DEPLOYS: page(deployed), GITHUB_REF: "refs/heads/main" }).status, 1);
    assert.equal(child({ DEPLOYS: page(deployed), SCHEDULE_RUN: "402" }).status, 1);
    assert.equal(child({ DEPLOYS: page(deployed), SCHEDULE: JSON.stringify({ event: "workflow_dispatch", head_branch: "main", path: ".github/workflows/onboard-probe.yml", created_at: "2026-12-31T06:00:00Z" }) }).status, 1);
  } finally {
    rmSync(bin, { recursive: true });
  }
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

  assert.match(header(check), /^ {4}if: \$\{\{ always\(\) \}\}$/m, "Check must run even when a dependency fails");
  const checkStep = steps(check).find((step) => /^ {8}run: \|$/m.test(step));
  assert.ok(checkStep, "Check's aggregate script is missing");
  const inputBlock = /^ {8}env:\n((?: {10}.*\n)+)/m.exec(checkStep)?.[1] ?? "";
  assert.match(inputBlock, /^ {10}EVENT_NAME: \$\{\{ github\.event_name \}\}$/m, "Check requires the actual event");
  assert.match(inputBlock, /^ {10}RESULTS: \$\{\{ toJSON\(needs\) \}\}$/m, "Check requires dependency results");
  const script = /^ {8}run: \|\n((?: {10}.*\n)+)/m.exec(checkStep)[1].replace(/^ {10}/gm, "");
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
      if (!needed(block).includes("probe")) continue;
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
