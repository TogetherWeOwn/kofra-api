import { test } from 'node:test';
import assert from 'node:assert/strict';
import { createHmac, randomBytes } from 'node:crypto';
import { withBillingWorker } from './checkout-guard.mjs';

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

// Like Stripe's v1 API, a POST with a known key gets the saved first answer, errors included.
function fakeStripe(subscription) {
	const saved = new Map();
	const stripe = {
		failing: false,
		down: false,
		async handler(request) {
			const { origin, pathname } = new URL(request.url);
			assert.equal(`${origin}${pathname}`, 'https://api.stripe.com/v1/subscriptions/sub_fixture');
			if (stripe.down) return Response.json({ error: { type: 'api_error' } }, { status: 500 });
			if (request.method === 'GET') return Response.json(subscription);
			const key = request.headers.get('Idempotency-Key');
			const { status, body } = saved.get(key) ?? answer(await request.text());
			if (key) saved.set(key, { status, body });
			return Response.json(body, { status });
		}
	};
	const answer = (form) => {
		if (stripe.failing) return { status: 500, body: { error: { type: 'api_error' } } };
		subscription.cancel_at = Number(new URLSearchParams(form).get('cancel_at'));
		return { status: 200, body: structuredClone(subscription) };
	};
	return stripe;
}

async function withSubscriber({ age = 60 }, run) {
	const contractStart = now() - age * DAY;
	const start = contractStart + Math.floor(age / 365) * 365 * DAY;
	const end = start + 365 * DAY;
	const subscription = {
		id: 'sub_fixture',
		customer: 'cus_fixture',
		livemode: false,
		cancel_at: null,
		items: {
			data: [{ price: { id: 'price_base' }, current_period_start: start, current_period_end: end }],
			has_more: false
		}
	};
	const stripe = fakeStripe(subscription);
	return await withBillingWorker(
		{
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
				const payload = Buffer.from(`v1|ws_owner|usr_owner|ses_fixture|${now() + 50}`).toString(
					'base64url'
				);
				const tag = createHmac('sha256', Buffer.from(assertionKey, 'hex'))
					.update(`kofra-console-assertion-v1\n${payload}`)
					.digest('base64url');
				return mf.dispatchFetch(`http://console.invalid/billing/v1/${route}`, {
					method,
					headers: { Authorization: `Bearer kofra_cs_${payload}.${tag}` }
				});
			};
			const cancel = async () => (await call('POST', 'cancel')).status;
			const withdraw = async () => (await call('POST', 'withdraw')).status;
			const shown = async () => {
				const response = await call('GET', 'state');
				const body = await response.json();
				assert.equal(response.status, 200, JSON.stringify(body));
				return { pending: body.actions.pending, ends_at: body.actions.ends_at };
			};
			return run({ cancel, end, shown, stripe, subscription, withdraw });
		}
	);
}

export function cancelAgain(options) {
	test('a cancellation the customer is told about is set at Stripe', options, async (t) => {
		await t.test('again after the plan was resumed', () =>
			withSubscriber({}, async ({ cancel, end, subscription }) => {
				assert.deepEqual([await cancel(), subscription.cancel_at], [200, end]);
				subscription.cancel_at = null;
				assert.deepEqual([await cancel(), subscription.cancel_at], [200, end]);
			})
		);

		await t.test('on a retry after Stripe answered with an error', () =>
			withSubscriber({}, async ({ cancel, end, stripe, subscription }) => {
				stripe.failing = true;
				assert.deepEqual([await cancel(), subscription.cancel_at], [503, null]);
				stripe.failing = false;
				assert.deepEqual([await cancel(), subscription.cancel_at], [200, end]);
			})
		);
	});

	test('billing shows a request as received only when it was', options, async (t) => {
		for (const failure of ['failing', 'down'])
			await t.test(`not a cancellation that failed at Stripe (${failure})`, () =>
				withSubscriber({}, async ({ cancel, end, shown, stripe }) => {
					stripe[failure] = true;
					assert.equal(await cancel(), 503);
					assert.deepEqual(await shown(), { pending: false, ends_at: null });
					stripe[failure] = false;
					assert.equal(await cancel(), 200);
					assert.deepEqual(await shown(), { pending: true, ends_at: end });
				})
			);

		for (const [name, age, action] of [
			['a withdrawal', 2, 'withdraw'],
			['a cancellation in the refund window', 2, 'cancel'],
			['a cancellation of a renewed annual plan', 400, 'cancel']
		])
			await t.test(`${name} waits for a person`, () =>
				withSubscriber({ age }, async (subject) => {
					assert.equal(await subject[action](), 200);
					assert.equal(subject.subscription.cancel_at, null);
					assert.deepEqual(await subject.shown(), { pending: true, ends_at: null });
				})
			);
	});
}
