import { test } from 'node:test';
import assert from 'node:assert/strict';
import { createHmac, randomBytes } from 'node:crypto';
import { billingSettings } from '../../../../test/fixtures/billing.mjs';
import { withTrigger } from '../lifecycle.mjs';
import { FIXTURE_TIME, withBillingWorker } from './checkout-guard.mjs';

const DAY = 86_400;
const now = () => Math.floor(Date.now() / 1000);
const assertionKey = randomBytes(32).toString('hex');

const plan = {
	id: 'plan-12m',
	label: 'Fixed',
	setting: 'STRIPE_PRICE_PLAN_12M',
	product: 'plan',
	months: 12,
	capacity_tb: 1,
	cents: 6000,
	minimum_monthly_cents: null,
	first_term: null,
	founders_cap: null
};

function fakeStripe(subscription) {
	const saved = new Map();
	return {
		async handler(request) {
			const { origin, pathname } = new URL(request.url);
			assert.equal(`${origin}${pathname}`, 'https://api.stripe.com/v1/subscriptions/sub_fixture');
			if (request.method === 'GET') return Response.json(subscription);
			assert.equal(request.method, 'POST');
			const key = request.headers.get('Idempotency-Key');
			if (key && saved.has(key)) return Response.json(saved.get(key));
			subscription.cancel_at = Number(new URLSearchParams(await request.text()).get('cancel_at'));
			if (key) saved.set(key, structuredClone(subscription));
			return Response.json(subscription);
		}
	};
}

async function withSubscriber({ age = 60 }, run) {
	let clock = now();
	const contractStart = clock - age * DAY;
	const start = contractStart + Math.floor(age / 365) * 365 * DAY;
	const end = start + 365 * DAY;
	const subscription = {
		id: 'sub_fixture',
		customer: 'cus_fixture',
		livemode: false,
		default_payment_method: null,
		ended_at: null,
		cancel_at: null,
		cancel_at_period_end: false,
		start_date: contractStart,
		status: 'active',
		collection_method: 'charge_automatically',
		latest_invoice: null,
		items: {
			data: [
				{
					quantity: 1,
					price: { id: 'price_base', unit_amount: 6000, recurring: { meter: null } },
					current_period_start: start,
					current_period_end: end
				},
				{
					price: { id: 'price_over', unit_amount: null, recurring: { meter: 'mtr_over' } },
					current_period_start: now() - DAY,
					current_period_end: now() + 27 * DAY
				}
			],
			has_more: false
		}
	};
	const stripe = fakeStripe(subscription);
	return await withBillingWorker(
		{
			fixtureClock: true,
			outbound: stripe,
			settings: { ASSERTION_KEY: assertionKey }
		},
		async ({ mf, db }) => {
			const at = Date.now();
			await db.batch([
				db
					.prepare(
						`INSERT INTO account_users
				   (id, email, email_key, name, password_hash, email_verified_at, created_at, updated_at)
				 VALUES ('usr_owner', ?1, ?1, 'Fixture', 'x', ?2, ?2, ?2)`
					)
					.bind(`owner${'@'}example.com`, at),
				db
					.prepare(
						`INSERT INTO api_workspaces (id, tenant_id, state, created_at)
				 VALUES ('ws_owner', 't_1111111111111111', 'active', ?1)`
					)
					.bind(at),
				db
					.prepare(
						`INSERT INTO api_members (workspace_id, user_id, role, status, created_at)
				 VALUES ('ws_owner', 'usr_owner', 'owner', 'active', ?1)`
					)
					.bind(at),
				db
					.prepare(
						`INSERT INTO billing_accounts
				   (workspace_id, customer_id, subscription_id, status, plan, plan_snapshot, base_price_id,
				    overage_price_id, ever_billed, payment_verified, contract_started_at, funded_through)
				 VALUES ('ws_owner', 'cus_fixture', 'sub_fixture', 'active', ?1, ?2, 'price_base',
				         'price_over', 1, 1, ?3, ?4)`
					)
					.bind(plan.id, JSON.stringify(plan), contractStart, end)
			]);
			const call = async (method, route) => {
				const payload = Buffer.from(`v1|ws_owner|usr_owner|ses_fixture|${clock + 50}`).toString(
					'base64url'
				);
				const tag = createHmac('sha256', Buffer.from(assertionKey, 'hex'))
					.update(`kofra-console-assertion-v1\n${payload}`)
					.digest('base64url');
				return mf.dispatchFetch(`http://console.invalid/billing/v1/${route}`, {
					method,
					headers: {
						[FIXTURE_TIME]: String(clock * 1000),
						Authorization: `Bearer kofra_cs_${payload}.${tag}`
					}
				});
			};
			const cancel = async () => (await call('POST', 'cancel')).status;
			const withdraw = async () => (await call('POST', 'withdraw')).status;
			const shown = async () => {
				const response = await call('GET', 'state');
				const body = await response.json();
				assert.equal(response.status, 200, JSON.stringify(body));
				assert.equal(body.status, subscription.status);
				return { pending: body.actions.pending, ends_at: body.actions.ends_at };
			};
			const deliver = async (id, cancelAt = subscription.cancel_at, created = clock) => {
				const body = JSON.stringify({
					id,
					created,
					type: subscription.ended_at
						? 'customer.subscription.deleted'
						: 'customer.subscription.updated',
					livemode: false,
					data: {
						object: { id: subscription.id, customer: subscription.customer, cancel_at: cancelAt }
					}
				});
				const stamp = clock;
				const signature = createHmac('sha256', billingSettings.STRIPE_WEBHOOK_SECRET)
					.update(`${stamp}.${body}`)
					.digest('hex');
				const response = await mf.dispatchFetch('http://console.invalid/billing/v1/webhook', {
					method: 'POST',
					headers: {
						[FIXTURE_TIME]: String(clock * 1000),
						'Stripe-Signature': `t=${stamp},v1=${signature}`,
						'Content-Type': 'application/json'
					},
					body
				});
				assert.equal(response.status, 204, await response.text());
				assert.ok(
					await db
						.prepare('SELECT processed_at FROM billing_webhook_events WHERE id = ?')
						.bind(id)
						.first('processed_at')
				);
			};
			const finish = async () => {
				clock = end + 60;
				Object.assign(subscription, { status: 'canceled', ended_at: end });
				await deliver('evt_deleted');
			};
			return run({ cancel, withdraw, shown, subscription, deliver, finish, end, db });
		}
	);
}

export function pendingActions(options) {
	for (const [write, operation] of [
		['end-date update', 'UPDATE OF cancellation_scheduled_at ON billing_accounts'],
		['action insert', 'INSERT ON billing_customer_actions']
	]) {
		test(`a signed update recovers Stripe cancellation after a failed ${write}`, options, () =>
			withSubscriber({}, async ({ cancel, db, deliver, end, finish, shown, subscription }) => {
				await withTrigger(db, 'fail_write', `BEFORE ${operation}`, async () => {
					assert.equal(await cancel(), 503);
					assert.equal(subscription.cancel_at, end);
				});
				assert.equal(
					await db.prepare('SELECT count(*) AS n FROM billing_customer_actions').first('n'),
					0
				);
				await deliver('evt_accepted');
				assert.deepEqual(await shown(), { pending: true, ends_at: end });
				subscription.cancel_at = null;
				await deliver('evt_resumed');
				assert.deepEqual(await shown(), { pending: false, ends_at: null });
				subscription.cancel_at = end;
				await finish();
				assert.deepEqual(await shown(), { pending: false, ends_at: null });
			})
		);
	}

	test('a completed automatic cancellation no longer looks pending', options, () =>
		withSubscriber({}, async ({ cancel, db, deliver, end, finish, shown, subscription }) => {
			assert.equal(await cancel(), 200);
			assert.deepEqual(await shown(), { pending: true, ends_at: end });
			Object.assign(subscription, { status: 'canceled', ended_at: now() });
			await deliver('evt_canceled');
			assert.deepEqual(await shown(), { pending: false, ends_at: end });
			await finish();
			assert.deepEqual(await shown(), { pending: false, ends_at: null });
			assert.equal(
				await db
					.prepare('SELECT cancellation_scheduled_at FROM billing_accounts')
					.first('cancellation_scheduled_at'),
				null
			);

			// A deletion processed before the fix may never be delivered again.
			await db.prepare('UPDATE billing_accounts SET cancellation_scheduled_at = ?').bind(end).run();
			assert.deepEqual(await shown(), { pending: false, ends_at: null });
		})
	);

	test(
		'a signed resume clears the request and a late resume cannot undo another cancellation',
		options,
		() =>
			withSubscriber({}, async ({ cancel, shown, subscription, deliver, end }) => {
				assert.equal(await cancel(), 200);
				await deliver('evt_cancel');
				assert.deepEqual(await shown(), { pending: true, ends_at: end });
				subscription.cancel_at = null;
				const resumed = now();
				await deliver('evt_resume', null, resumed);
				assert.deepEqual(await shown(), { pending: false, ends_at: null });
				assert.equal(await cancel(), 200);
				assert.equal(subscription.cancel_at, end);
				for (const id of ['evt_resume', 'evt_late']) {
					await deliver(id, null, resumed);
					assert.deepEqual(await shown(), { pending: true, ends_at: end });
				}
			})
	);
	test(
		'a signed update keeps a legacy cancellation pending after a policy window shrinks',
		options,
		() =>
			withSubscriber({ age: 60 }, async ({ db, deliver, shown }) => {
				await db
					.prepare(
						`INSERT INTO billing_customer_actions (workspace_id,subscription_id,owner_id,kind,requested_at)
					 VALUES ('ws_owner','sub_fixture','usr_owner','cancel',?)`
					)
					.bind(now() - 40 * DAY)
					.run();
				await deliver('evt_active');
				assert.deepEqual(await shown(), { pending: true, ends_at: null });
			})
	);
	test(
		'a signed update keeps a legacy cancellation pending after contract_started_at arrives',
		options,
		() =>
			withSubscriber({ age: 60 }, async ({ db, deliver, shown }) => {
				await db
					.prepare(
						"UPDATE billing_accounts SET contract_started_at = NULL WHERE workspace_id = 'ws_owner'"
					)
					.run();
				await db
					.prepare(
						`INSERT INTO billing_customer_actions (workspace_id,subscription_id,owner_id,kind,requested_at)
					 VALUES ('ws_owner','sub_fixture','usr_owner','cancel',?)`
					)
					.bind(now() - DAY)
					.run();
				await deliver('evt_populate_start');
				await deliver('evt_reconcile_after_start');
				assert.deepEqual(await shown(), { pending: true, ends_at: null });
			})
	);
	test('an annual cancellation during rollback stays pending after redeploy', options, () =>
		withSubscriber({ age: 400 }, async ({ db, deliver, shown }) => {
			await db
				.prepare(
					`INSERT INTO billing_customer_actions
				   (workspace_id, subscription_id, owner_id, kind, requested_at, manual_review)
				 VALUES ('ws_owner', 'sub_fixture', 'usr_owner', 'cancel', ?, 0)`
				)
				.bind(now() - 300 * DAY)
				.run();
			assert.deepEqual(await shown(), { pending: false, ends_at: null });

			// The pre-0013 Worker accepts a renewed annual request by updating only kind.
			const retry = await db
				.prepare(
					`INSERT INTO billing_customer_actions
				   (workspace_id, subscription_id, owner_id, kind, requested_at)
				 VALUES ('ws_owner', 'sub_fixture', 'usr_owner', 'cancel', ?)
				 ON CONFLICT(workspace_id, subscription_id, kind) DO UPDATE SET kind = excluded.kind`
				)
				.bind(now())
				.run();
			assert.equal(retry.meta.changes, 1);
			assert.deepEqual(await shown(), { pending: true, ends_at: null });
			await deliver('evt_renewed');
			assert.deepEqual(await shown(), { pending: true, ends_at: null });
		})
	);
	for (const [name, age, action] of [
		['withdrawal', 2, 'withdraw'],
		['refund-window cancellation', 2, 'cancel'],
		['renewed annual cancellation', 400, 'cancel']
	]) {
		test(`a signed update preserves a pending ${name}`, options, () =>
			withSubscriber({ age }, async (subject) => {
				assert.equal(await subject[action](), 200);
				await subject.deliver('evt_active');
				assert.deepEqual(await subject.shown(), { pending: true, ends_at: null });
				subject.subscription.cancel_at = subject.end;
				await subject.finish();
				assert.deepEqual(await subject.shown(), { pending: true, ends_at: null });
				assert.equal(
					await subject.db.prepare('SELECT kind FROM billing_customer_actions').first('kind'),
					action
				);
			})
		);
	}
}
