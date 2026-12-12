---
title: Test Signal
model: gpt-6-1-terra
reasoning: medium
input: incremental
tools:
  - browse_code
  - modify_pr
# An explicit include overrides ignore.md, which skips test files for every other check.
include:
  - "**/tests/**/*.rs"
  - "test/**/*.test.mjs"
  - "sdk/**/test/**"
  - "sdk/python/tests/**"
  - "sdk/go/**/*_test.go"
exclude:
  - "generated/**"
requires:
  - Check
maxBudgetPerRun: 1
maxBudgetPerPR: 5
conclusion: neutral
---

# Test signal review

Review only the tests this pull request adds or grows. Tests it moves, renames, or deletes are not findings. Read `docs/internals/15_testing.md` (`## What to test`) first. Flag each new test that misses its keep bar and ask to delete, trim, fold, or move it down a layer.

Also flag **permission edges**: a change to scopes, roles, token delegation or the console entry point without a test that a weaker credential is refused.

Leave each finding as a brief inline comment on the new test with one concrete fix. Ask only for fewer or smaller tests, never for more coverage.

When there are no findings, make the entire final response exactly `All clear` on one line with nothing else.
