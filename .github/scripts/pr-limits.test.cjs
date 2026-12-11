const assert = require("node:assert/strict");
const { test } = require("node:test");
const { decide, parseExemptions } = require("./pr-limits.cjs");

const HOUR = 60 * 60 * 1000;
const now = Date.parse("2026-12-10T12:00:00Z");
const pr = ({ labels = [], updated = now, labeled = {}, mergeable = "CONFLICTING", author = "someone" }) => ({
  labels: { nodes: labels.map((name) => ({ name })) },
  updatedAt: new Date(updated).toISOString(),
  timelineItems: {
    nodes: Object.entries(labeled).map(([name, at]) => ({ label: { name }, createdAt: new Date(at).toISOString() })),
  },
  mergeable,
  author: { login: author },
});

test("a missing, empty or malformed exemption list fails closed", () => {
  assert.throws(() => parseExemptions(""), /no entries/);
  assert.throws(() => parseExemptions("# only a comment\n"), /no entries/);
  assert.throws(() => parseExemptions("github:ok\nnot a login\n"), /malformed/);
  assert.throws(() => parseExemptions("github:ok\ngithub:OK\n"), /duplicate/);
  assert.deepEqual([...parseExemptions("github:Ada\n")], ["ada"]);
});

test("activity after a closing notice sends the pull request back to triage", () => {
  const noticed = now - 80 * HOUR;
  const labels = ["triage:closing"];
  assert.equal(decide(pr({ labels, labeled: { "triage:closing": noticed }, updated: noticed }), new Set(), now), "close-notice");
  assert.equal(
    decide(pr({ labels, labeled: { "triage:closing": noticed }, updated: noticed + HOUR }), new Set(), now),
    "clear-notice",
  );
});

test("activity restarts the conflict window and a pull request is asked to rebase once", () => {
  const labels = ["vouch:unvouched", "needs-rebase"];
  assert.equal(decide(pr({ labels, updated: now - 8 * 24 * HOUR }), new Set(), now), "close-conflict");
  assert.equal(decide(pr({ labels, updated: now - HOUR }), new Set(), now), "skip");
  assert.equal(decide(pr({ labels: ["vouch:unvouched"] }), new Set(), now), "request-rebase");
});

test("an exempt author is never asked to rebase or closed", () => {
  const labels = ["vouch:unvouched", "needs-rebase"];
  assert.equal(decide(pr({ labels, updated: now - 30 * 24 * HOUR, author: "Ada" }), new Set(["ada"]), now), "clear-rebase");
});
