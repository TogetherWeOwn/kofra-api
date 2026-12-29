---
name: verify-cost-analytics-bridge
description: Check scheduled GraphQL and Analytics Engine SQL requests for caller signals, timeout regressions and incorrect handling of missing data. Use when editing entry.mjs, cost-telemetry/analytics.mjs, cost-telemetry/runtime.mjs or private-fetch.mjs in workers/kofra-api.
---

# Verify cost analytics bridge

A caller signal can cause a Worker Loader DataCloneError before Cloudflare receives the request. The private fetch handler owns the 15 second timeout.

## Check a change

Run from the repository root with dependencies installed.

```sh
pnpm run lint
node --test test/cost-telemetry.test.mjs test/private-fetch.test.mjs
node .agents/skills/verify-cost-analytics-bridge/self-test.mjs
```

The self-test copies allowlisted inputs to a temporary directory, runs ESLint, TypeScript and the focused tests, then injects one fault at a time. Look for `ok` followed by `caught` for every check. Investigate `BROKEN` on the original code, `MISSED` for an unexpected result or `GONE` for a stale mutation. Update `BREAKS` when a guard changes. Test mutations must fail the named top-level test.

## Coverage

- ESLint rejects AbortSignal and AbortController identifiers and object properties named signal in analytics.mjs, runtime.mjs and entry.mjs. Only the first two files restrict direct fetch and fetcher calls. The rules match syntax and can miss aliases or dynamically computed keys.
- The bridge TypeScript project checks the collector and request builder. A negative fixture verifies that a supplied AbortSignal fails the request type check.
- The collector test injects a signal into the shared POST builder and checks that no request reaches the bridge callback. A separate workerd fixture exercises both interfaces through the private bridge with synthetic responses for all 13 sources. It substitutes a handler for entry.mjs and omits the Rust build.
- The timeout test checks the 15 second timer. The data tests distinguish measured zero from a failed read and classify a mid-body abort as rejected. A failed refresh writes no replacement and keeps an existing snapshot. When no snapshot exists, the tested report fields return null. A streamed download with no sample points leaves a missing day absent for retry. A sampled zero is stored.

## Model limits

Use /statechart with CostAnalyticsBridge.tla, protected.cfg and view.mjs in this folder. Keep output outside the checkout. Compare any counterexample with the implementation before changing code. The model considers one source and day, an absent or positive prior snapshot, and a boolean timeout guard. It omits parallel collection, timer scheduling and live Cloudflare behavior.
