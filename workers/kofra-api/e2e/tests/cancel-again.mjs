import { test } from 'node:test';
import assert from 'node:assert/strict';
import { createHmac, randomBytes } from 'node:crypto';
import { startBillingWorker } from './checkout-guard.mjs';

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
		async handler(request) {
			const { origin, pathname } = new URL(request.url);
			assert.equal(`${origin}${pathname}`, 'https://api.stripe.com/v1/subscriptions/sub_fixture');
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

async function subscriber(t) {
	const start = now() - 60 * DAY;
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
	const { mf, db } = await startBillingWorker(t, {
		outbound: stripe,
		settings: { ASSERTION_KEY: assertionKey }
	});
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
			.bind(plan.id, JSON.stringify(plan), start, end)
	]);
	const cancel = async () => {
		const payload = Buffer.from(`v1|ws_owner|usr_owner|ses_fixture|${now() + 50}`).toString(
			'base64url'
		);
		const tag = createHmac('sha256', Buffer.from(assertionKey, 'hex'))
			.update(`kofra-console-assertion-v1\n${payload}`)
			.digest('base64url');
		const { status } = await mf.dispatchFetch('http://console.invalid/billing/v1/cancel', {
			method: 'POST',
			headers: { Authorization: `Bearer kofra_cs_${payload}.${tag}` }
		});
		return status;
	};
	return { cancel, end, stripe, subscription };
}

export function cancelAgain(options) {
	test('a cancellation the customer is told about is set at Stripe', options, async (t) => {
		await t.test('again after the plan was resumed', async (t) => {
			const { cancel, end, subscription } = await subscriber(t);
			assert.deepEqual([await cancel(), subscription.cancel_at], [200, end]);
			subscription.cancel_at = null;
			assert.deepEqual([await cancel(), subscription.cancel_at], [200, end]);
		});

		await t.test('on a retry after Stripe answered with an error', async (t) => {
			const { cancel, end, stripe, subscription } = await subscriber(t);
			stripe.failing = true;
			assert.deepEqual([await cancel(), subscription.cancel_at], [503, null]);
			stripe.failing = false;
			assert.deepEqual([await cancel(), subscription.cancel_at], [200, end]);
		});
	});
}
