const assert = require("node:assert/strict");
const { test } = require("node:test");
const { decide } = require("./ci-changes.cjs");

const all = { typecheck: true, build: true, test: true };

test("a path no rule names runs everything", () => {
  assert.deepEqual(decide(["newdir/main.rs"], false), { affected: ["everything"], outputs: all });
});

test("an unresolved diff runs everything", () => {
  assert.deepEqual(decide(null, false), { affected: ["everything"], outputs: all });
});

test("docs alone run nothing, and source runs every gate", () => {
  assert.deepEqual(decide(["docs/a.md", "README.md"], false).affected, []);
  assert.deepEqual(decide(["crates/x/src/lib.rs"], false).outputs, all);
});
