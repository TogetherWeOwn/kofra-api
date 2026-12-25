---
name: verify-e2e-fixture-lifecycle
description: Verify that local e2e fixture resources and billing journey teardown always restore state after partial setup and failure. Use before and after any change to workers/kofra-api/e2e/lifecycle.mjs, workers/kofra-api/e2e/run.mjs, workers/kofra-api/e2e/tests/checkout-guard.mjs, workers/kofra-api/e2e/tests/journey-teardown.mjs, or tools/lint/e2e-fixture-lifecycle.mjs.
---

Every local e2e Worker, temporary directory, injected SQLite trigger, and synthetic billing journey fixture enters one teardown boundary. Partial setup failures and test failures never leak local resources, never mask setup errors with a cleanup assertion, and never leave a journey workspace closed while billing rows remain.

## Check a change

Run these checks from the repository root:

```sh
pnpm run lint
node --test test/e2e-lifecycle.test.mjs
node .agents/skills/verify-e2e-fixture-lifecycle/self-test.mjs
```

When a change affects Worker e2e tests or the Worker build, run the local Workers suite:

```sh
./workers/kofra-api/build.sh
(cd workers/kofra-api && node --test e2e/run.mjs)
```

Run `/statechart` on `E2eFixtureLifecycle.tla` with `protected.cfg`, `broken-lifecycle.cfg`, and `broken-teardown-order.cfg` plus `view.mjs` into a scratch directory outside the checkout. The protected config must exit 0 with all invariants holding. Both broken configs must exit 1 with their shortest counterexamples.

`self-test.mjs` mutates a temporary copy outside the checkout. It exits 0 when baseline checks pass and every injected regression is caught, 1 when baseline fails, and 2 when a guard disappeared or a check missed a regression.

## Coverage

Sync commit `95cd6fba7ef0fa85228138b05f668dd7debb8237`.

| Check | Code it runs | What it proves |
| --- | --- | --- |
| `test/e2e-lifecycle.test.mjs` | `workers/kofra-api/e2e/lifecycle.mjs`, `tools/lint/e2e-fixture-lifecycle.mjs` | LIFO cleanup with error isolation, branded `LifecycleScope`, trigger drop on failure, isolated temp `.dev.vars` and `wrangler.toml`, early child exit detection, `SIGINT` escalation to `SIGKILL`, non-ready `/__test/cleanup` skip, `withJourneyFixture` error preservation, and ESLint rejections |
| `pnpm run typecheck:e2e` | `tools/tsconfig.e2e-lifecycle.json`, `workers/kofra-api/e2e/lifecycle.mjs` | Strict JS typechecking on `LifecycleScope` and local Worker contracts |
| `kofra/e2e-fixture-lifecycle` | `eslint.config.js`, `tools/lint/e2e-fixture-lifecycle.mjs` | Forbids bare `mkdtempSync`, `spawn`, `new Miniflare`, `startBillingWorker`, `.dev.vars` writes, and `CREATE TRIGGER` outside the lifecycle owners |
| `workers/kofra-api/e2e/tests/journey-teardown.mjs` | Local Worker `/operator/v1/fixtures/journey-teardown` and `/operator/v1/fixtures/erase` | 40 #238 failure-and-retry cases, partial setup stages (`missing`, `user_only`, `setting_up`, `unbilled`, `reserved_no_customer`, `checkout_only`, `inconsistent_no_customer`, `full_billed`), unavoidable `withJourneyFixture` teardown, full erase restoration, and standalone natural process exit on partial migration failure |
| `E2eFixtureLifecycle.tla` | Finite state model of setup, partial failure, teardown, retry, and cleanup | Exhaustively checks `NoLeakedLocalResources`, `NoMaskedSetupError`, `NoClosedWorkspaceWithBillingLeft`, `NeighboursUntouched`, `RestoredOnCleanFinish`, and `NoDeadlock` |

## Bounds and assumptions

- **TLA+ model.** Models one local worker, one config and vars directory, one injected trigger, one synthetic journey fixture across five setup stages, and one neighbour fixture. It does not model Rust SQL statements or concurrent multi-process races.
- **Local Worker tests.** Run the compiled Worker Wasm on local Miniflare D1 with fake Stripe and fake storage. They never call live Stripe or live Cloudflare infrastructure.
- **Process signals.** `test/e2e-lifecycle.test.mjs` tests `SIGINT` handling through an injected signal emitter. `SIGKILL` cannot be trapped by any process, so `wrangler.toml` and `.dev.vars` stay inside the per-run temporary directory rather than the checkout.
- **Rust teardown.** Rust teardown and invariant work in #243 stays outside this skill.

## Update the check

1. Compare changed files against the coverage table and update `E2eFixtureLifecycle.tla`, `test/e2e-lifecycle.test.mjs`, and `self-test.mjs` when lifecycle boundaries change.
2. Run `pnpm run lint`, `node --test test/e2e-lifecycle.test.mjs`, `self-test.mjs`, and `/statechart`.
3. Move the sync commit forward only after all checks pass.

Use `/maintain-formal-verification-skill` when lifecycle files change after the sync commit.
