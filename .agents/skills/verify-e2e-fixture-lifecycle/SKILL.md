---
name: verify-e2e-fixture-lifecycle
description: Verify that local e2e fixture resources and billing journey teardown always restore state after partial setup, Ctrl-C interruption, and failure. Use before and after any change to workers/kofra-api/e2e/lifecycle.mjs, workers/kofra-api/e2e/run.mjs, workers/kofra-api/e2e/tests/checkout-guard.mjs, workers/kofra-api/e2e/tests/external-mode.mjs, workers/kofra-api/e2e/tests/journey-teardown.mjs, workers/kofra-api/e2e/tests/late-usage.mjs, or tools/lint/e2e-fixture-lifecycle.mjs.
---

Every local e2e Worker, temporary directory, injected SQLite trigger, and synthetic billing journey fixture enters one teardown boundary. Partial setup failures, Ctrl-C interruption, and test failures never leak local processes or temporary files, never mask setup errors with a cleanup assertion, and never leave a journey workspace closed while billing rows remain.

## Check a change

Build the Worker once if `workers/kofra-api/build` is absent, then run these checks from the repository root:

```sh
./workers/kofra-api/build.sh
pnpm run lint
node --test test/e2e-lifecycle.test.mjs
node .agents/skills/verify-e2e-fixture-lifecycle/self-test.mjs
```

When a change affects Worker e2e tests or the Worker build, run the full local Workers suite:

```sh
(cd workers/kofra-api && node --test e2e/run.mjs)
```

Run `/statechart` on `E2eFixtureLifecycle.tla` with `protected.cfg`, `broken-lifecycle.cfg`, `broken-teardown-order.cfg`, and `broken-interrupt.cfg` plus `view.mjs` into a scratch directory outside the checkout. The protected config must exit 0 with all invariants holding. All three broken configs must exit 1 with their shortest counterexamples.

`self-test.mjs` mutates a temporary copy outside the checkout and runs real `node --test e2e/run.mjs` Ctrl-C interruption checks against the built Worker. It exits 0 only when all baseline checks, the real Ctrl-C and same-port rerun check, and every injected regression (including confirmed SQL failure in `drop-miniflare-dispose`) pass. It exits 1 when a baseline check fails and 2 when `workers/kofra-api/build` is absent, a guard disappeared, a probe was inconclusive, or a check missed a regression.

## Coverage

Sync commit `1059209764722da961a942a9e5d29ae900f48540`.

| Check                                              | Code it runs                                                                                    | What it proves                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                   |
| -------------------------------------------------- | ----------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| `test/e2e-lifecycle.test.mjs`                      | `workers/kofra-api/e2e/lifecycle.mjs`, `tools/lint/e2e-fixture-lifecycle.mjs`                   | LIFO cleanup with error isolation, branded `LifecycleScope`, trigger drop on failure, isolated `.dev.vars` and Wrangler configs, attached server process, `SIGINT` followed by `SIGTERM` or `SIGHUP`, mid-stop `exit` fallback, shutdown fences, `EPIPE`/`EIO` cleanup, immediate bounded `/__test/cleanup` timeout and signal abort, occupied-port rejection, real `node --test` Ctrl-C/`SIGHUP` and same-port rerun, `withJourneyFixture` error preservation, and lexically scoped ESLint rejections including renamed and delayed assignments |
| `pnpm run typecheck:e2e`                           | `tools/tsconfig.e2e-lifecycle.json`, `workers/kofra-api/e2e/lifecycle.mjs`                      | Strict JS typechecking on `LifecycleScope` and local Worker contracts                                                                                                                                                                                                                                                                                                                                                                                                                                                                            |
| `kofra/e2e-fixture-lifecycle`                      | `eslint.config.js`, `tools/lint/e2e-fixture-lifecycle.mjs`                                      | Forbids bare, renamed, destructured, and delayed-assignment `mkdtempSync`, `mkdtemp`, `spawn`, `new Miniflare`, `startBillingWorker`, non-read `.dev.vars` references, and non-comment `CREATE TRIGGER` SQL outside the lifecycle owners                                                                                                                                                                                                                                                                                                         |
| `self-test.mjs`                                    | Real `node --test e2e/run.mjs` plus 18 single-guard mutations                                   | Real Ctrl-C during migration, after readiness, and during billing leaves zero processes, closes the port, removes `.dev.vars` and temporary directories, keeps `.wrangler` out of the checkout, passes a same-port rerun, verifies expected guard output on every mutation, and restricts shutdown signals to owned child trees                                                                                                                                                                                                                  |
| `workers/kofra-api/e2e/tests/journey-teardown.mjs` | Local Worker `/operator/v1/fixtures/journey-teardown` and `/operator/v1/fixtures/erase`         | 40 #238 failure-and-retry cases, partial setup stages (`missing`, `user_only`, `setting_up`, `unbilled`, `reserved_no_customer`, `checkout_only`, `inconsistent_no_customer`, `full_billed`), unavoidable `withJourneyFixture` teardown, full erase restoration, and standalone natural process exit on partial migration failure                                                                                                                                                                                                                |
| `E2eFixtureLifecycle.tla`                          | Finite state model of setup, partial failure, Ctrl-C interruption, teardown, retry, and cleanup | Exhaustively checks `NoLeakedLocalResources`, `NoMaskedSetupError`, `NoClosedWorkspaceWithBillingLeft`, `NeighboursUntouched`, `RestoredOnCleanFinish`, and `NoDeadlock`                                                                                                                                                                                                                                                                                                                                                                         |

## Bounds and assumptions

- **TLA+ model.** Models one local Worker, one config and vars directory, one injected trigger, phase-level Ctrl-C interruption across migration, worker startup/readiness, and billing phases, one synthetic journey fixture across five setup stages, and one neighbour fixture. It does not model Rust SQL statements, concurrent multi-process races, or OS-level signal/`EPIPE`/Miniflare exit interleavings (which are verified directly by `test/e2e-lifecycle.test.mjs` and `self-test.mjs`).
- **Local Worker tests.** Run the compiled Worker Wasm on local Miniflare D1 with fake Stripe and fake storage. They never call live Stripe or live Cloudflare infrastructure.
- **Unrecoverable kills.** `SIGKILL` cannot be trapped by any process, so all Wrangler configs, `.wrangler` temporary bundles, and `.dev.vars` stay inside the per-run temporary directory rather than the checkout.
- **Rust teardown.** Rust teardown and invariant work in #243 stays outside this skill.

## Update the check

1. Compare changed files against the coverage table and update `E2eFixtureLifecycle.tla`, `test/e2e-lifecycle.test.mjs`, and `self-test.mjs` when lifecycle boundaries change.
2. Run `./workers/kofra-api/build.sh` if needed, then run `pnpm run lint`, `node --test test/e2e-lifecycle.test.mjs`, `self-test.mjs`, and `/statechart`.
3. Move the sync commit forward only after all checks pass.

Use `/maintain-formal-verification-skill` when lifecycle files change after the sync commit.
