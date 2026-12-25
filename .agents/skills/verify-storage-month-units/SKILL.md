---
name: verify-storage-month-units
description: Prove that contracted 30-day logical and physical storage units cannot use calendar month length while fixed monthly plans retain calendar-day proration. Use before and after any change to workers/kofra-api/cost-telemetry/ or tools/lint/contracted-storage-units.mjs.
---

**The promise.** Physical R2 storage costs and logical storage denominators both use the contracted 30-day storage month (`30 * 10^9` byte-days per GB-month), while fixed monthly plans prorate over actual calendar days (28, 29, 30, or 31). If logical storage uses calendar month length, identical storage reports a lower variable R2 rate in February and a higher rate in December, which distorts the billing margin gate.

Four checks hold this promise together:

1. `workers/kofra-api/cost-telemetry/storage-units.mjs` owns the only 30-day storage conversion and returns private-field branded `ContractedStorageTbMonths` instances. `report.mjs` and `analytics.mjs` never receive calendar month length.
2. `pnpm run typecheck:cost-telemetry` enforces the branded type statically with TypeScript across `workers/kofra-api/cost-telemetry/*.mjs`.
3. `kofra/contracted-storage-units` in `tools/lint/contracted-storage-units.mjs` fails ESLint on local `30e9` constants, calendar month length in storage or report modules, raw storage division, and numeric literals or binary expressions passed directly to `storageUnitRates` (TypeScript and runtime validation cover raw numeric variables and copied objects).
4. `test/cost-telemetry.test.mjs` checks identical synthetic usage across February (28 days), leap-year February (29 days), November (30 days), and December (31 days) for partial windows, single days, full closed months, both logical storage sources, runtime brand rejection, and margin-gate continuity.

## Check a change

Your change matters here if it touches any file in the [coverage table](#coverage).

```sh
pnpm run typecheck:cost-telemetry
pnpm exec eslint workers/kofra-api/cost-telemetry
node --test test/cost-telemetry.test.mjs
cargo test --locked -p kofra-api-worker --lib billing::usage
node .agents/skills/verify-storage-month-units/self-test.mjs
```

Run `self-test.mjs` when you change any storage-unit function, lint rule, tsconfig, or test. It copies the repository into `target/verify-storage-month-units`, injects seven breaks one at a time, and confirms that the expected layers fail on each break. It never edits the checkout.

| Line | What to do |
| --- | --- |
| `ok` | Every check passes on the current code. |
| `BROKEN` | A check fails on the current code. Fix the code before continuing. |
| `caught` | A broken copy failed the expected guard. |
| `MISSED` | A broken copy passed a guard that should catch it. Strengthen the guard before shipping. |
| `GONE` | A target line moved or changed. Update `BREAKS` in `self-test.mjs` to match. |

`self-test.mjs` exits 0 when the real code passes and every break is caught, 1 when the real code fails, and 2 when a guard needs work.

## Formal model

`StorageMonthUnits.tla`, `protected.cfg`, and `view.mjs` in this folder model exact integer cross-multiplied ratios across 28-, 29-, 30-, and 31-day months, single-day, two-day, and full-month windows, and both workspace-sample and portfolio-snapshot sources. Read its results with the pstack `/statechart` skill against `StorageMonthUnits.tla`, `protected.cfg`, and `view.mjs`.

## Coverage

Sync commit: `25049aac19ada74650061379729dd7fb058075a0`.

| Guard | Code it covers | What it shows |
| --- | --- | --- |
| Architecture and runtime brand | `workers/kofra-api/cost-telemetry/storage-units.mjs`, `report.mjs`, `unit-costs.mjs`, `analytics.mjs`, `runtime.mjs` | Only `storage-units.mjs` converts daily bytes or snapshot TB into 30-day storage units; `storageUnitRates` refuses unbranded numbers, copied or proxied units, and forged objects; `report.mjs` has no calendar month length in scope |
| Static type check | `tools/tsconfig.cost-telemetry.json`, `workers/kofra-api/cost-telemetry/*.mjs` | Passing a raw number, copied object, or forged object to `storageUnitRates` or `monthDays` to `buildReport` fails `tsc --noEmit` |
| Actionable ESLint rule | `tools/lint/contracted-storage-units.mjs`, `eslint.config.js` | Local `30e9` constants, calendar month length in `report.mjs`, `analytics.mjs`, or `storage-units.mjs`, raw storage division, and passing `monthDays` to `buildReport` fail lint with a message naming the replacement |
| Behavior tests | `test/cost-telemetry.test.mjs`, `workers/kofra-api/src/billing/usage.rs` | Identical usage produces identical R2 unit rates and margin-gate outcomes across 28-, 29-, 30-, and 31-day months; fixed plans retain calendar proration; customer billing keeps per-period average pricing |

## Bounds and assumptions

- **Calendar months tested.** 28-day February (`2026-02`), 29-day leap-year February (`2028-02`), 30-day November (`2026-11`), and 31-day December (`2026-12`), for 1-day, 2-day, and full-month windows.
- **Logical sources.** Workspace daily coverage rows (`cost_workspace_coverage`) and `portfolioStorage` snapshots.
- **Customer billing.** `workers/kofra-api/src/billing/usage.rs` intentionally averages daily stored bytes over each Stripe billing cycle (`days`) rather than 30 days. That unit test guards that pricing does not drift when storage-unit guards change.
- **Not covered.** Cloudflare changing its R2 30-day contract formula, live Cloudflare Analytics responses, D1 query correctness outside synthetic SQLite fixtures, and Stripe invoice settlement.

## Update the check

1. Compare changed files against the [coverage table](#coverage) and update the lint rule, tsconfig, tests, or TLA+ model where the code changed shape.
2. Add any new guard to `BREAKS` in `self-test.mjs`.
3. Run all five commands above and confirm every break prints `caught`.
4. Move the sync commit forward only after steps 1 to 3 pass.

Use `/maintain-formal-verification-skill` to reconcile changes that skipped this skill.
