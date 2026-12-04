import assert from 'node:assert/strict';
import { test } from 'node:test';
import { prepaidCatalog, stripePrepaidCatalog } from '../tools/release/prepaid-catalog.mjs';

const input = {
	prepaid_monthly_cents: [901, 802, 703],
	founders_monthly_cents: 604,
	founders_minimum_tb: 8,
	founders_limit: 12,
	download_multiple: 2,
	extra_per_gb_cents: 3
};
const catalog = prepaidCatalog(JSON.stringify(input));

function stripeFixture() {
	const products = new Map();
	const prices = new Map();
	const writes = [];
	const request = async (path, method, params) => {
		if (method === 'GET') {
			if (path === '/account') return { id: 'acct_fixture' };
			if (path.startsWith('/products/')) return products.get(path.split('/').at(-1)) ?? null;
			if (path === '/prices') {
				return {
					data: [...prices.values()].filter(
						(price) =>
							price.lookup_key === params['lookup_keys[0]'] &&
							String(price.active) === params.active
					),
					has_more: false
				};
			}
		} else if (method === 'POST') {
			writes.push(path);
			if (path === '/products') {
				const metadata = Object.fromEntries(
					Object.entries(params)
						.filter(([key]) => key.startsWith('metadata['))
						.map(([key, value]) => [key.slice(9, -1), value])
				);
				products.set(params.id, {
					id: params.id,
					name: params.name,
					metadata,
					active: true,
					livemode: false
				});
				return;
			}
			if (path === '/prices') {
				const id = `price_fixture${prices.size + 1}`;
				prices.set(id, {
					id,
					product: params.product,
					lookup_key: params.lookup_key,
					currency: params.currency,
					unit_amount: Number(params.unit_amount),
					unit_amount_decimal: params.unit_amount,
					tax_behavior: params.tax_behavior,
					billing_scheme: 'per_unit',
					active: true,
					livemode: false,
					recurring: {
						interval: params['recurring[interval]'],
						interval_count: Number(params['recurring[interval_count]']),
						usage_type: params['recurring[usage_type]']
					}
				});
				return;
			}
			const id = path.split('/').at(-1);
			const object = (path.startsWith('/prices/') ? prices : products).get(id);
			assert.ok(object);
			object.active = params.active === 'true';
			return;
		}
		assert.fail(`Unexpected Stripe request ${method} ${path}`);
	};
	return { products, prices, writes, request, account: 'acct_fixture', live: false };
}

test('publishes the whole-TB rate and the minimum purchase for each term', () => {
	assert.deepEqual(
		catalog.prices.map((plan) => [plan.years, plan.cents]),
		[
			[1, 10812],
			[2, 19248],
			[3, 25308],
			[3, 21744]
		]
	);
	assert.equal(catalog.listing.checkout_enabled, false);
	assert.ok(
		catalog.listing.plans.every(
			(plan) => plan.capacity_increment_tb === 1 && plan.first_term_amount === null
		)
	);
	const founders = catalog.listing.plans.at(-1);
	assert.equal(founders.minimum_capacity_tb, 8);
	assert.equal(founders.amount, 1739.52);
	assert.equal(founders.amount_per_tb, 217.44);
	assert.equal(founders.founders_limit, 12);
	assert.throws(() => prepaidCatalog(JSON.stringify({ ...input, coupon: 'fixture' })), /Invalid/);
});

test('verifies, provisions, archives and restores only the approved products and prices', async () => {
	const sandbox = stripeFixture();
	const run = (action) => stripePrepaidCatalog(catalog, { ...sandbox, action });
	await assert.rejects(run('verify'), /incomplete/);
	assert.equal(sandbox.writes.length, 0);
	assert.deepEqual(await run('provision'), catalog.listing);
	assert.deepEqual(sandbox.writes, [
		'/products',
		'/products',
		'/prices',
		'/prices',
		'/prices',
		'/prices'
	]);
	assert.deepEqual(await run('verify'), catalog.listing);
	assert.deepEqual(await run('provision'), catalog.listing);
	assert.equal(sandbox.writes.length, 6);
	await run('archive');
	await assert.rejects(run('verify'), /incomplete/);
	assert.equal(sandbox.writes.length, 12);
	assert.deepEqual(await run('provision'), catalog.listing);
	assert.equal(sandbox.products.size, 2);
	assert.equal(sandbox.prices.size, 4);
	assert.equal(sandbox.writes.length, 18);
});

test('checks account and all existing prices before mutating Stripe', async () => {
	const sandbox = stripeFixture();
	const run = (action, account = sandbox.account) =>
		stripePrepaidCatalog(catalog, { ...sandbox, account, action });
	await assert.rejects(run('provision', 'acct_other'), /account differs/);
	assert.equal(sandbox.writes.length, 0);
	await run('provision');
	const lastPrice = [...sandbox.prices.values()].at(-1);
	lastPrice.unit_amount += 1;
	await assert.rejects(run('provision'), /price differs/);
	assert.equal(sandbox.writes.length, 6);
});
