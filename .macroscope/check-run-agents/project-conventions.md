---
title: Project Conventions
model: gpt-6-1-sol
reasoning: low
input: incremental
tools:
  - browse_code
  - modify_pr
include:
  - "**/*.rs"
  - "**/*.mjs"
  - "openapi/**"
  - "errors/**"
  - "registry/**"
  - "migrations/**"
exclude:
  - "**/tests/**/*.rs"
  - "test/**"
  - "generated/**"
requires:
  - Check
maxBudgetPerRun: 5
maxBudgetPerPR: 25
conclusion: neutral
showToolCalls: true
---

# Project conventions review

- `/v1` changes are additive only; an existing error `code` is never renamed or removed.
- A contract change edits the sources (`openapi/openapi.src.yaml`, `errors/catalogue.yaml`, `registry/operations.yaml`) and commits the regenerated files with them; generated files are never edited by hand.
- Examples and tests use synthetic data; no credentials, production values, personal data or internal identifiers in public files.
- TODO(owner): more conventions a reviewer agent must enforce, one bullet each.
