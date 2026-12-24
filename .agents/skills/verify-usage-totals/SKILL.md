---
name: verify-usage-totals
description: Verify Kofra API invariants across accounts, keys, tokens, usage and bills, proving that missing measurements never count as zero and partial or raced writes never break access, isolation or billing. Use before and after any change to billing, usage metering, API core handlers/pipeline, account or store SQL, fixtures or config.
---

**The promise:** Kofra API never bills a missing or unsafe measurement, never lets a half-saved or stale-session write bypass account or key isolation, and never silently accepts broken plan, webhook, token or fixture states. Breaking these rules causes a wrong bill, exposes another tenant's or bucket's data, locks out a user, or shows a wrong number on a page.

This skill extends the original usage-totals verification to cover every silent rule across all four domains (**bills, usage, keys/tokens, accounts/fixtures**). Every proven rule is enforced in the real Rust types, SQLite/D1 SQL, or Worker code and guarded by exhaustive, property, or race tests plus a 34-break mutation self-test.

## Check a change

Your change matters here if it touches a path in the [coverage table](#coverage).

```sh
cargo test --locked -p kofra-api-worker --lib
cargo test --locked -p kofra-api-core --test storage_rules --test regressions --test idempotency --test pipeline --test auth
cargo test --locked -p kofra-store --test store_atomic --test api_ports --test fixture_erase --test operator
cargo test --locked -p kofra-account --test flows --test passkeys
node --test test/billing.test.mjs
node .agents/skills/verify-usage-totals/self-test.mjs
```

Run `self-test.mjs` whenever you change a check or a guard. It copies the workspace into `target/verify-usage-totals`, runs all seven suites on the real code, and breaks 34 individual guards one at a time across all four domains without touching the checkout.

| Line | What to do |
| --- | --- |
| `ok` | The suite passes on your code. |
| `BROKEN` | The suite fails on your code. The failing case follows. |
| `caught` | A copy with this break fails its suite, as it must. |
| `MISSED` | A copy with this break passes. The check lost its teeth. Fix the test. |
| `GONE` | A guard was removed or rewritten. If you only rewrote it, update `SUITES` in `self-test.mjs`. |

It exits with 0 when every suite passes and all 34 breaks are caught, 1 when your code breaks a rule, and 2 when a check needs work.

**A real bug or a wrong check?** Every check runs the real production functions and SQL migrations. Never weaken an assertion to make a run pass. Only exclude an input in a test when the storage plane or database schema cannot produce it, and state why.

## Rule catalog (ranked by cost)

Every rule is one falsifiable sentence, ranked by harm (**wrong bill**, **someone else's data**, **lost access**, **wrong number on a page**) and marked `proven`, `broken`, or `not settled`.

### Tier 1: Wrong bill

| # | Domain | Rule | Status | Cheapest proof / evidence |
| --- | --- | --- | --- | --- |
| B1 | usage | A billed period gets a traffic total only when every UTC day in it has exactly one `final` row, regardless of row order or trailing rows after `end`. | proven | Exhaustive test `a_total_needs_one_final_row_for_every_day` and `one_bad_day_in_a_month_leaves_no_total` (`totals.rs`) + `Days::traffic` (`usage.rs`). |
| B2 | usage | A billed total never includes unmeasured `peak_stored_bytes` or `uploaded_bytes`, and refuses `downloaded_bytes` above `MAX_SAFE_INT` (`2^53 - 1`) or overflowing sums. | proven | `Days::traffic`, `rounded`, `quantities`, `report_batch` (`usage.rs`) + `clamped_or_unsafe_downloads_never_produce_a_total` (`totals.rs`). |
| B3 | usage | PAYG periods require a `billing_storage_daily` sample for every UTC day in the window (`Measured`), while prepaid fixed-capacity plans bill download overage without unused storage rows (`Billable::Fixed`). | proven | Typed `enum Billable` + `measure_for_plan` (`usage.rs`) + `a_measured_period_needs_a_storage_sample_for_every_day` and `fixed_capacity_overage_bills_without_storage_samples_while_payg_requires_them` (`totals.rs`). |
| B4 | usage | A period shortened by a later cycle-reset period becomes due at its effective close `min(end_at, next_start_at)` and never bills the same UTC day twice regardless of webhook order. | proven | `report()` and `bounds()` SQL (`usage.rs`) + SQLite tests in `test/billing.test.mjs`. |
| B5 | usage | An out-of-order period 2 whose `contract_started_at` falls in an earlier UTC day never treats `floor(start_2)` as a partial first day. | proven | `bounds()` SQL (`contract_started_at < ?3 - ?3 % 86400`, `usage.rs`) + SQLite test in `test/billing.test.mjs`. |
| B6 | usage | Meter delivery re-dates against Stripe's authoritative `meter_window` and holds within `CLOSE_HOLD_SECS` before creating a `billing_meter_delivery` lock row, and a duplicate-event reconciliation preserves or writes the delivery record idempotently. | proven | `plan_delivery()` + `DeliveryPlan` + `leave_for_reconciliation` upsert (`usage.rs`) + `delivery_redates_into_stripes_authoritative_window_and_holds_before_close` (`totals.rs`) and `test/billing.test.mjs`. |
| B7 | usage | A Stripe meter is only used when its `livemode` matches the environment and its `customer_mapping.kind` is `by_id`. | proven | `Meter::valid` (`usage.rs`) + `stripe_meter_requires_matching_livemode_and_by_id_mapping` (`totals.rs`). |
| B8 | bills | A stored `plan_snapshot` with `cents == 0`, `capacity_tb == 0`, `minimum_monthly_cents == 0`, or an invalid plan-kind/month-count pair is refused before billing. | proven | `Plan::from_row` (`catalog.rs`) + `corrupted_zero_cent_plan_snapshot_is_refused` (`totals.rs`). |
| B9 | bills | PAYG subscriptions whose base and metered items report different billing period bounds are refused during webhook verification. | proven | `verify_items` (`webhook.rs`) + `a_malformed_or_edited_price_is_not_a_usable_subscription` (`webhook.rs`). |
| B10 | bills | Both `verify_items` and `full_days` share `MAX_PERIOD_DAYS = 32` so no accepted 32-day period silently drops out of metering. | proven | Shared `MAX_PERIOD_DAYS` (`billing/mod.rs`, `reconcile.rs`, `usage.rs`) + `one_bad_day_in_a_month_leaves_no_total` (`totals.rs`). |
| B11 | bills | Truncated Stripe invoice line pages (`lines.has_more == true`) never verify licensed funding. | proven | `licensed_receipt` (`funding.rs`) + `fixed_capacity_requires_cash_for_the_licensed_period` (`funding.rs`). |
| B12 | bills | First-term Stripe coupon verification matches `catalog::discounted` rounding exactly across basis-point percents and USD amounts. | proven | `first_term_matches` (`sessions.rs`) + `first_term_percent_off_matches_catalog_rounding_on_half_cents` over `1..=1000` cents (`sessions.rs`). |
| B13 | bills | Checkout reservation and consent acceptance commit in one atomic D1 batch so consent is never saved without a matching attempt. | proven | `reserve_checkout_with_consent` (`db.rs`) + `sessions.rs`. |
| B14 | bills | An unpaid canceled Founders checkout releases its reserved seat (`founding_state = 0` and cleared cohort) so the 50-seat cap does not leak. | proven | `webhook.rs` state update + SQLite test in `test/billing.test.mjs`. |
| B15 | bills | A `past_due` or `unpaid` transition always records `payment_failed_at <= clock` without backdating to an older paid invoice, and activation keeps exact `sub.start_date` within `+300s` clock skew. | proven | `failure_timestamp`, `recorded_contract_start` (`webhook.rs`) + `failure_timestamp_survives_out_of_order_webhooks_and_clock_skew`, `failure_timestamp_ignores_paid_latest_invoice_created_at`, `contract_start_preserves_exact_start_date_within_skew_and_cancel_at_persists` (`webhook.rs`). |
| B16 | bills | A `subscription.updated` arriving before `checkout.session.completed` links `subscription_id` returns `503` so Stripe retries after linkage. | proven | `webhook.rs` (`linked_sub.is_none() && attempt.is_some()`). |
| B17 | bills | Every `Lease::queue_job` and `Lease::queue_notice` verifies the lease is still held when `changes == 0`, preventing silent drops after lease loss. | proven | `db.rs` + `a_write_with_nothing_to_do_fails_once_the_lease_is_lost_so_stripe_retries` (`db.rs`). |
| B18 | bills | A cron failure in one billing phase or one workspace's storage sample write does not abort sibling phases or workspaces. | proven | `scheduled()` (`billing/mod.rs`) + `sample_at()` (`usage.rs`) + `one_failing_storage_sample_write_does_not_halt_other_workspaces` (`totals.rs`). |
| B19 | usage | A checkout completed inside `00:00:00..=00:05:00 UTC` (or `00:00..01:05` with the hourly cron) has a non-empty in-period meter delivery window before `CLOSE_HOLD_SECS`. | broken | Counterexample in `usage.rs:17,682-686` (`[floor(end), end - 300)` is empty when `end % 86400 <= 300`). Tracked in [#234](https://github.com/TogetherWeOwn/kofra-api/issues/234). |
| B20 | usage | Hourly `usage::sample` (`LIMIT 16`) and `usage::report` (`LIMIT 8`) finish all due workspaces within a day without starvation as accounts scale. | broken | Counterexample: `16 * 24 = 384` workspaces/day cap (`usage.rs:363`) and 4 PAYG workspaces/hr (`usage.rs:414,473`). Tracked in [#234](https://github.com/TogetherWeOwn/kofra-api/issues/234). |
| B21 | usage | Existing prepaid subscribers keep the `download_multiple` agreed at checkout even after policy changes, and cycle resets prorate partial periods. | broken | `usage.rs:313` reads live `policy.download_multiple` rather than `plan_snapshot`; cycle resets bill full monthly minimum/allowance. Tracked in [#234](https://github.com/TogetherWeOwn/kofra-api/issues/234). |
| B22 | bills | Queued `billing_customer_actions` (`withdraw`, in-window `cancel`, renewed-annual `cancel`) and `billing_lifecycle_jobs` (`read_only`, `end_subscription`, `deletion_warning`, `delete_data`) are executed, and `reconcile.rs` checks prepaid overage meters. | broken | No executor reads `billing_customer_actions` or `billing_lifecycle_jobs`; `reconcile.rs:254` filters `storage_meter_id IS NOT NULL`. Tracked in [#68](https://github.com/TogetherWeOwn/kofra-api/issues/68) and [#234](https://github.com/TogetherWeOwn/kofra-api/issues/234). |
| B23 | bills | `UnitCosts::permits` accounts for Stripe processing fees (`COST_STRIPE_FEE_PCT`) in overage margin checks. | not settled | Intentionally pinned by `parses_release_json_costs_exactly_at_the_overage_floor` (`margin.rs:140`); pricing policy left untouched. |

### Tier 2: Someone else's data

| # | Domain | Rule | Status | Cheapest proof / evidence |
| --- | --- | --- | --- | --- |
| D1 | keys | A bucket-limited API token can never list, rename, rotate or revoke a key whose grant list became empty after bucket deletion. | proven | `key_allowed` (`!k.grants.is_empty() && ...`, `handlers/keys.rs`) + `bucket_limited_token_never_sees_renames_or_revokes_empty_grant_keys` (`storage_rules.rs`). |
| D2 | keys | A `PATCH /v1/keys/{id}` with `grants` is refused on `ASVL` limited keys so hidden path/operation/lifetime limits cannot be silently widened. | proven | `handlers/keys.rs` (`id.starts_with(LIMITED_KEY_ID) && body.grants().is_some()`) + `a_limited_key_cannot_have_its_grants_widened_by_update` (`storage_rules.rs`). |
| D3 | keys | `keys.rotate` enforces IP address limits (`address_rule`) before touching storage. | proven | `handlers::precheck` (`handlers/mod.rs`) + `an_address_refused_key_rotation_is_refused_before_touching_storage` (`regressions.rs`). |
| D4 | accounts | A workspace with an orphaned `api_members` row missing from `account_users` is never classified as `Fixture::Journey`. | proven | `LEFT JOIN account_users` in `operator::fixture_kind` (`operator.rs`) + `a_journey_workspace_with_an_orphan_member_is_not_classified_as_journey` (`operator.rs`). |
| D5 | bills | Journey teardown rejects non-test Stripe mode unconditionally and verifies all workspace leases and `ONLY_JOURNEY` guards before clearing any Stripe customer or subscription. | proven | Two-pass loop and unconditional `test_mode()?` (`teardown.rs`). |
| D6 | accounts | `journey-teardown` runs `operator::gate` before checking `billing::enabled` so unauthenticated callers cannot probe feature flags. | proven | Route order in `workers/kofra-api/src/lib.rs`. |
| D7 | keys | Production Workers refuse to boot with `STORAGE_PLANE` omitted or set to `stub`, and reject control characters in `MAIL_FROM` / `MAIL_FROM_NAME`. | proven | `config.rs` + unit tests in `workers/kofra-api/src/config.rs`. |
| D8 | keys | Bucket-limited tokens cannot read workspace-wide usage or race concurrent key grant widening on `keys.update`/`keys.revoke`. | broken | `handlers/usage.rs` omits bucket filter; `keys.rs` checks grants in a prior read. Tracked in [#235](https://github.com/TogetherWeOwn/kofra-api/issues/235). |
| D9 | accounts | Console assertions (`kofra_cs_`) stop working immediately on session revocation/epoch bump, bind to confirmation intent, and record client IP on API writes. | not settled | Assertions stay valid up to 60s and API writes log `ip = NULL`. Tracked in [#236](https://github.com/TogetherWeOwn/kofra-api/issues/236). |

### Tier 3: Lost access

| # | Domain | Rule | Status | Cheapest proof / evidence |
| --- | --- | --- | --- | --- |
| A1 | accounts | `DELETE /account/v1/totp` refuses pending (`enabled = 0`) TOTP setups without changing the epoch, deleting the row, or sending a removal notice. | proven | `enabled = 1` in `disable_totp` (`account.rs`, `memory.rs`) + `disabling_a_pending_totp_setup_refuses_without_writing` (`store_atomic.rs`) and `disabling_totp_before_confirming_returns_not_found_and_sends_no_notice` (`flows.rs`). |
| A2 | accounts | `step_up` and `reset_password` only accept `enabled = 1` TOTP records. | proven | `code_sql` (`account.rs`) + `code_is_unspent` (`memory.rs`) + `step_up_refuses_pending_totp_without_writing` (`store_atomic.rs`). |
| A3 | accounts | Every session-bound account write (`set_name`, `insert_email_token`, `check_session`, `begin_totp`, `replace_recovery_codes`, `insert_workspace`, `rename_passkey`, `delete_session`, `delete_sessions`, `insert_challenge`) fails cleanly with zero DB changes when the session was revoked or its epoch is stale. | proven | `USER_AT_E AND KEEP_AT_E` SQL guards + typed `InsertWorkspace::Stale` / `RenamePasskey::Stale` / `DeleteSession::Stale` (`ports.rs`, `account.rs`, `memory.rs`) + `revoked_or_stale_sessions_refuse_all_session_bound_writes` (`store_atomic.rs`), `revoked_session_loses_race_on_profile_email_totp_codes_and_workspace` and `revoked_session_loses_race_on_session_revocation_and_taken_email_change` (`flows.rs`), `renaming_a_passkey_loses_to_a_revoked_session` and `revoked_session_loses_race_on_passkey_begin_endpoints` (`passkeys.rs`). |
| A4 | accounts | `insert_session`, `update_session`, and `touch_session` refuse writes when `account_users.epoch` has moved ahead of the session's epoch. | proven | `EXISTS (SELECT 1 FROM account_users WHERE id = ... AND epoch = ...)` (`account.rs`, `memory.rs`, `service.rs`) + `stale_user_epoch_refuses_session_insert_update_and_touch` (`store_atomic.rs`) and `password_login_and_reauth_refuse_stale_user_epoch` (`flows.rs`). |
| A5 | accounts | Signing up retires every unused invite for that `email_key` atomically so a second invite cannot be redeemed after an email change. | proven | `insert_user` batch (`account.rs`, `memory.rs`) + `sign_up_retires_every_unused_invite_for_that_email` (`store_atomic.rs`) and `duplicate_invites_for_one_email_are_all_retired_on_signup` (`flows.rs`). |
| A6 | accounts | An unverified user cannot finish a passkey sign-in. | proven | `email_verified_at.is_some()` check in `passkey_login_finish` (`passkeys.rs`) + `an_unverified_account_cannot_sign_in_with_a_passkey` (`passkeys.rs`). |
| A7 | accounts | A wrong-purpose WebAuthn challenge guess spends the challenge so it cannot be retried on the real endpoint. | proven | `take_challenge` (`account.rs`, `memory.rs`) + `challenges_work_once_and_belong_to_their_purpose` (`passkeys.rs`). |
| A8 | accounts | A transient provisioning or readback outage after `insert_workspace` commits returns `201 setting_up` instead of `503`. | proven | `create_workspace` (`service.rs`) + `workspace_creation_returns_setting_up_when_provisioning_hits_transient_outage` (`flows.rs`). |
| A9 | accounts | Fixture erase skips logged and pending key revocations for already-erased smoke tenants and commits the reserve audit mark atomically with the reservation. | proven | `logged_keys`, `run`, `reserve` (`fixture.rs`) + `an_erased_smoke_tenant_skips_logged_and_pending_key_revocations` and `reserve_writes_the_audit_mark_atomically_or_leaves_nothing` (`fixture_erase.rs`). |
| A10 | keys | Token creation and `tokens.roll` keep `idempotency_key` for 24h even after revocation or fingerprint mismatch, preventing duplicate live token mints and refusing key reuse with `422`. | proven | `InsertToken`, `RollToken` (`ports.rs`, `api.rs`, `memory.rs`, `handlers/tokens.rs`) + `a_repeated_insert_of_the_same_keyed_token_answers_the_stored_one`, `token_roll_copies_restrictions_and_revokes_exactly_one_source`, `tokens_match_the_reference_over_random_calls` (`api_ports.rs`) and `regressions.rs`. |
| A11 | keys | Transient `account_read_only` and `account_unavailable` refusals are never cached in `api_idempotency`, so retries succeed after suspension ends. | proven | `pipeline.rs` + `a_replay_returns_the_first_answer_whatever_the_account_state_is_now` (`idempotency.rs`). |
| A12 | keys | `POST /v1/account/delete/cancel` refuses with `409 deletion_not_cancellable` when storage already holds a scheduled deletion, even if a stale pending row exists. | proven | `handlers/account.rs` + `cancel_deletion_refuses_when_storage_deletion_is_scheduled_despite_pending_row` (`storage_rules.rs`). |
| A13 | keys | Handler-rejected key and token creations (including `422 idempotency_key_reused`) never consume the workspace creation rate-limit quota, lost-idempotency token replays succeed at the 30/hr cap, and `429 rate_limited` credential calls write zero audit rows. | proven | `token_by_idempotency` + deferred `ctx.begin_creation()` (`pipeline.rs`, `handlers/keys.rs`, `handlers/tokens.rs`) + `handler_rejected_credential_calls_never_consume_the_workspace_creation_quota`, `rate_limited_credential_creations_write_zero_audit_rows`, and `idempotency_key_reused_refusals_never_consume_creation_quota_and_recovery_works_at_cap` (`regressions.rs`). |
| A14 | keys | Comma-merged `Content-Type` headers are refused with `415 unsupported_media_type`. | proven | `validate.rs` + `comma_merged_content_type_header_is_refused` (`regressions.rs`). |
| A15 | bills | `BILLING_ALLOWED_ACCOUNTS` trims whitespace around account IDs, `existing_checkout` tolerates clock skew (`started.saturating_sub(600)`), and `recover_customer` past 23h resets stuck attempts when Stripe search returns empty even if terms revision updated. | proven | `billing/mod.rs`, `needs_consent_before_recovery` (`sessions.rs`) + `customer_recovery_past_retry_window_is_not_blocked_by_old_consent_revision` (`sessions.rs`). |
| A16 | bills | A customer can resubscribe after `canceled`/`incomplete_expired`, a PAYG `$0` initial invoice marks `payment_verified = 1`, multi-invoice annual renewals do not demote active accounts, `record_period` handles `end_at` changes, and `journey-*` fixtures get writable storage tenants when billed. | broken | `sessions.rs`, `funding.rs`, `webhook.rs`, `service.rs:1579`, `tenancy.rs:121`. Tracked in [#234](https://github.com/TogetherWeOwn/kofra-api/issues/234). |
| A17 | keys | Production `MgmtStorage` matches `MemoryStorage` on D1-idempotency-loss recovery for keys, `tokens.create` uses `p.effective`, `keys.revoke` matches OpenAPI `404`, `valid_key_id` matches `AccessKeyId`, `create_principal` works for multi-member workspaces, and new-signup `checkout_ready` does not require yesterday's row. | broken / not settled | `kofra-storage-mgmt` / `handlers/tokens.rs:167` / `transport.rs:35` / `usage.rs:53`. Tracked in [#217](https://github.com/TogetherWeOwn/kofra-api/issues/217) and [#235](https://github.com/TogetherWeOwn/kofra-api/issues/235). |
| A18 | accounts | Remaining seven credential/email security notices use durable `account_notices` and `totp_confirm`/`passkey_register_finish`/`regenerate_recovery_codes` recover lost responses. | not settled | Best-effort mail in `service.rs` and `passkeys.rs`. Tracked in [#236](https://github.com/TogetherWeOwn/kofra-api/issues/236). |

### Tier 4: Wrong number on a page

| # | Domain | Rule | Status | Cheapest proof / evidence |
| --- | --- | --- | --- | --- |
| P1 | keys | `keys.rotate` and `tokens.roll` audit logs persist the source ID at `begin` (surviving timeout or finish failure) and replace it with the new credential ID on success. | proven | `AuditStore::finish_replacing_target` (`ports.rs`, `api.rs`, `memory.rs`, `pipeline.rs`) + `keys_rotate_and_tokens_roll_record_the_new_credential_id_in_audit` (`pipeline.rs`). |
| P2 | bills | Permanently ineligible billing notices retire instead of retrying forever, and `apply_status` persists `cancel_at` / `cancel_at_period_end` to `cancellation_scheduled_at` so already-queued renewal reminders retire too. | proven | `NoticeAction` + `notice_action()` (`notices.rs`), `should_queue_renewal_reminder`, `scheduled_cancellation` (`webhook.rs`) + `permanently_ineligible_notices_are_retired_from_the_queue` (`notices.rs`), `contract_start_preserves_exact_start_date_within_skew_and_cancel_at_persists` (`webhook.rs`), `test/billing.test.mjs`. |
| P3 | accounts | `journey-teardown` updates its `pending` audit row to `succeeded`, `refused`, or `failed` instead of stranding permanent `pending` rows. | proven | `fixture::finish_audit` (`fixture.rs`) + `journey_teardown.rs`. |
| P4 | usage | `GET /v1/usage/days` never reports unmeasured `peak_stored_bytes` or `uploaded_bytes` as `0` without a measurement flag. | broken | Storage plane sends constant `0` without `*_measured: false` (`crates/kofra-storage-mgmt/src/shape.rs`). Tracked in [#216](https://github.com/TogetherWeOwn/kofra-api/issues/216). |
| P5 | usage | `GET /v1/usage` sets `over_limit` accurately when `stored_bytes > limits.storage_bytes`. | broken | Hardcoded `over_limit: None` in `shape.rs:174` and `memory.rs:827`. Tracked in [#235](https://github.com/TogetherWeOwn/kofra-api/issues/235). |
| P6 | usage | `cost_samples` covers all active workspaces daily without `LIMIT 40` starvation or `SUM(stored_bytes)` overflow above `2^53 - 1`, and `DELETE /v1/buckets/{name}?dry_run=true` counts all keys past page 1. | broken | `cost_samples.rs` (`960/day` cap), `0007_cost_telemetry.sql`, `handlers/buckets.rs` (200-key first page). Tracked in [#234](https://github.com/TogetherWeOwn/kofra-api/issues/234) and [#235](https://github.com/TogetherWeOwn/kofra-api/issues/235). |
| P7 | accounts | Expired invites, deletion requests, webhook events, provisioning rows, and tokens have purge rules; shipped migrations have full `CHECK` constraints; `Terms.revision` hashes jurisdiction and delete-enabled overrides. | not settled | Kept out of shipped migrations and retention policy limits. Tracked in [#236](https://github.com/TogetherWeOwn/kofra-api/issues/236). |

## Coverage

Sync commit: `0f4e2ca2dfff75a8cac9bce6682dc3d7820303a6`.

| Suite / test | Code it runs | What it proves |
| --- | --- | --- |
| `billing::usage::tests::totals` | `Days::traffic`, `full_days`, `utc_day`, `measure`, `measure_for_plan`, `plan_delivery`, `Meter::valid`, `sample_at`, `Plan::from_row`, `UsageDay` | Exact UTC day coverage (1..=3 exhaustive, 28..=32 single-fault), `MAX_SAFE_INT` bounds, unmeasured-field exclusion, fixed vs PAYG storage rules, Stripe delivery window re-dating, sample fault isolation, plan snapshot validation. |
| `billing::` unit tests | `webhook.rs`, `funding.rs`, `sessions.rs`, `notices.rs`, `db.rs`, `catalog.rs` | PAYG period alignment, truncated invoice line rejection, exact coupon discount rounding (`1..=1000` cents), notice retirement vs deferral, lost-lease guard on `queue_job`/`queue_notice`, `failure_timestamp` skew clamping, `cancel_at` reminder suppression. |
| `test/billing.test.mjs` | Real D1 migrations + scraped SQL from `workers/kofra-api/src/billing/*.rs` | Shortened cycle-reset effective close, out-of-order period 2 `first = 0`, unpaid canceled Founders seat release, lease fencing, funnel marks, dunning notices. |
| `kofra-api-core` (`storage_rules`, `regressions`, `idempotency`, `pipeline`) | `handlers/{keys,tokens,account}.rs`, `pipeline.rs`, `validate.rs`, `memory.rs` | Empty-grant key isolation, `ASVL` update refusal, `cancel_deletion` ordering, transient `account_read_only`/`account_unavailable` idempotency exemption, creation-quota order, rotate/roll audit targets, comma `Content-Type` refusal. |
| `kofra-store` (`store_atomic`, `api_ports`, `fixture_erase`, `operator`) | `crates/kofra-store/src/{account,api,fixture,operator}.rs` + all D1 migrations | `disable_totp` `enabled = 1`, `USER_AT_E AND KEEP_AT_E` on all session-bound writes, stale-epoch refusal on `insert_session`/`update_session`/`touch_session`, atomic sibling-invite retirement, 24h token idempotency preservation on `insert_token`/`roll_token`, erased smoke-tenant key skip, atomic reserve mark, `LEFT JOIN` `fixture_kind`. |
| `kofra-account` + `kofra-store` (`flows`, `passkeys`, `account_flows`, `account_passkeys`) | `service.rs`, `passkeys.rs`, `SqlStore`, `MemoryStore` | End-to-end race and outage sweeps across signup, login, reauth, TOTP, passkeys, recovery codes, profile, email change, and workspace provisioning. |

To see what changed since the last confirmation:

```sh
git diff 0f4e2ca2dfff75a8cac9bce6682dc3d7820303a6 -- workers/kofra-api/src/billing/ workers/kofra-api/src/config.rs workers/kofra-api/src/journey_teardown.rs workers/kofra-api/src/lib.rs crates/kofra-api-core/src/ crates/kofra-account/src/ crates/kofra-store/src/ crates/kofra-api-types/src/generated.rs migrations/
```

## Bounds and assumptions

- **Traffic, every case:** periods of 1 to 3 days with 0 to 4 rows, in any order, with gaps and repeats. A row can fall on day 0 (before the period), inside the period, or after the period, with all three `UsageDayStatus` values.
- **Traffic, one bad day:** periods of 28 to 32 days, with each day in turn missing, repeated, `provisional`, or `under_review`.
- **Storage samples:** every subset of sampled days for 1 to 8 days, and each single missing day for 28 to 32 days.
- **Counts and discounts:** `downloaded_bytes` tests small values (`0..=2`) plus `MAX_SAFE_INT`, `MAX_SAFE_INT + 1`, and `i64::MAX`; unmeasured `peak_stored_bytes` (`7e9`) and `uploaded_bytes` (`5e9`) catch accidental addition at byte, MB, or GB scale; `first_term_matches` checks every integer cent in `1..=1000` across representative basis-point percents.
- **Database:** `store_atomic`, `api_ports`, `fixture_erase`, `operator`, `account_flows`, `account_passkeys`, and `test/billing.test.mjs` run against real SQLite with the repository's D1 migrations (`migrations/0001..0006, 0010, 0011`). `totals.rs` uses an in-memory `Db` stub for `measure` and `sample_at`.
- **Storage plane and Stripe:** `final` status and Stripe webhook signatures/payload shapes are trusted at the boundary; external storage-plane and Stripe behavior is mocked in unit tests.

**Not covered:** prices and fee-margin policy (`margin.rs`), live Stripe API calls, external storage-plane implementation, Console frontend session handling, and unexecuted lifecycle/action executors (all tracked in open findings below).

Kani 0.69.0 compiles `usage.rs` but does not finish one 2-day case in 5 minutes because of `BTreeMap` and date parsing. Exhaustive small-bound enumeration, property sweeps, and SQLite race/outage suites run on the real code in minutes instead.

## Open findings

- **Daily usage API (`#216`):** `GET /v1/usage/days` returns `peak_stored_bytes: 0` and `uploaded_bytes: 0` on `final` days because the external storage plane omits `*_measured: false`. Bills ignore both fields.
- **Limited key rotation (`#217`):** `GET /v1/keys` does not expose `ASVL` key limits, so rotating an `ASVL` key is refused until the storage plane supports limit-preserving rotation.
- **Meter reconciliation (`#68`):** `reconcile.rs` checks `storage_meter_id IS NOT NULL` (skipping prepaid overage meters) and compares un-re-dated `event_at`.
- **Billing architecture, midnight hold, cron caps, proration, and queues (`#234`):** empty midnight checkout window under `CLOSE_HOLD_SECS`, hourly `LIMIT 16` / `LIMIT 8` / `cost_samples` caps and `0007` sum overflow, un-snapshotted `download_multiple` and cycle-reset proration, unexecuted `billing_lifecycle_jobs` and `billing_customer_actions`, PAYG `$0` invoice `payment_verified`, resubscription block, multi-invoice renewal demotion, and `ReadOnly` smoke tenancy for `journey-*` fixtures.
- **Storage-plane and `/v1` contract gaps (`#235`):** hardcoded `over_limit: None`, `MgmtStorage` idempotency-loss parity, bucket-limited usage read and key-mutation TOCTOU, 200-key `dry_run` cap, `keys.revoke` 204 vs 404, `tokens.create` `p.granted`, `valid_key_id` vs `AccessKeyId`, `create_principal` `NOT_SERVED`, and new-signup `checkout_ready`.
- **Accounts, Console, retention, and future migrations (`#236`):** seven best-effort security notices, lost-answer recovery on 2FA/recovery code creation, 60s Console assertion revocation window and `ip = NULL` audit attribution, missing purge rules on five tables, future-migration `CHECK` constraints, and `Terms.revision` inputs.

## Update the check

1. Compare changed code against the [coverage table](#coverage) and update the corresponding Rust or SQLite test when intended behavior changes.
2. For every new guard, add a single-mutation break to `SUITES` in `self-test.mjs` that removes or weakens only that guard.
3. Run the verification commands and `node .agents/skills/verify-usage-totals/self-test.mjs`. Every suite must print `ok` and every break must print `caught`.
4. Move `Sync commit:` to the verified commit only after steps 1 to 3 pass.

Use `/maintain-formal-verification-skill` to bring this verification back in line after changes that did not recheck it.
