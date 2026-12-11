const assert = require("node:assert/strict");
const { readdirSync, readFileSync } = require("node:fs");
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
    assert.doesNotMatch(top, /secrets\./, "workflow-level env holds a secret");
    for (const [name, block] of Object.entries(jobs(text))) {
      if (/^ {4}uses: /m.test(block)) continue;
      const env = /^ {4}env:\n((?: {6}.*\n)*)/m.exec(header(block))?.[1] ?? "";
      assert.doesNotMatch(env, /secrets\./, `${name} puts a secret in job-level env`);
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
  assert.doesNotMatch(text, /secrets\./, "the build holds no secret: the deploy job downloads the archive");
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
