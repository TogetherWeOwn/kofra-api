---
name: verify-cost-analytics-bridge
description: Verify that both scheduled cost analytics interfaces cannot send an AbortSignal across the Worker Loader bridge, keep the 15s bridge timeout, and separate failed reads from measured zeros. Use before and after editing workers/kofra-api/cost-telemetry/analytics.mjs, workers/kofra-api/cost-telemetry/runtime.mjs, or the Cloudflare analytics branch of workers/kofra-api/private-fetch.mjs.
---

# Verify cost analytics bridge

**Promise.** Every scheduled GraphQL and Analytics Engine SQL request crosses the private Worker Loader bridge without a caller `AbortSignal`, runs under the 15 second timeout in `private-fetch.mjs`, stores measured zeros (leaving missing zero-point `streamedDownloads` days absent to retry without logging an error, while preserving any existing snapshot), and leaves failed reads absent so reports return `null`.

**Harm if broken.** A caller `AbortSignal` throws `DataCloneError` before leaving the Worker and stops all 13 cost sources from writing rows, a missing timeout hangs cron slots, and mixing failed reads with measured zeros corrupts daily cost reports.

## Check a change

Your change applies here if it edits any file in the [coverage table](#coverage).

```sh
pnpm run lint
node --test test/cost-telemetry.test.mjs test/private-fetch.test.mjs
node .agents/skills/verify-cost-analytics-bridge/self-test.mjs
```

Run `self-test.mjs` after changing a guard, lint rule, type contract, or test. It copies only the required files into a temporary directory (skipping `.dev.vars` and other untracked worker files), injects eight regressions one at a time, requires structured `test:fail` events for named tests, and removes the temporary directory before setting the exit code.

| Line | Action |
| --- | --- |
| `ok` | Current code passes ESLint, TypeScript, and the focused tests. |
| `BROKEN` | Current code breaks the contract. Fix the code. |
| `caught` | The injected regression failed the expected gate. |
| `MISSED` | A gate let the injected regression pass. Strengthen that gate. |
| `GONE` | A guard moved or changed shape. Update `BREAKS` in `self-test.mjs`. |

Check `CostAnalyticsBridge.tla` with `protected.cfg` and `view.mjs` using `/statechart`. Keep `/statechart` output outside the repository checkout. When `/statechart` reports a broken invariant, replay the shortest counterexample against the real code in `analytics.mjs`, `runtime.mjs`, or `private-fetch.mjs` to separate a real bug from model drift.

## Coverage

Sync commit: `524c45b2b6ff9f4f9bf04f9ab5ed928f419dcec1`.

| Check | Code covered | What it proves |
| --- | --- | --- |
| ESLint bridge rules in `eslint.config.js` | `analytics.mjs`, `runtime.mjs` | Blocks `AbortSignal`, `AbortController`, `signal` properties, direct `fetch()`, and `fetcher()` calls outside `sendAnalytics` |
| Static JSDoc check in `tools/tsconfig.cost-telemetry-bridge.json` | `analytics.mjs`, `runtime.mjs` | Enforces `BridgeRequestInit` with `signal?: never` and `FailureStage` |
| `sendAnalytics` and `assertBridgeSafeInit` | `analytics.mjs`, `runtime.mjs` | One bridge-safe POST owner for GraphQL and SQL, plus a runtime boundary guard |
| Focused tests in `test/cost-telemetry.test.mjs` and `test/private-fetch.test.mjs` | `analytics.mjs`, `runtime.mjs`, `private-fetch.mjs` | Real workerd Worker Loader delivery for all 13 sources, 15s bridge timeout preservation, mid-body abort classification, and measured zero versus failed read separation |
| `CostAnalyticsBridge.tla` with `protected.cfg` | `analytics.mjs`, `runtime.mjs`, `private-fetch.mjs` | Exhaustive check of all 71 states across both interfaces, prior snapshots, timeout, failure stages, and measured zeros |

Inspect changes since the sync commit with this command:

```sh
git diff 524c45b2b6ff9f4f9bf04f9ab5ed928f419dcec1 -- \
  workers/kofra-api/cost-telemetry/analytics.mjs \
  workers/kofra-api/cost-telemetry/runtime.mjs \
  workers/kofra-api/private-fetch.mjs \
  eslint.config.js \
  tools/tsconfig.cost-telemetry-bridge.json
```

## Bounds and assumptions

- **Interfaces modeled.** GraphQL (`measure`), `downloads`, and `streamedDownloads` (`measureDownloads`), with prior D1 state either `absent` or `positive`.
- **Single-source step.** The model checks one `(day, source)` execution per cron tick across all failure stages (`request`, `http_status`, `rejected`, `write`) and valid outcomes (`measured_zero`, `zero_points`, `positive`). Concurrency batching of 3 sources per `Promise.all` is omitted because each source owns an independent D1 key.
- **Timeout mechanism.** The model abstracts the 15 second timer in `private-fetch.mjs` as a boolean guard (`EnforceBridgeTimeout`). Both `test/private-fetch.test.mjs` and `test/cost-telemetry.test.mjs` verify the exact `15_000` ms timer value.
- **Not covered.** Pricing arithmetic, storage unit conversions, spend alert delivery, live Cloudflare responses, and account routes.

## Update the check

1. Compare changed code against the [coverage table](#coverage) and update `CostAnalyticsBridge.tla`, `protected.cfg`, or `view.mjs` where behavior changed intentionally.
2. Add or update entries in `BREAKS` inside `self-test.mjs` for any new or renamed guard.
3. Run `pnpm run lint`, the focused tests, `self-test.mjs`, and `/statechart`. Every break must print `caught`.
4. Advance the sync commit only after every check passes.

Use `/maintain-formal-verification-skill` to reconcile drift after merges that edited covered files without rechecking this skill.
