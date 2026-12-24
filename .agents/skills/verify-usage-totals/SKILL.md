---
name: verify-usage-totals
description: Verify Kofra API invariants across accounts, keys, tokens, usage and bills, proving that missing measurements never count as zero and partial or raced writes never break access, isolation or billing. Use before and after any change to billing, usage metering, API core handlers/pipeline, account or store SQL, fixtures or config.
---

**The promise:** Kofra API never bills a missing or unsafe measurement, never lets a half-saved or stale-session write bypass account or key isolation, and never silently accepts broken plan, webhook, token or fixture states. Breaking these rules causes a wrong bill, exposes another tenant's or bucket's data, locks out a user, or shows a wrong number on a page.

This skill extends the original usage-totals verification to cover every silent rule across all four domains (**bills, usage, keys/tokens, accounts/fixtures**). The [catalog](#rule-catalog-ranked-by-cost) lists 89 rules: 46 proven, 19 broken and 24 not settled. The self-test breaks 44 of the guards behind the proven rules, one at a time, and expects a test to fail each time.

## Check a change

Your change matters here if it touches a path in the [coverage table](#coverage).

```sh
cargo test --locked -p kofra-api-worker --lib
cargo test --locked -p kofra-api-core --test storage_rules --test regressions --test idempotency --test pipeline --test auth --test known_broken
cargo test --locked -p kofra-storage-mgmt --test plane --test known_broken
cargo test --locked -p kofra-store --test store_atomic --test api_ports --test fixture_erase --test operator --test account_flows --test account_passkeys
cargo test --locked -p kofra-account --test flows --test passkeys
node --test test/billing.test.mjs
node .agents/skills/verify-usage-totals/self-test.mjs
```

Run `self-test.mjs` whenever you change a check or a guard. It copies the workspace into `target/verify-usage-totals`, runs all seven suites on the real code, and breaks 44 individual guards one at a time across all four domains without touching the checkout.

| Line | What to do |
| --- | --- |
| `ok` | The suite passes on your code. |
| `BROKEN` | The suite fails on your code. The failing case follows. |
| `caught` | A copy with this break fails its suite, as it must. |
| `MISSED` | A copy with this break passes. The check lost its teeth. Fix the test. |
| `GONE` | A guard was removed or rewritten. If you only rewrote it, update `SUITES` in `self-test.mjs`. |

It exits with 0 when every suite passes and all 44 breaks are caught, 1 when your code breaks a rule, and 2 when a check needs work.

**A real bug or a wrong check?** Every check runs the real production functions and SQL migrations. Never weaken an assertion to make a run pass. Only exclude an input in a test when the storage plane or database schema cannot produce it, and state why.

## Rule catalog (ranked by cost)

Every rule is one falsifiable sentence, ranked by harm (**wrong bill**, **someone else's data**, **lost access**, **wrong number on a page**) and has one status:

- **`proven`**: a check in this repository fails when the rule breaks.
- **`broken`**: the rule is false today, a test shows it, and an issue tracks it.
- **`not settled`**: it needs a decision or a fact from outside this repository, or the code keeps it but no check would notice a change. The row says what is missing.

A letter after the number (`A17a`) means that the rule was split from a broader one. Issues may use the number alone.

**Tests for broken rules** state the rule and pass only while it is false: `#[should_panic(expected = ...)]` in Rust and `broken(...)` in `test/billing.test.mjs`. A fix turns the test red. Then make it a normal test and mark the rule `proven`.

### Tier 1: Wrong bill

| # | Domain | Rule | Status | Cheapest proof / evidence |
| --- | --- | --- | --- | --- |
| B1 | usage | A billed period gets a traffic total only when every UTC day in it has exactly one `final` row, regardless of row order or trailing rows after `end`. | proven | Exhaustive test `a_total_needs_one_final_row_for_every_day` and `one_bad_day_in_a_month_leaves_no_total` (`totals.rs`) + `Days::traffic` (`usage.rs`). |
| B2 | usage | A billed total never includes unmeasured `peak_stored_bytes` or `uploaded_bytes`, and refuses `downloaded_bytes` above `MAX_SAFE_INT` (`2^53 - 1`) or overflowing sums. | proven | `Days::traffic`, `rounded`, `quantities`, `report_batch` (`usage.rs`) + `clamped_or_unsafe_downloads_never_produce_a_total` and `overflowing_request_and_quantity_sums_are_refused` (`totals.rs`). |
| B3 | usage | PAYG periods require a `billing_storage_daily` sample for every UTC day in the window (`Measured`), while prepaid fixed-capacity plans bill download overage without unused storage rows (`Billable::Fixed`). | proven | Typed `enum Billable` + `measure_for_plan` (`usage.rs`) + `a_measured_period_needs_a_storage_sample_for_every_day` and `fixed_capacity_overage_bills_without_storage_samples_while_payg_requires_them` (`totals.rs`). |
| B4 | usage | A period shortened by a later cycle-reset period becomes due at its effective close `min(end_at, next_start_at)` and never bills the same UTC day twice regardless of webhook order. | proven | `report()` and `bounds()` SQL (`usage.rs`) + "a shortened cycle-reset period is due at its effective close and out-of-order period 2 is not first" and "a cycle reset never bills a day twice, whatever order its webhook arrives in" (`test/billing.test.mjs`). |
| B5 | usage | An out-of-order period 2 whose `contract_started_at` falls in an earlier UTC day never treats `floor(start_2)` as a partial first day. | proven | `bounds()` SQL (`contract_started_at < ?3 - ?3 % 86400`, `usage.rs`) + "a shortened cycle-reset period is due at its effective close and out-of-order period 2 is not first" (`test/billing.test.mjs`). |
| B6a | usage | `plan_delivery` re-dates into Stripe's authoritative `meter_window` and holds within `CLOSE_HOLD_SECS`, and `leave_for_reconciliation` records duplicate-event retirement idempotently whether or not a delivery row already exists. | proven | `plan_delivery()` + `DeliveryPlan` + `leave_for_reconciliation` upsert (`usage.rs`) + `delivery_redates_into_stripes_authoritative_window_and_holds_before_close` (`totals.rs`) and "a duplicate meter event leaves the queue without confirming delivery" (`test/billing.test.mjs`). |
| B6b | usage | `deliver` records a `billing_meter_delivery` attempt before calling Stripe's `meter_window`, so failing reads or out-of-period retries cannot starve `LIMIT 8` and expire after the 23-hour retry window while preserving send-time safety. | proven | `deliver_pending` and `deliver_at` (`usage.rs`) + `failing_stripe_reads_do_not_starve_healthy_reports_and_expire_after_retry_window` and `deliver_preserves_send_time_guards_duplicate_reconciliation_and_no_duplicate_sends` (`totals.rs`), plus "eight attempted failing reports yield to an unattempted ninth report and expire after 23h" (`test/billing.test.mjs`). |
| B7 | usage | A Stripe meter is only used when its `livemode` matches the environment and its `customer_mapping.kind` is `by_id`. | proven | `Meter::valid` (`usage.rs`) + `stripe_meter_requires_matching_livemode_and_by_id_mapping` (`totals.rs`). |
| B8 | bills | A stored `plan_snapshot` with `cents == 0`, `capacity_tb == 0`, `minimum_monthly_cents == 0`, or an invalid plan-kind/month-count pair is refused before billing. | proven | `Plan::from_row` (`catalog.rs`) + `corrupted_zero_cent_plan_snapshot_is_refused` (`totals.rs`). |
| B9 | bills | PAYG subscriptions whose base and metered items report different billing period bounds are refused during webhook verification. | proven | `verify_items` (`webhook.rs`) + `a_malformed_or_edited_price_is_not_a_usable_subscription` (`webhook.rs`). |
| B10 | bills | Both `verify_items` and `full_days` share `MAX_PERIOD_DAYS = 32` so no accepted 32-day period silently drops out of metering. | proven | Shared `MAX_PERIOD_DAYS` (`billing/mod.rs`, `reconcile.rs`, `usage.rs`) + `one_bad_day_in_a_month_leaves_no_total` (`totals.rs`). |
| B11 | bills | Truncated Stripe invoice line pages (`lines.has_more == true`) never verify licensed funding. | proven | `licensed_receipt` (`funding.rs`) + `fixed_capacity_requires_cash_for_the_licensed_period` (`funding.rs`). |
| B12 | bills | First-term Stripe coupon verification matches `catalog::discounted` rounding exactly across basis-point percents and USD amounts. | proven | `first_term_matches` (`sessions.rs`) + `first_term_percent_off_matches_catalog_rounding_on_half_cents` over `1..=1000` cents and `first_term_amount_off_requires_exact_usd_difference` (`sessions.rs`). |
| B13 | bills | Checkout reservation and consent acceptance commit in one atomic D1 batch so consent is never saved without a matching attempt. | proven | `reserve_checkout_with_consent` + `a_checkout_and_its_consent_are_saved_in_one_batch` (`db.rs`) and "checkout consent SQL writes only when the checkout reservation and lease match" (`test/billing.test.mjs`). |
| B14 | bills | An unpaid canceled Founders checkout releases its reserved seat (`founding_state = 0` and cleared cohort) so the 50-seat cap does not leak. | proven | `webhook.rs` state update + "unpaid canceled founders reservation releases its seat and satisfies schema checks" (`test/billing.test.mjs`). |
| B15 | bills | A `past_due` or `unpaid` transition always records `payment_failed_at <= clock` without backdating to an older paid invoice, and activation keeps exact `sub.start_date` within `+300s` clock skew. | proven | `failure_timestamp`, `recorded_contract_start` (`webhook.rs`) + `failure_timestamp_survives_out_of_order_webhooks_and_clock_skew`, `failure_timestamp_ignores_paid_latest_invoice_created_at`, `contract_start_preserves_exact_start_date_within_skew_and_cancel_at_persists` (`webhook.rs`). |
| B16 | bills | A `subscription.updated` arriving before `checkout.session.completed` links `subscription_id` returns `503` so Stripe retries after linkage. | proven | `reconcile` + `a_subscription_event_before_its_checkout_is_linked_is_retried` (`webhook.rs`). |
| B17 | bills | Every `Lease::queue_job` and `Lease::queue_notice` verifies the lease is still held when `changes == 0`, preventing silent drops after lease loss. | proven | `db.rs` + `a_write_with_nothing_to_do_fails_once_the_lease_is_lost_so_stripe_retries` (`db.rs`). |
| B18a | bills | One workspace's failed storage sample write does not stop the other workspaces' samples. | proven | `sample_at` (`usage.rs`) + `one_failing_storage_sample_write_does_not_halt_other_workspaces` (`totals.rs`). |
| B18b | bills | A failed billing phase does not stop the phases after it in the same cron run. | not settled | `scheduled()` (`billing/mod.rs`) runs every phase before it returns an error, but no check fails if that changes. Missing: a test that can run `scheduled()`. |
| B19 | usage | Every billed period has a moment before it closes when its usage can still be sent. | broken | A period that closes from 00:00:00 to 00:05:00 UTC has none: `a_period_closing_just_after_midnight_can_be_reported_before_it_closes` (`usage/tests/known_broken.rs`). [#234](https://github.com/TogetherWeOwn/kofra-api/issues/234). |
| B20a | usage | Every billed workspace gets a storage sample each day. | broken | 16 an hour stops at 384 a day: "B20a" (`test/billing.test.mjs`) samples 384 of 400. [#234](https://github.com/TogetherWeOwn/kofra-api/issues/234). |
| B20b | usage | Every period that closes on one day is reported that day. | broken | 8 reports an hour stops at 192 a day, and a PAYG period can need 2: "B20b" (`test/billing.test.mjs`) reports 192 of 200. [#234](https://github.com/TogetherWeOwn/kofra-api/issues/234). |
| B21a | usage | A prepaid subscriber keeps the download allowance agreed at checkout. | broken | `download_multiple` is read from the current policy, not `plan_snapshot`: `a_subscriber_keeps_the_download_allowance_agreed_at_checkout` (`usage/tests/known_broken.rs`). [#234](https://github.com/TogetherWeOwn/kofra-api/issues/234). |
| B21b | usage | A month split by a cycle reset bills one monthly minimum. | broken | Each part bills the full minimum: `a_month_split_by_a_cycle_reset_bills_one_monthly_minimum` (`usage/tests/known_broken.rs`). [#234](https://github.com/TogetherWeOwn/kofra-api/issues/234). |
| B22a | bills | The cancellations and withdrawals customers ask for are carried out. | broken | They are saved to `billing_customer_actions`, and nothing acts on them: "B22a" (`test/billing.test.mjs`). [#234](https://github.com/TogetherWeOwn/kofra-api/issues/234). |
| B22b | bills | A lifecycle job that is due gets picked up. | broken | `read_only`, `end_subscription`, `deletion_warning` and `delete_data` jobs have no executor: "B22b" (`test/billing.test.mjs`) picks up 0 of 4. [#234](https://github.com/TogetherWeOwn/kofra-api/issues/234). |
| B22c | bills | A prepaid period can be reconciled with Stripe. | broken | `reconcile.rs` only selects periods that have a storage meter: "B22c" (`test/billing.test.mjs`). [#68](https://github.com/TogetherWeOwn/kofra-api/issues/68). |
| B23 | bills | `UnitCosts::permits` accounts for Stripe processing fees (`COST_STRIPE_FEE_PCT`) in overage margin checks. | not settled | Missing: a pricing decision. `parses_release_json_costs_exactly_at_the_overage_floor` (`margin.rs`) pins the check without the fee. |

### Tier 2: Someone else's data

| # | Domain | Rule | Status | Cheapest proof / evidence |
| --- | --- | --- | --- | --- |
| D1 | keys | A bucket-limited API token can never list, rename, rotate or revoke a key whose grant list became empty after bucket deletion. | proven | `key_allowed` (`!k.grants.is_empty() && ...`, `handlers/keys.rs`) + `bucket_limited_token_never_sees_renames_or_revokes_empty_grant_keys` (`storage_rules.rs`). |
| D2 | keys | A `PATCH /v1/keys/{id}` with `grants` is refused on `ASVL` limited keys so hidden path/operation/lifetime limits cannot be silently widened. | proven | `handlers/keys.rs` (`id.starts_with(LIMITED_KEY_ID) && body.grants().is_some()`) + `a_limited_key_cannot_have_its_grants_widened_by_update` (`storage_rules.rs`). |
| D3 | keys | `keys.rotate` refuses a caller outside the token's IP limit before the rotate call reaches storage (after reading the tenant state). | proven | `handlers::precheck` (`handlers/mod.rs`) + `an_address_refused_key_rotation_is_refused_before_touching_storage` (`regressions.rs`). |
| D4 | accounts | A workspace with an orphaned `api_members` row missing from `account_users` is never classified as `Fixture::Journey`. | proven | `LEFT JOIN account_users` in `operator::fixture_kind` (`operator.rs`) + `a_journey_workspace_with_an_orphan_member_is_not_classified_as_journey` (`operator.rs`). |
| D5a | bills | Journey teardown closes workspaces and deletes their billing rows only while every fixture and lease still matches, all or nothing. | proven | `journey-teardown-guard.sql` + "journey teardown closes and clears workspaces only if every fixture and lease still matches" (`test/billing.test.mjs`). |
| D5b | bills | Only test-mode Stripe keys can delete anything at Stripe. | proven | `delete` exists only on `TestMode`, which the compiler enforces, + `only_test_keys_open_the_client_that_can_delete` (`stripe.rs`). |
| D5c | bills | Journey teardown checks every workspace before it changes anything at Stripe. | not settled | Two loops in `teardown.rs` do this, but no check fails if they are merged. Missing: a test with a Stripe stub. |
| D6 | accounts | `journey-teardown` checks the operator token before it says whether billing is on. | not settled | The order in `workers/kofra-api/src/lib.rs` does this, but no check fails if it is reversed. Missing: a Worker end-to-end test. |
| D7 | keys | Production Workers refuse to boot with `STORAGE_PLANE` omitted or set to `stub`, and reject control characters in `MAIL_FROM` / `MAIL_FROM_NAME`. | proven | `the_storage_plane_is_the_stub_unless_set_to_mgmt_with_both_tokens`, `test_only_mail_modes_never_reach_production` and `every_missing_or_malformed_setting_is_named` (`config.rs`). |
| D8a | keys | A bucket-limited token never sees what other buckets store. | broken | `GET /v1/usage` answers the workspace total: `a_bucket_limited_token_never_sees_what_other_buckets_store` (`kofra-api-core/tests/known_broken.rs`). [#235](https://github.com/TogetherWeOwn/kofra-api/issues/235). |
| D8b | keys | A bucket-limited token cannot change or revoke a key whose grants widen during the call. | not settled | `keys.rs` checks the grants in an earlier read. Missing: a check the storage plane makes in the same write. [#235](https://github.com/TogetherWeOwn/kofra-api/issues/235). |
| D9a | accounts | A Console assertion stops working as soon as its session is revoked. | not settled | It can live up to 60 seconds more. Missing: a decision on whether that is acceptable. [#236](https://github.com/TogetherWeOwn/kofra-api/issues/236). |
| D9b | accounts | A Console assertion only confirms the action the person approved. | not settled | It carries no confirmation intent. Missing: an agreed Console contract. [#236](https://github.com/TogetherWeOwn/kofra-api/issues/236). |
| D9c | accounts | The audit log records the client address of API writes made from the Console. | not settled | It records `ip = NULL`, which the contract allows. Missing: a product decision. [#236](https://github.com/TogetherWeOwn/kofra-api/issues/236). |
| D9d | accounts | The Console can tell a failed credential epoch lookup from an unknown account. | not settled | Both answer `null`. "credentialEpoch fails closed on unavailable storage or an invalid epoch" (`test/credential-epoch.test.mjs`) pins that on purpose. Missing: what the Console needs. [#236](https://github.com/TogetherWeOwn/kofra-api/issues/236). |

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
| A11 | keys | Transient `account_read_only` and `account_unavailable` refusals are never cached in `api_idempotency`, so retries succeed after suspension ends. | proven | `pipeline.rs` + `a_replay_returns_the_first_answer_whatever_the_account_state_is_now` (`idempotency.rs`, covering `account_read_only`, `account_unavailable`, and raced `StorageError::AccountUnavailable`). |
| A12 | keys | `POST /v1/account/deletion/cancel` refuses with `409 deletion_not_cancellable` when storage already holds a scheduled deletion, even if a stale pending row exists. | proven | `handlers/account.rs` + `cancel_deletion_refuses_when_storage_deletion_is_scheduled_despite_pending_row` (`storage_rules.rs`). |
| A13 | keys | Handler-rejected key and token creations (including `422 idempotency_key_reused`) never consume the workspace creation rate-limit quota, lost-idempotency token replays succeed at the 30/hr cap, non-429 refused credential creations write `Refused` audit rows, and `429 rate_limited` credential calls write zero audit rows. | proven | `token_by_idempotency` + deferred `ctx.begin_creation()` (`pipeline.rs`, `handlers/keys.rs`, `handlers/tokens.rs`) + `handler_rejected_credential_calls_never_consume_the_workspace_creation_quota`, `refused_credential_creations_write_refused_audit_rows_except_rate_limited`, `rate_limited_credential_creations_write_zero_audit_rows`, and `idempotency_key_reused_refusals_never_consume_creation_quota_and_recovery_works_at_cap` (`regressions.rs`). |
| A14 | keys | Comma-merged `Content-Type` headers are refused with `415 unsupported_media_type`. | proven | `validate.rs` + `comma_merged_content_type_header_is_refused` (`regressions.rs`). |
| A15a | bills | `BILLING_ALLOWED_ACCOUNTS` ignores spaces around account IDs. | proven | `production_checkout_allowed` + `production_checkout_matches_only_enrolled_workspaces_during_the_owner_rollout` (`billing/mod.rs`). |
| A15b | bills | A clock up to 600 seconds off does not hide an existing Stripe checkout from recovery. | not settled | `existing_checkout` (`sessions.rs`) searches from 600 seconds earlier, but no check fails if that changes. Missing: a test with a Stripe stub. |
| A15c | bills | A checkout attempt stuck past the 23-hour retry window skips the consent-revision gate before customer recovery. | proven | `needs_consent_before_recovery` + `customer_recovery_past_retry_window_is_not_blocked_by_old_consent_revision` (`sessions.rs`). |
| A15d | bills | `recover_customer` resets a checkout attempt stuck past 23 hours when Stripe returns no customer for it. | not settled | `recover_customer` (`sessions.rs`) calls `reset_checkout()`, but no check fails if that arm is removed. Missing: a test with a Stripe stub. |
| A16a | bills | A customer can subscribe again after a subscription ended. | broken | The ended `subscription_id` blocks a new checkout: "A16a" (`test/billing.test.mjs`). [#234](https://github.com/TogetherWeOwn/kofra-api/issues/234). |
| A16b | bills | A PAYG customer whose first invoice is $0 gets everything a paid first invoice gives. | not settled | `payment_verified` stays 0 until a payment is collected, and `metered_capacity_waits_for_a_collected_first_payment` (`funding.rs`) pins that on purpose. Missing: a product decision. [#234](https://github.com/TogetherWeOwn/kofra-api/issues/234). |
| A16c | bills | A paid annual renewal counts even when a newer invoice exists. | broken | Only `latest_invoice` is read: `a_paid_renewal_counts_even_when_a_newer_invoice_is_the_latest` (`webhook.rs`). [#234](https://github.com/TogetherWeOwn/kofra-api/issues/234). |
| A16d | bills | A billed period is recorded again when Stripe moves its end. | broken | The write is refused, so the webhook is retried without end: "A16d" (`test/billing.test.mjs`). [#234](https://github.com/TogetherWeOwn/kofra-api/issues/234). |
| A16e | bills | A `journey-*` fixture that pays gets a storage tenant it can write to. | not settled | `create_workspace` asks for a read-only smoke tenant (`service.rs`, `tenancy.rs`). Missing: a run against the storage plane. [#234](https://github.com/TogetherWeOwn/kofra-api/issues/234). |
| A16f | bills | A late Checkout webhook never starts a subscription on a closed workspace. | not settled | The webhook takes its lease without checking the workspace state (`webhook.rs`, `Lease::acquire`). Missing: what should happen to that payment. [#234](https://github.com/TogetherWeOwn/kofra-api/issues/234). |
| A17a | keys | A retried key change answers its first result, even if the key was revoked in between and the API lost its own record. | broken | The storage plane path answers `key_not_found`: `a_retried_key_change_answers_its_first_result_after_a_revoke` (`kofra-storage-mgmt/tests/known_broken.rs`). [#235](https://github.com/TogetherWeOwn/kofra-api/issues/235). |
| A17b | keys | A token can pass on every scope it reports. | broken | `tokens:write` reports `tokens:read` but cannot grant it: `a_token_can_pass_on_every_scope_it_reports` (`kofra-api-core/tests/known_broken.rs`). [#235](https://github.com/TogetherWeOwn/kofra-api/issues/235). |
| A17c | keys | A second `keys.revoke` answers `key_not_found`, as the OpenAPI text says. | broken | It answers 204: `a_second_revoke_answers_key_not_found` (`kofra-api-core/tests/known_broken.rs`). `revoking_a_revoked_key_is_ok` (`storage_rules.rs`) expects the 204, so the contract or the code has to change. [#235](https://github.com/TogetherWeOwn/kofra-api/issues/235). |
| A17d | keys | Every key ID the storage plane may send fits the public contract. | broken | The two patterns differ: `every_key_id_the_plane_may_send_fits_the_public_contract` (`kofra-storage-mgmt/tests/known_broken.rs`). [#235](https://github.com/TogetherWeOwn/kofra-api/issues/235). |
| A17e | accounts | A second member of a workspace can get storage credentials. | not settled | `create_principal` is on the `NOT_SERVED` list, and no flow adds a second member today. Missing: a decision to support members. [#235](https://github.com/TogetherWeOwn/kofra-api/issues/235). |
| A17f | bills | A workspace created today can check out today. | not settled | `checkout_ready` (`usage.rs`) needs yesterday's `final` usage row. Missing: what the storage plane answers for a day before the workspace existed. [#235](https://github.com/TogetherWeOwn/kofra-api/issues/235). |
| A18a | accounts | A password change notice survives a mail outage. | broken | It is sent once and lost: `a_password_change_notice_survives_a_mail_outage` (`flows.rs`). Email change, password reset, TOTP on, passkey added, recovery code used and recovery codes created are sent the same way. [#236](https://github.com/TogetherWeOwn/kofra-api/issues/236). |
| A18b | accounts | A person whose connection drops while turning on TOTP, adding a passkey or making recovery codes can still get the codes. | not settled | The answer cannot be fetched again. Missing: a product decision on recovery. [#236](https://github.com/TogetherWeOwn/kofra-api/issues/236). |

### Tier 4: Wrong number on a page

| # | Domain | Rule | Status | Cheapest proof / evidence |
| --- | --- | --- | --- | --- |
| P1 | keys | `keys.rotate` and `tokens.roll` audit logs persist the source ID at `begin` (surviving timeout or finish failure) and replace it with the new credential ID on success. | proven | `AuditStore::finish_replacing_target` (`ports.rs`, `api.rs`, `memory.rs`, `pipeline.rs`) + `keys_rotate_and_tokens_roll_record_the_new_credential_id_in_audit` (`pipeline.rs`). |
| P2 | bills | Permanently ineligible billing notices retire instead of retrying forever, first activation queues `subscription_confirmation` once even after out-of-order status changes, and `apply_status` persists `cancel_at` / `cancel_at_period_end` to `cancellation_scheduled_at` so already-queued renewal reminders retire too. | proven | `NoticeAction` + `notice_action()` (`notices.rs`), `queue_confirmation_if_first_activation`, `should_queue_renewal_reminder`, `scheduled_cancellation` (`webhook.rs`) + `permanently_ineligible_notices_are_retired_from_the_queue` (`notices.rs`), `purchase_confirmation_queues_once_on_first_activation_even_after_out_of_order_status` and `contract_start_preserves_exact_start_date_within_skew_and_cancel_at_persists` (`webhook.rs`), `test/billing.test.mjs`. |
| P3a | accounts | `fixture::finish_audit` updates a `pending` audit row to `succeeded`, `refused`, or `failed` in place instead of leaving it `pending`. | proven | `fixture::finish_audit` (`fixture.rs`) + `a_finished_audit_row_replaces_its_pending_state` (`fixture_erase.rs`). |
| P3b | accounts | `journey-teardown` finishes its `pending` audit row via `fixture::finish_audit` instead of inserting a second row. | not settled | `workers/kofra-api/src/journey_teardown.rs` calls `finish_audit`, but no check runs `journey_teardown::handle`. Missing: a Worker end-to-end test; PR #238 currently expects two rows. |
| P4a | usage | `GET /v1/usage/days` passes on every `*_measured` flag the storage plane sends. | proven | `shape::usage_day` (`shape.rs`) + `usage_days_keep_each_measured_flag_as_the_plane_sent_it` (`plane.rs`), plus deploy smoke in `tools/release/fixture-smoke.mjs` (`test/fixture-smoke.test.mjs`). |
| P4b | usage | The external storage plane flags `peak_stored_bytes` and `uploaded_bytes` as unmeasured (or measures them) on every closed day. | not settled | The pinned wire contract (`crates/mgmt-types`, synced to `23ed5d6f` in #225) adds `*_measured: false`, `kofra-api` passes flags through and accepts omitted flags as unknown per OpenAPI (`P4a`), and `fixture-smoke.mjs` (#227) checks for boolean flags on deploy. Unknown from this repository: the external storage plane's runtime code and deployed revision, and whether it truthfully marks days with stored data or uploads. [#216](https://github.com/TogetherWeOwn/kofra-api/issues/216). |
| P5 | usage | `GET /v1/usage` sets `over_limit` while stored bytes are above the limit, as the OpenAPI text says. | broken | Both `MemoryStorage` (`memory.rs`) and `MgmtStorage` (`shape.rs`) hardcode `over_limit: None` and `handlers::usage::get` returns `over_limit: null` above `storage_limit_bytes`: `usage_sets_over_limit_when_stored_bytes_exceed_the_storage_limit` (`kofra-api-core/tests/known_broken.rs`) and `mgmt_usage_sets_over_limit_when_stored_bytes_exceed_the_storage_limit` (`kofra-storage-mgmt/tests/known_broken.rs`). Fixing it is also blocked on the external storage plane, because `mgmt_types::wire::Usage` sends no `over_limit`, `since`, or `deadline_at` field; [#239](https://github.com/TogetherWeOwn/kofra-api/pull/239) covers adjacent storage-limit values without asserting `over_limit` above the limit. [#235](https://github.com/TogetherWeOwn/kofra-api/issues/235). |
| P6a | usage | The daily storage cost sample covers every active workspace. | broken | 8 a minute for 2 hours stops at 960: "P6a" (`test/billing.test.mjs`) samples 960 of 1000. The job is off by default. [#234](https://github.com/TogetherWeOwn/kofra-api/issues/234). |
| P6b | usage | The daily storage cost total stays exact above `2^53 - 1` bytes. | not settled | Migration `0007` is still pending and no check here covers it. [#234](https://github.com/TogetherWeOwn/kofra-api/issues/234). |
| P6c | keys | A dry run of `DELETE /v1/buckets/{name}` counts every key that loses access. | not settled | It reads one page of 200 keys, and the default limit is 20 active keys. Missing: whether a tenant can ever have more than 200. [#235](https://github.com/TogetherWeOwn/kofra-api/issues/235). |
| P7a | accounts | Old invites, deletion requests, webhook events, provisioning rows and expired tokens are purged. | not settled | `purge.rs` has no rule for them. Missing: a retention decision. [#236](https://github.com/TogetherWeOwn/kofra-api/issues/236). |
| P7b | bills | The database refuses impossible billing and session states. | not settled | Some `CHECK` constraints are absent from shipped migrations. Missing: a decision to add them in a new one. [#236](https://github.com/TogetherWeOwn/kofra-api/issues/236). |
| P7c | bills | A change to the seller jurisdiction or the data deletion switch changes `Terms.revision`. | not settled | Neither is part of the hash. Missing: a decision with the release settings. [#236](https://github.com/TogetherWeOwn/kofra-api/issues/236). |

## Coverage

Sync commit: `251797196d01451be0f34e9253b0b9d15d324fff`.

| Suite / test | Code it runs | What it proves |
| --- | --- | --- |
| `billing::usage::tests::totals` | `Days::traffic`, `full_days`, `utc_day`, `measure`, `measure_for_plan`, `plan_delivery`, `deliver_pending`, `deliver_at`, `Meter::valid`, `sample_at`, `Plan::from_row`, `UsageDay` | Exact UTC day coverage (1..=3 exhaustive, 28..=32 single-fault), `MAX_SAFE_INT` bounds, request and quantity overflow checks, unmeasured-field exclusion, fixed vs PAYG storage rules, Stripe delivery window re-dating, pre-read delivery attempt fairness and 23h expiry, send-time guards, sample fault isolation, plan snapshot validation. |
| `billing::` unit tests | `webhook.rs`, `funding.rs`, `sessions.rs`, `notices.rs`, `db.rs`, `catalog.rs`, `stripe.rs` | PAYG period alignment, truncated invoice line rejection, exact coupon discount rounding (`1..=1000` cents) and USD `amount_off`, notice retirement vs deferral, purchase confirmation queueing on first activation, lost-lease guard on `queue_job`/`queue_notice`, `failure_timestamp` skew clamping, `cancel_at` reminder suppression, checkout and consent in one batch, retry of an early subscription event, test-mode-only deletes. |
| `test/billing.test.mjs` | Real D1 migrations + scraped SQL from `workers/kofra-api/src/billing/*.rs` | Shortened cycle-reset effective close, out-of-order period 2 `first = 0`, unpaid canceled Founders seat release, duplicate-event missing-row reconciliation upsert, queue fairness and 23h expiry, checkout consent guard, lease fencing, funnel marks, dunning notices, journey teardown guard. |
| Tests for broken rules (`known_broken.rs` in three crates, one test each in `webhook.rs` and `flows.rs`, `broken(...)` in `test/billing.test.mjs`) | The same handlers, SQL and storage plane adapter | All 19 broken rules are false today. |
| `kofra-api-core` (`storage_rules`, `regressions`, `idempotency`, `pipeline`) | `handlers/{keys,tokens,account}.rs`, `pipeline.rs`, `validate.rs`, `memory.rs` | Empty-grant key isolation, `ASVL` update refusal, `cancel_deletion` ordering, transient `account_read_only`/`account_unavailable` idempotency exemption, creation-quota order and refused-creation auditing, rotate/roll audit targets, comma `Content-Type` refusal. |
| `kofra-store` (`store_atomic`, `api_ports`, `fixture_erase`, `operator`) | `crates/kofra-store/src/{account,api,fixture,operator}.rs` + all D1 migrations | `disable_totp` `enabled = 1`, `USER_AT_E AND KEEP_AT_E` on all session-bound writes, stale-epoch refusal on `insert_session`/`update_session`/`touch_session`, atomic sibling-invite retirement, 24h token idempotency preservation on `insert_token`/`roll_token`, erased smoke-tenant key skip, atomic reserve mark, finished audit rows, `LEFT JOIN` `fixture_kind`. |
| `kofra-account` + `kofra-store` (`flows`, `passkeys`, `account_flows`, `account_passkeys`) | `service.rs`, `passkeys.rs`, `SqlStore`, `MemoryStore` | End-to-end race and outage sweeps across signup, login, reauth, TOTP, passkeys, recovery codes, profile, email change, and workspace provisioning. |

To see what changed since the last confirmation:

```sh
git diff 251797196d01451be0f34e9253b0b9d15d324fff -- workers/kofra-api/src/billing/ workers/kofra-api/src/config.rs workers/kofra-api/src/journey_teardown.rs workers/kofra-api/src/lib.rs crates/kofra-api-core/src/ crates/kofra-account/src/ crates/kofra-store/src/ crates/kofra-storage-mgmt/src/ crates/kofra-api-types/src/generated.rs migrations/
```

## Bounds and assumptions

- **Traffic, every case:** periods of 1 to 3 days with 0 to 4 rows, in any order, with gaps and repeats. A row can fall on day 0 (before the period), inside the period, or after the period, with all three `UsageDayStatus` values.
- **Traffic, one bad day:** periods of 28 to 32 days, with each day in turn missing, repeated, `provisional`, or `under_review`.
- **Storage samples:** every subset of sampled days for 1 to 8 days, and each single missing day for 28 to 32 days.
- **Counts and discounts:** `downloaded_bytes` tests small values (`0..=2`) plus `MAX_SAFE_INT`, `MAX_SAFE_INT + 1`, and `i64::MAX`; unmeasured `peak_stored_bytes` (`7e9`) and `uploaded_bytes` (`5e9`) catch accidental addition at byte, MB, or GB scale; `first_term_matches` checks every integer cent in `1..=1000` across representative basis-point percents.
- **Database:** `store_atomic`, `api_ports`, `fixture_erase`, `operator`, `account_flows`, `account_passkeys`, and `test/billing.test.mjs` run against real SQLite with the repository's D1 migrations (`migrations/0001..0006, 0010, 0011`). `totals.rs` uses an in-memory `Db` stub for `measure` and `sample_at`.
- **Storage plane and Stripe:** `final` status and Stripe webhook signatures/payload shapes are trusted at the boundary; external storage-plane and Stripe behavior is mocked in unit tests.

**Not covered:** prices and fee-margin policy (`margin.rs`), live Stripe API calls, external storage-plane implementation, Console frontend session handling, and the lifecycle and customer action executors, which do not exist yet (B22a, B22b).

Kani 0.69.0 compiles `usage.rs` but does not finish one 2-day case in 5 minutes because of `BTreeMap` and date parsing. Exhaustive small-bound enumeration, property sweeps, and SQLite race/outage suites run on the real code in minutes instead.

## Open findings

Each broken or not settled row in the catalog names its issue:

- **Billing and metering:** [#234](https://github.com/TogetherWeOwn/kofra-api/issues/234), and [#68](https://github.com/TogetherWeOwn/kofra-api/issues/68) for reconciling prepaid periods. `reconcile.rs` also compares against the original `event_at`, not the date the event was sent with.
- **Storage plane and `/v1` contract:** [#235](https://github.com/TogetherWeOwn/kofra-api/issues/235), and [#216](https://github.com/TogetherWeOwn/kofra-api/issues/216) for unmeasured days.
- **Accounts, Console, retention and schema:** [#236](https://github.com/TogetherWeOwn/kofra-api/issues/236).
- **Limited key rotation:** [#217](https://github.com/TogetherWeOwn/kofra-api/issues/217). `GET /v1/keys` does not show the limits of an `ASVL` key, so the API refuses to rotate one. That is a missing feature, not a broken rule.

## Update the check

1. Compare changed code against the [coverage table](#coverage) and update the corresponding Rust or SQLite test when intended behavior changes.
2. When a fix turns a test for a broken rule red, make it a normal test, mark the rule `proven`, and update the counts at the top.
3. For every new guard, add a single-mutation break to `SUITES` in `self-test.mjs` that removes or weakens only that guard.
4. Run the verification commands and `node .agents/skills/verify-usage-totals/self-test.mjs`. Every suite must print `ok` and every break must print `caught`.
5. Move `Sync commit:` to the verified commit only after steps 1 to 4 pass.

Use `/maintain-formal-verification-skill` to bring this verification back in line after changes that did not recheck it.
