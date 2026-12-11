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

- A `/v1` change never changes a field's type, narrows a limit, makes a request field required or drops a response header. CI catches removed names, not these.
- Examples and tests use synthetic data; no credentials, production values, personal data or internal identifiers in public files.
- `kofra-api-core` reaches nothing outside the process except through the traits in `ports.rs`.
- Every error answer is a catalogued problem with a request ID; no ad hoc error bodies.
- A query or loop that grows with a customer's data has a limit or pagination.
