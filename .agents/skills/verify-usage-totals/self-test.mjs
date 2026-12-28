#!/usr/bin/env node
// Breaks a copy of the guarded code one invariant at a time and expects its check to fail.
import { execFileSync, spawnSync } from 'node:child_process';
import {
	cpSync,
	existsSync,
	mkdirSync,
	readFileSync,
	readdirSync,
	rmSync,
	statSync,
	writeFileSync
} from 'node:fs';
import { dirname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

const SUITES = [
	{
		name: 'usage totals and plan snapshots',
		cmd: 'cargo',
		args: ['test', '--locked', '-p', 'kofra-api-worker', '--lib', 'billing::usage::tests::totals'],
		breaks: [
			{
				name: 'a missing day is accepted',
				file: 'workers/kofra-api/src/billing/usage.rs',
				from: 'if days.len() != expected {',
				to: 'if days.len() > expected {',
				says: 'appears 0 times in input rows'
			},
			{
				name: 'a day that is not final is accepted',
				file: 'workers/kofra-api/src/billing/usage.rs',
				from: 'if row.status != UsageDayStatus::Final\n                || days',
				to: 'if days',
				says: 'has non-final input row'
			},
			{
				name: 'a repeated day is accepted',
				file: 'workers/kofra-api/src/billing/usage.rs',
				from: 'days\n                    .insert(date, (requests, u128::from(downloaded)))\n                    .is_some()',
				to: 'days\n                    .insert(date, (requests, u128::from(downloaded)))\n                    .is_some_and(|_| false)',
				says: 'appears 2 times in input rows'
			},
			{
				name: 'two unmeasured fields are billed, and can cancel out',
				file: 'workers/kofra-api/src/billing/usage.rs',
				from: '.insert(date, (requests, u128::from(downloaded)))',
				to: '.insert(date, (requests, u128::try_from(row.downloaded_bytes + row.peak_stored_bytes - row.uploaded_bytes).ok()?))',
				says: 'a field that nobody measured is in the total'
			},
			{
				name: 'a missing storage sample is accepted',
				file: 'workers/kofra-api/src/billing/usage.rs',
				from: 'if rows.len() != days {',
				to: 'if rows.len() > days {',
				says: 'days, samples'
			},
			{
				name: 'out-of-order row after end short-circuits trailing bad rows',
				file: 'workers/kofra-api/src/billing/usage.rs',
				from: 'if date >= end || date < first {\n                continue;\n            }',
				to: 'if date >= end {\n                break;\n            }\n            if date < first {\n                continue;\n            }',
				says: 'a row on or before `after` was accepted in a total'
			},
			{
				name: 'clamped or unsafe downloaded_bytes enters a billable total',
				file: 'workers/kofra-api/src/billing/usage.rs',
				from: '.filter(|&bytes| bytes <= MAX_SAFE_INT)?;',
				to: '?;',
				says: 'must not produce a billable total'
			},
			{
				name: 'request sum above MAX_SAFE_INT enters a billable total',
				file: 'workers/kofra-api/src/billing/usage.rs',
				from: '(total.requests <= MAX_SAFE_INT).then_some(total)',
				to: 'Some(total)',
				says: 'overflowing_request_and_quantity_sums_are_refused'
			},
			{
				name: 'zero-cent plan snapshot is accepted',
				file: 'workers/kofra-api/src/billing/catalog.rs',
				from: 'if plan.cents == 0',
				to: 'if false',
				says: 'corrupted_zero_cent_plan_snapshot_is_refused'
			},
			{
				name: 'failed Stripe meter_window read skips billing_meter_delivery attempt and starves queue',
				file: 'workers/kofra-api/src/billing/usage.rs',
				from: '    let delivery = db::one(\n        db,\n        "INSERT INTO billing_meter_delivery (identifier, first_attempt_at, last_attempt_at) VALUES (?1, ?2, ?2)\n         ON CONFLICT(identifier) DO UPDATE SET last_attempt_at = excluded.last_attempt_at\n         RETURNING first_attempt_at, accepted_at",\n        vec![(&identifier).into(), time.into()],\n    )\n    .await?\n    .ok_or(Fault::Unavailable)?;\n    let first_attempt_at = delivery.i64("first_attempt_at")?;\n    if delivery.opt_u64("accepted_at")?.is_some() || time >= first_attempt_at + RETRY_WINDOW_SECS {\n        return Ok(());\n    }\n    if row.opt_u64("live")? != Some(1) {\n        return leave_for_reconciliation(db, identifier, time).await;\n    }\n    let original_at = row.i64("event_at")?;\n    let customer = row.text("customer_id")?;\n    let window = client\n        .meter_window(\n            &row.text("subscription_id")?,\n            &customer,\n            &row.text("meter_id")?,\n        )\n        .await?;',
				to: '    if row.opt_u64("live")? != Some(1) {\n        return leave_for_reconciliation(db, identifier, time).await;\n    }\n    let original_at = row.i64("event_at")?;\n    let customer = row.text("customer_id")?;\n    let window = client\n        .meter_window(\n            &row.text("subscription_id")?,\n            &customer,\n            &row.text("meter_id")?,\n        )\n        .await?;\n    let delivery = db::one(\n        db,\n        "INSERT INTO billing_meter_delivery (identifier, first_attempt_at, last_attempt_at) VALUES (?1, ?2, ?2)\n         ON CONFLICT(identifier) DO UPDATE SET last_attempt_at = excluded.last_attempt_at\n         RETURNING first_attempt_at, accepted_at",\n        vec![(&identifier).into(), time.into()],\n    )\n    .await?\n    .ok_or(Fault::Unavailable)?;\n    let first_attempt_at = delivery.i64("first_attempt_at")?;\n    if delivery.opt_u64("accepted_at")?.is_some() || time >= first_attempt_at + RETRY_WINDOW_SECS {\n        return Ok(());\n    }',
				says: 'failing_stripe_reads_do_not_starve_healthy_reports_and_expire_after_retry_window'
			}
		]
	},
	{
		name: 'billing webhooks, funding, checkout, notices and config',
		cmd: 'cargo',
		args: ['test', '--locked', '-p', 'kofra-api-worker', '--lib'],
		breaks: [
			{
				name: 'PAYG mismatched base and metered periods pass verify_items',
				file: 'workers/kofra-api/src/billing/webhook.rs',
				from: '|| (storage_meter.is_some()\n                && (base.current_period_start != metered.current_period_start\n                    || base.current_period_end != metered.current_period_end))',
				to: '',
				says: 'a_malformed_or_edited_price_is_not_a_usable_subscription'
			},
			{
				name: 'failure_timestamp accepts an old invoice.payment_failed for a paid latest_invoice',
				file: 'workers/kofra-api/src/billing/webhook.rs',
				from: 'let unpaid = latest_invoice.filter(|invoice| invoice.status != "paid");',
				to: 'let unpaid = latest_invoice;',
				says: 'failure_timestamp_ignores_paid_latest_invoice_created_at'
			},
			{
				name: 'truncated Stripe invoice lines pass licensed_receipt',
				file: 'workers/kofra-api/src/billing/funding.rs',
				from: '!lines.has_more\n                    && lines.data.iter().any(',
				to: 'lines.data.iter().any(',
				says: 'fixed_capacity_requires_cash_for_the_licensed_period'
			},
			{
				name: 'discount coupon tolerance drops exact basis-point math',
				file: 'workers/kofra-api/src/billing/sessions.rs',
				from: 'actual == Some(expected_cents)',
				to: 'actual.is_some_and(|a| a.abs_diff(expected_cents) <= 1)',
				says: 'first_term_percent_off_matches_catalog_rounding_on_half_cents'
			},
			{
				name: 'amount_off coupon ignores USD currency requirement',
				file: 'workers/kofra-api/src/billing/sessions.rs',
				from: '(None, Some(amount)) if currency == Some("usd") => full_cents.checked_sub(amount),',
				to: '(None, Some(amount)) => full_cents.checked_sub(amount),',
				says: 'first_term_amount_off_requires_exact_usd_difference'
			},
			{
				name: 'stuck checkout past 23h stays blocked behind old consent revision',
				file: 'workers/kofra-api/src/billing/sessions.rs',
				from: 'fn needs_consent_before_recovery(started_at: i64, clock: i64) -> bool {\n    clock < started_at + 23 * 3600\n}',
				to: 'fn needs_consent_before_recovery(_started_at: i64, _clock: i64) -> bool {\n    true\n}',
				says: 'customer_recovery_past_retry_window_is_not_blocked_by_old_consent_revision'
			},
			{
				name: 'permanently ineligible notice keeps deferring instead of retiring',
				file: 'workers/kofra-api/src/billing/notices.rs',
				from: 'if account_subscription != Some(job_subscription) || status == "canceled" {\n        return NoticeAction::Retire;\n    }',
				to: 'if account_subscription != Some(job_subscription) || status == "canceled" {\n        return NoticeAction::Defer;\n    }',
				says: 'permanently_ineligible_notices_are_retired_from_the_queue'
			},
			{
				name: 'reversible cancellation retires renewal reminder before expiry',
				file: 'workers/kofra-api/src/billing/notices.rs',
				from: '"renewal_reminder" if clock >= due_at + 86_400 => NoticeAction::Retire,',
				to: '"renewal_reminder" if cancellation_scheduled_at.is_some() || clock >= due_at + 86_400 => NoticeAction::Retire,',
				says: 'reversible_cancellation_defers_renewal_reminder_until_expiry'
			},
			{
				name: 'past_due webhook retry skips payment failure notice once timestamp is stored',
				file: 'workers/kofra-api/src/billing/webhook.rs',
				from: '    existing_failed_at.into_iter().chain(failed_at).min()',
				to: '    failed_at',
				says: 'payment_failure_notice_retries_from_stored_timestamp_without_shifting_billing_state'
			},
			{
				name: 'production worker allows omitted or stub STORAGE_PLANE',
				file: 'workers/kofra-api/src/config.rs',
				from: 'None | Some("stub") if deployment != Deployment::Production => StorageSetting::Stub,',
				to: 'None | Some("stub") => StorageSetting::Stub,',
				says: 'test_only_mail_modes_never_reach_production'
			},
			{
				name: 'consent is saved outside the checkout batch',
				file: 'workers/kofra-api/src/billing/db.rs',
				from: '            .batch(&[\n                Stmt::new(include_str!("reserve-checkout.sql"), reserve),',
				to: '            .batch(&[Stmt::new(include_str!("reserve-checkout.sql"), reserve)])\n            .await?;\n        let done = self\n            .db\n            .batch(&[',
				says: 'a_checkout_and_its_consent_are_saved_in_one_batch'
			},
			{
				name: 'subscription event before its checkout link is dropped',
				file: 'workers/kofra-api/src/billing/webhook.rs',
				from: 'Signal::Subscription(_) if linked_sub.is_none() && attempt.is_some() => {',
				to: 'Signal::Subscription(_) if false => {',
				says: 'a_subscription_event_before_its_checkout_is_linked_is_retried'
			},
			{
				name: 'purchase confirmation email is never queued on first activation',
				file: 'workers/kofra-api/src/billing/webhook.rs',
				from: 'if row.opt_u64("contract_started_at")?.is_none()\n        && let Some(attempt) = row.opt_text("attempt_id")?\n    {',
				to: 'if row.opt_u64("contract_started_at")?.is_some() && false\n        && let Some(attempt) = row.opt_text("attempt_id")?\n    {',
				says: 'purchase_confirmation_queues_once_on_first_activation_even_after_out_of_order_status'
			},
			{
				name: 'reconcile_row treats accepted_at at period close as accepted before close',
				file: 'workers/kofra-api/src/billing/reconcile.rs',
				from: '.is_some_and(|at| at < window.end);',
				to: '.is_some_and(|at| at <= window.end);',
				says: 'reconcile_row_reports_event_in_period_and_accepted_before_close_flags'
			}
		]
	},
	{
		name: 'billing SQLite state and period close rules',
		cmd: 'node',
		args: ['--test', 'test/billing.test.mjs'],
		breaks: [
			{
				name: 'shortened cycle-reset period waits for original end_at',
				file: 'workers/kofra-api/src/billing/usage.rs',
				from: 'WHERE min(p.end_at, coalesce((SELECT min(q.start_at) FROM billing_usage_periods AS q\n               WHERE q.workspace_id = p.workspace_id AND q.start_at > p.start_at), p.end_at)) < ?3',
				to: 'WHERE p.end_at < ?3',
				says: 'shortened cycle-reset period'
			},
			{
				name: 'unpaid canceled founders reservation holds seat forever',
				file: 'workers/kofra-api/src/billing/webhook.rs',
				from: "WHEN founding_state = 1 AND ?4 = 'canceled' THEN 0 ELSE founding_state END",
				to: 'ELSE founding_state END',
				says: 'unpaid canceled founders reservation'
			},
			{
				name: 'duplicate meter event without delivery row fails to record retirement',
				file: 'workers/kofra-api/src/billing/usage.rs',
				from: '"INSERT INTO billing_meter_delivery (identifier, first_attempt_at, last_attempt_at)\n         VALUES (?1, ?2, ?2)\n         ON CONFLICT(identifier) DO UPDATE SET first_attempt_at = min(first_attempt_at, ?2)\n         WHERE accepted_at IS NULL",',
				to: '"UPDATE billing_meter_delivery SET first_attempt_at = min(first_attempt_at, ?2)\n         WHERE identifier = ?1 AND accepted_at IS NULL",',
				says: 'a duplicate meter event leaves the queue without confirming delivery'
			}
		]
	},
	{
		name: 'keys, tokens and API pipeline',
		cmd: 'cargo',
		args: [
			'test',
			'--locked',
			'-p',
			'kofra-api-core',
			'--test',
			'storage_rules',
			'--test',
			'regressions',
			'--test',
			'idempotency',
			'--test',
			'pipeline'
		],
		breaks: [
			{
				name: 'bucket-limited token accesses empty-grant key',
				file: 'crates/kofra-api-core/src/handlers/keys.rs',
				from: '!k.grants.is_empty() && k.grants.iter().all(',
				to: 'k.grants.iter().all(',
				says: 'bucket_limited_token_never_sees_renames_or_revokes_empty_grant_keys'
			},
			{
				name: 'PATCH grants allowed on ASVL limited key',
				file: 'crates/kofra-api-core/src/handlers/keys.rs',
				from: 'if id.starts_with(LIMITED_KEY_ID) && body.grants().is_some() {',
				to: 'if false && id.starts_with(LIMITED_KEY_ID) && body.grants().is_some() {',
				says: 'a_limited_key_cannot_have_its_grants_widened_by_update'
			},
			{
				name: 'cancel_deletion drops pending row when storage deletion is scheduled',
				file: 'crates/kofra-api-core/src/handlers/account.rs',
				from: 'if t.deletion.is_some() {\n        let _ = dir.drop_deletion_request(&ws, ctx.now_ms).await;\n        return Err(Problem::new("deletion_not_cancellable"));\n    }',
				to: 'let _ = t;',
				says: 'cancel_deletion_refuses_when_storage_deletion_is_scheduled_despite_pending_row'
			},
			{
				name: 'transient account_read_only cached in api_idempotency',
				file: 'crates/kofra-api-core/src/pipeline.rs',
				from: '&& code != Some("account_read_only")',
				to: '&& true',
				says: 'a_replay_returns_the_first_answer_whatever_the_account_state_is_now'
			},
			{
				name: 'transient account_unavailable cached in api_idempotency',
				file: 'crates/kofra-api-core/src/pipeline.rs',
				from: '&& code != Some("account_unavailable")',
				to: '&& true',
				says: 'a_replay_returns_the_first_answer_whatever_the_account_state_is_now'
			},
			{
				name: 'comma-merged Content-Type accepted',
				file: 'crates/kofra-api-core/src/validate.rs',
				from: "if content_type.contains(',') {",
				to: 'if false {',
				says: 'comma_merged_content_type_header_is_refused'
			},
			{
				name: 'keys.rotate skips IP address_rule precheck',
				file: 'crates/kofra-api-core/src/handlers/mod.rs',
				from: 'if matches!(op_id, "keys.create" | "keys.rotate") {',
				to: 'if matches!(op_id, "keys.create") {',
				says: 'an_address_refused_key_rotation_is_refused_before_touching_storage'
			},
			{
				name: '429 rate_limited credential creations write audit rows',
				file: 'crates/kofra-api-core/src/pipeline.rs',
				from: '&& resp.status < 500\n            && resp.status != 429',
				to: '&& resp.status < 500',
				says: 'rate_limited_credential_creations_write_zero_audit_rows'
			},
			{
				name: 'non-429 refused credential creations stop writing audit rows',
				file: 'crates/kofra-api-core/src/pipeline.rs',
				from: 'self.audit_refusal(&principal, audit_ctx, p).await;',
				to: 'let _ = (&principal, audit_ctx, p);',
				says: 'refused_credential_creations_write_refused_audit_rows_except_rate_limited'
			},
			{
				name: 'erase_smoke_tenant leaves erased tenant objects behind',
				file: 'crates/kofra-api-core/src/memory.rs',
				from: '            self.objects\n                .borrow_mut()\n                .retain(|(owner, _), _| owner != id);',
				to: '',
				says: 'an_erased_smoke_tenant_set_up_again_counts_only_its_new_bytes'
			},
			{
				name: 'erase_smoke_tenant clears other tenants objects globally',
				file: 'crates/kofra-api-core/src/memory.rs',
				from: '            self.objects\n                .borrow_mut()\n                .retain(|(owner, _), _| owner != id);',
				to: '            self.objects.borrow_mut().clear();',
				says: 'an_erased_smoke_tenant_set_up_again_counts_only_its_new_bytes'
			}
		]
	},
	{
		name: 'accounts, sessions, tokens, fixtures and operator SQL',
		cmd: 'cargo',
		args: [
			'test',
			'--locked',
			'-p',
			'kofra-store',
			'--test',
			'store_atomic',
			'--test',
			'api_ports',
			'--test',
			'fixture_erase',
			'--test',
			'operator'
		],
		breaks: [
			{
				name: 'disabling pending TOTP succeeds without enabled = 1',
				file: 'crates/kofra-store/src/account.rs',
				from: 'AND EXISTS (SELECT 1 FROM account_totp_credentials \\\n                                     WHERE user_id = ?1 AND enabled = 1)"\n                    ),\n                    p(),\n                ),\n                Stmt::new(\n                    format!(\n                        "DELETE FROM account_totp_credentials \\\n                         WHERE user_id = ?1 AND enabled = 1 AND {KEEP_MOVED} AND {USER_AT_E}"',
				to: 'AND EXISTS (SELECT 1 FROM account_totp_credentials \\\n                                     WHERE user_id = ?1)"\n                    ),\n                    p(),\n                ),\n                Stmt::new(\n                    format!(\n                        "DELETE FROM account_totp_credentials \\\n                         WHERE user_id = ?1 AND {KEEP_MOVED} AND {USER_AT_E}"',
				says: 'disabling_a_pending_totp_setup_refuses_without_writing'
			},
			{
				name: 'revoked session mutates profile via set_name',
				file: 'crates/kofra-store/src/account.rs',
				from: '"UPDATE account_users SET name = ?4, updated_at = ?5 \\\n                     WHERE id = ?1 AND epoch = ?2 AND {KEEP_AT_E}"',
				to: '"UPDATE account_users SET name = ?4, updated_at = ?5 \\\n                     WHERE id = ?1 AND epoch = ?2 AND (?3 IS NOT NULL OR ?3 IS NULL)"',
				says: 'revoked_or_stale_sessions_refuse_all_session_bound_writes'
			},
			{
				name: 'stale user epoch inserts a new session',
				file: 'crates/kofra-store/src/account.rs',
				from: 'WHERE EXISTS (SELECT 1 FROM account_users WHERE id = ?2 AND epoch = ?3)"',
				to: '"',
				says: 'stale_user_epoch_refuses_session_insert_update_and_touch'
			},
			{
				name: 'sign-up leaves sibling invites for same email usable',
				file: 'crates/kofra-store/src/account.rs',
				from: 'WHERE email_key = ?1 AND used_at IS NULL \\',
				to: 'WHERE 0 = 1 AND email_key = ?1 AND used_at IS NULL \\',
				says: 'sign_up_retires_every_unused_invite_for_that_email'
			},
			{
				name: 'revoked token drops idempotency_key within 24h allowing duplicate mint',
				file: 'crates/kofra-store/src/api.rs',
				from: 'WHERE workspace_id = ?1 AND idempotency_key = ?2 AND ?3 >= created_at + ?4",\n                    params![&t.workspace_id, key, t.created_at_ms, idempotency::TTL_MS],',
				to: 'WHERE workspace_id = ?1 AND idempotency_key = ?2 AND (revoked_at IS NOT NULL OR ?3 >= created_at + ?4)",\n                    params![&t.workspace_id, key, t.created_at_ms, idempotency::TTL_MS],',
				says: 'a_repeated_insert_of_the_same_keyed_token_answers_the_stored_one'
			},
			{
				name: 'erased smoke tenant still queued for logged key revocation',
				file: 'crates/kofra-store/src/fixture.rs',
				from: '.filter(|w| !erased.contains(w.id.as_str()))',
				to: '.filter(|_| true)',
				says: 'an_erased_smoke_tenant_skips_logged_and_pending_key_revocations'
			},
			{
				name: 'finished audit row stays pending',
				file: 'crates/kofra-store/src/fixture.rs',
				from: 'SET outcome = ?2, status = ?3, code = ?4 WHERE id = ?1"',
				to: 'SET status = ?3, code = ?4 WHERE id = ?1 AND ?2 IS NOT NULL"',
				says: 'a_finished_audit_row_replaces_its_pending_state'
			},
			{
				name: 'orphan workspace member misclassified as Journey fixture',
				file: 'crates/kofra-store/src/operator.rs',
				from: 'FROM api_members AS m LEFT JOIN account_users AS u ON u.id = m.user_id',
				to: 'FROM api_members AS m JOIN account_users AS u ON u.id = m.user_id',
				says: 'a_journey_workspace_with_an_orphan_member_is_not_classified_as_journey'
			},
			{
				name: 'revoked or stale session deletes other sessions via delete_sessions',
				file: 'crates/kofra-store/src/account.rs',
				from: '"DELETE FROM account_sessions WHERE user_id = ?1 AND id <> ?3 \\\n                         AND {USER_AT_E} AND {KEEP_AT_E}"',
				to: '"DELETE FROM account_sessions WHERE user_id = ?1 AND id <> ?3 \\\n                         AND (?2 IS NOT NULL OR ?2 IS NULL)"',
				says: 'revoked_or_stale_sessions_refuse_all_session_bound_writes'
			}
		]
	},
	{
		name: 'account passkey verification invariant (A6)',
		cmd: 'cargo',
		args: [
			'test',
			'--locked',
			'-p',
			'kofra-account',
			'--test',
			'passkeys',
			'an_unverified_account_cannot_sign_in_with_a_passkey'
		],
		breaks: [
			{
				name: 'unverified user finishes passkey sign-in',
				file: 'crates/kofra-account/src/passkeys.rs',
				from: '.filter(|u| u.email_verified_at.is_some())',
				to: '',
				says: 'an_unverified_account_cannot_sign_in_with_a_passkey'
			}
		]
	},
	{
		name: 'account workspace provisioning outage invariant (A8)',
		cmd: 'cargo',
		args: [
			'test',
			'--locked',
			'-p',
			'kofra-account',
			'--test',
			'flows',
			'--',
			'workspace_creation_returns_setting_up_when_provisioning_hits_transient_outage',
			'rejected_tenant_whose_close_fails_or_loses_reply_never_returns_setting_up'
		],
		breaks: [
			{
				name: 'transient provisioning outage returns 503 after workspace commit',
				file: 'crates/kofra-account/src/service.rs',
				from: 'let rejected = matches!(\n            self.provision_attempt(&ws.id).await,\n            Ok(Provisioned::Closed) | Err(ProvisionFailure::CloseFailed(_))\n        );',
				to: 'let rejected = matches!(\n            self.provision_attempt(&ws.id).await,\n            Ok(Provisioned::Closed) | Err(_)\n        );',
				says: 'workspace_creation_returns_setting_up_when_provisioning_hits_transient_outage'
			},
			{
				name: 'rejected tenant whose close fails or loses reply returns 201 setting_up',
				file: 'crates/kofra-account/src/service.rs',
				from: 'Ok(Provisioned::Closed) | Err(ProvisionFailure::CloseFailed(_))',
				to: 'Ok(Provisioned::Closed)',
				says: 'rejected_tenant_whose_close_fails_or_loses_reply_never_returns_setting_up'
			}
		]
	}
];

export function failureLines(cmd, text) {
	const lines = text.split('\n');
	if (cmd === 'cargo') {
		if (!text.includes('test result: FAILED.')) return [];
		const out = [];
		let inFailureBlock = false;
		for (const line of lines) {
			if (/^test .+ \.\.\. FAILED$/.test(line)) {
				out.push(line);
			} else if (/^---- .+ stdout ----$/.test(line)) {
				inFailureBlock = true;
				out.push(line);
			} else if (inFailureBlock) {
				if (line === 'failures:') {
					inFailureBlock = false;
				} else {
					out.push(line);
				}
			}
		}
		return out;
	}
	if (cmd === 'node') {
		if (!/^ℹ fail [1-9]\d*/m.test(text)) return [];
		const out = [];
		let inSummary = false;
		for (const line of lines) {
			if (/^✖ failing tests:\s*$/.test(line)) {
				inSummary = true;
				continue;
			}
			if (inSummary || /^\s*✖ /.test(line)) {
				out.push(line);
			}
		}
		return out;
	}
	return [];
}

export function matchFailure(suite, run, says) {
	if (run === null || run.passed) return null;
	return failureLines(suite.cmd, run.text).find((line) => line.includes(says)) ?? null;
}

function main() {
	const root = join(dirname(fileURLToPath(import.meta.url)), '..', '..', '..');
	const work = join(root, 'target', 'verify-usage-totals');
	const tree = join(work, 'tree');

	function runSuite(suite) {
		const run = spawnSync(suite.cmd, suite.args, {
			cwd: tree,
			encoding: 'utf8',
			maxBuffer: 1 << 28,
			env: { ...process.env, CARGO_TARGET_DIR: join(work, 'build') }
		});
		return { passed: run.status === 0, text: `${run.stdout}\n${run.stderr}` };
	}

	rmSync(tree, { recursive: true, force: true });
	const dirs = [
		'.agents/skills/verify-usage-totals/self-test.mjs',
		'Cargo.toml',
		'Cargo.lock',
		'rust-toolchain.toml',
		'crates',
		'workers',
		'xtask',
		'generated',
		'migrations',
		'test',
		'tools'
	];
	function listFiles(rootDir, entries) {
		if (existsSync(join(rootDir, '.git'))) {
			const raw = execFileSync(
				'git',
				['ls-files', '-z', '-co', '--exclude-standard', '--', ...entries],
				{
					cwd: rootDir,
					encoding: 'utf8'
				}
			);
			return raw.split('\0').filter((file) => file && existsSync(join(rootDir, file)));
		}
		const out = [];
		const walk = (rel) => {
			const full = join(rootDir, rel);
			if (!existsSync(full)) return;
			const st = statSync(full);
			if (st.isFile()) {
				out.push(rel);
				return;
			}
			if (!st.isDirectory()) return;
			for (const ent of readdirSync(full, { withFileTypes: true })) {
				if (ent.name === 'target' || ent.name === 'node_modules' || ent.name === '.git') continue;
				walk(join(rel, ent.name));
			}
		};
		for (const entry of entries) walk(entry);
		return out;
	}

	for (const file of listFiles(root, dirs)) {
		mkdirSync(dirname(join(tree, file)), { recursive: true });
		cpSync(join(root, file), join(tree, file));
	}

	const originals = new Map();
	for (const suite of SUITES) {
		for (const b of suite.breaks) {
			if (!originals.has(b.file)) {
				originals.set(b.file, readFileSync(join(tree, b.file), 'utf8'));
			}
		}
	}

	for (const suite of SUITES) {
		const real = runSuite(suite);
		if (!real.passed) {
			console.log(`BROKEN  ${suite.name}\n${real.text}`);
			process.exit(1);
		}
		console.log(`ok      ${suite.name}`);
	}

	let failed = false;
	let caughtCount = 0;
	let totalCount = 0;
	for (const suite of SUITES) {
		for (const { name, file, from, to, says } of suite.breaks) {
			totalCount += 1;
			const source = originals.get(file);
			const found = source.split(from).length === 2;
			let run = null;
			if (found) {
				writeFileSync(join(tree, file), source.replace(from, to));
				try {
					run = runSuite(suite);
				} finally {
					writeFileSync(join(tree, file), source);
				}
			}
			const matched = matchFailure(suite, run, says);
			const caught = matched !== null;
			if (caught) caughtCount += 1;
			console.log(`${caught ? 'caught ' : found ? 'MISSED ' : 'GONE   '} ${name}`);
			if (caught) {
				console.log(`        ${matched.trim()}`);
			} else if (found) {
				console.log(run.text);
			}
			failed ||= !caught;
		}
	}
	console.log(`summary ${caughtCount}/${totalCount} breaks caught across ${SUITES.length} suites`);
	process.exit(failed ? 2 : 0);
}

if (process.argv[1] && fileURLToPath(import.meta.url) === resolve(process.argv[1])) {
	main();
}
