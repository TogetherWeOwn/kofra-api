import assert from 'node:assert/strict';
import { test } from 'node:test';
import { assertion, FIXTURE_TIME, withBillingWorker } from './checkout-guard.mjs';
import {
	PAYG,
	WEBHOOK_URL,
	accountRows,
	fakeSubscription,
	webhook,
	withIds
} from './daily-bill.mjs';

const START = Date.UTC(2027, 0, 1) / 1000;
const NOW = START + 60;

export function legacyPaymentSource(options) {
	test('metered billing recognizes legacy payment sources', options, async (t) => {
		const cases = [
			{ name: 'subscription_card', subscriptionSource: true, expected: 'paid' },
			{ name: 'customer_card', customerSource: true, expected: 'paid' },
			{ name: 'reusable_source', customerSource: true, reusable: true, expected: 'paid' },
			{ name: 'unverified', customerSource: true, verified: false, expected: 'awaiting_payment' },
			{ name: 'no_source', expected: 'paused' },
			{ name: 'paused_collection', customerSource: true, paused: true, expected: 'paused' },
			{ name: 'paused_modern', method: 'card', paused: true, expected: 'paused' },
			{ name: 'modern_card', method: 'card', expected: 'paid' },
			{ name: 'noncard_override', method: 'sepa_debit', customerSource: true, expected: 'paused' },
			{ name: 'customer_override', customerMethod: true, customerSource: true, expected: 'paused' },
			{ name: 'other_customer', subscriptionSource: true, wrongOwner: true, expected: 'paused' },
			{ name: 'manual_invoice', subscriptionSource: true, manual: true, expected: 'paused' }
		].map((one, i) => withIds({ ...one, plan: PAYG }, i));
		const replies = new Map();
		for (const one of cases) {
			const sub = fakeSubscription(one, START, [START, START + 31 * 86_400]);
			const source = one.reusable
				? {
						id: 'src_fixture',
						object: 'source',
						type: 'card',
						status: 'chargeable',
						usage: 'reusable',
						customer: sub.customer
					}
				: { id: 'card_fixture', object: 'card', customer: sub.customer };
			if (one.wrongOwner) source.customer = 'cus_other';
			sub.default_source = one.subscriptionSource ? source : null;
			sub.default_payment_method = one.method ? { type: one.method, customer: sub.customer } : null;
			if (one.name === 'subscription_card') delete sub.default_payment_method;
			if (one.paused) sub.pause_collection = { behavior: 'void' };
			if (one.manual) sub.collection_method = 'send_invoice';
			replies.set(`/v1/subscriptions/${sub.id}`, sub);
			replies.set(`/v1/customers/${sub.customer}`, {
				id: sub.customer,
				object: 'customer',
				livemode: false,
				default_source: one.customerSource ? source : null,
				invoice_settings: { default_payment_method: one.customerMethod ? 'pm_fixture' : null }
			});
		}
		const handler = (request) => {
			const url = new URL(request.url);
			assert.equal(url.origin, 'https://api.stripe.com');
			assert.equal(request.method, 'GET');
			const reply = replies.get(url.pathname);
			assert.ok(reply, url.pathname);
			const expanded = url.searchParams.getAll('expand[]').includes('default_source');
			return Response.json({
				...reply,
				default_source: expanded ? reply.default_source : (reply.default_source?.id ?? null)
			});
		};

		await withBillingWorker({ outbound: { handler }, fixtureClock: true }, async ({ mf, db }) => {
			const statement = (sql, ...values) => db.prepare(sql).bind(...values);
			await db.batch([
				...accountRows(db, cases, START),
				statement(
					`INSERT INTO account_users
					 (id, email, email_key, name, password_hash, email_verified_at, created_at, updated_at)
					 VALUES ('usr_owner', ?1, ?1, 'Fixture', 'x', 1, 1, 1)`,
					`owner${'@'}example.com`
				),
				...cases.flatMap(({ workspace, verified = true }) => [
					statement(
						`INSERT INTO api_members (workspace_id, user_id, role, status, created_at)
						 VALUES (?1, 'usr_owner', 'owner', 'active', 1)`,
						workspace
					),
					statement(
						`UPDATE billing_accounts SET status = 'checkout_pending', payment_verified = ?2, contract_started_at = NULL
						 WHERE workspace_id = ?1`,
						workspace,
						Number(verified)
					)
				])
			]);

			const state = async (workspace, at, checkActions = false) => {
				const response = await mf.dispatchFetch('http://console.invalid/billing/v1/state', {
					headers: {
						[FIXTURE_TIME]: String(at * 1000),
						Authorization: `Bearer ${assertion(workspace, 'usr_owner', at * 1000)}`
					}
				});
				assert.equal(response.status, 200);
				const { status, capacity_status, actions } = await response.json();
				if (checkActions) assert.deepEqual([actions.cancel, actions.withdraw], [true, true]);
				return [status, capacity_status];
			};
			for (const { name, workspace, expected } of cases) {
				await t.test(name, async () => {
					assert.deepEqual(await state(workspace, NOW), ['checkout_pending', 'paused']);
					const response = await mf.dispatchFetch(
						WEBHOOK_URL,
						webhook(NOW, {
							id: `evt_${name}`,
							created: NOW,
							type: 'customer.subscription.updated',
							data: { object: { id: `sub_${name}`, customer: `cus_${name}` } }
						})
					);
					assert.equal(response.status, 204, await response.text());
					assert.deepEqual(await state(workspace, NOW), [
						expected === 'paused' ? 'checkout_pending' : 'active',
						expected
					]);
				});
			}

			const changes = [
				{
					name: 'customer_card',
					path: '/v1/customers/cus_customer_card',
					defaultSource: {
						id: 'src_replacement',
						object: 'source',
						type: 'sepa_debit',
						status: 'chargeable',
						usage: 'reusable',
						customer: 'cus_customer_card'
					},
					type: 'customer.updated',
					data: {
						object: { id: 'cus_customer_card', default_source: 'src_replacement' },
						previous_attributes: { default_source: 'card_fixture' }
					}
				},
				{
					name: 'reusable_source',
					path: '/v1/customers/cus_reusable_source',
					type: 'customer.source.deleted',
					data: { object: { id: 'src_fixture', object: 'source', customer: 'cus_reusable_source' } }
				},
				{
					name: 'subscription_card',
					path: '/v1/subscriptions/sub_subscription_card',
					type: 'payment_method.detached',
					data: {
						object: { id: 'pm_fixture', customer: null },
						previous_attributes: { customer: 'cus_subscription_card' }
					}
				}
			];
			for (const { name, path, defaultSource = null, type, data } of changes) {
				await t.test(`${type} pauses capacity after the legacy default changes`, async () => {
					const { workspace } = cases.find((one) => one.name === name);
					const at = NOW + 1;
					assert.deepEqual(await state(workspace, at), ['active', 'paid']);
					replies.get(path).default_source = defaultSource;
					const response = await mf.dispatchFetch(
						WEBHOOK_URL,
						webhook(at, { id: `evt_change_${name}`, created: at, type, data })
					);
					assert.equal(response.status, 204, await response.text());
					assert.deepEqual(await state(workspace, at, true), ['suspended', 'paused']);
					const repeated = await mf.dispatchFetch(
						WEBHOOK_URL,
						webhook(at, { id: `evt_change_${name}`, created: at, type, data })
					);
					assert.equal(repeated.status, 204, await repeated.text());
					assert.deepEqual(await state(workspace, at, true), ['suspended', 'paused']);
				});
			}
		});
	});
}
