import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import { mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { test } from 'node:test';
import { fileURLToPath } from 'node:url';
import {
	provision,
	provisioningPlan,
	webhookEndpoint
} from '../tools/release/stripe-provision.mjs';

const catalog = {
	DOWNLOAD_MULTIPLE: 2,
	PRICE_EXTRA_PER_GB: 0.013,
	PLANS: [
		{
			id: 'payg',
			label: 'PAYG',
			monthly_cents: 825,
			minimum_monthly_cents: 100,
			terms: [{ months: 1 }]
		},
		...[650, 625, 580].map((rate, index) => ({
			id: `block_${index + 1}y`,
			label: `Test ${index + 1}-year block`,
			monthly_cents: 10 * rate,
			capacity_tb: 10,
			terms: [{ months: 12 * (index + 1) }]
		})),
		{
			id: 'founders',
			label: 'Test Founders block',
			monthly_cents: 10 * 570,
			capacity_tb: 10,
			FOUNDERS_LIMIT: 4,
			terms: [{ months: 12 }]
		}
	]
};
const env = {
	KOFRA_BILLING_CATALOG: JSON.stringify(catalog),
	STRIPE_PRODUCT_TAX_CODE: 'txcd_10000000',
	SELLER_LEGAL_NAME: 'Fixture Seller LLC'
};

test('requires a separate HTTPS origin for the Stripe webhook', () => {
	const origin = 'https://api-staging.example.com';
	const consoleConfig = { CONSOLE_ORIGIN: 'https://console.example.com' };
	assert.equal(
		webhookEndpoint({ ...consoleConfig, STRIPE_WEBHOOK_ORIGIN: origin }),
		`${origin}/webhooks/stripe`
	);
	assert.throws(() => webhookEndpoint(consoleConfig), /STRIPE_WEBHOOK_ORIGIN/);
	assert.throws(
		() => webhookEndpoint({ STRIPE_WEBHOOK_ORIGIN: `${origin}/billing` }),
		/STRIPE_WEBHOOK_ORIGIN/
	);
});

test('the seller bundle cannot override the reviewed Stripe tax code or catalog', (t) => {
	const dir = mkdtempSync(join(tmpdir(), 'kofra-stripe-plan-'));
	t.after(() => rmSync(dir, { recursive: true }));
	writeFileSync(
		join(dir, 'seller-defaults.json'),
		JSON.stringify({
			SELLER_LEGAL_NAME: env.SELLER_LEGAL_NAME,
			STRIPE_PRODUCT_TAX_CODE: 'txcd_99999999',
			KOFRA_BILLING_CATALOG: 'invalid'
		})
	);
	const cli = fileURLToPath(new URL('../tools/release/stripe-provision.mjs', import.meta.url));
	const result = spawnSync(process.execPath, [cli, '--plan'], {
		encoding: 'utf8',
		env: { ...env, KOFRA_SELLER_CONFIG_DIR: dir }
	});
	assert.equal(result.status, 0, result.stderr);
	assert.deepEqual(JSON.parse(result.stdout), provisioningPlan(env));
});

test('a system error never prints its path or detail to the public log', (t) => {
	const dir = mkdtempSync(join(tmpdir(), 'kofra-stripe-plan-'));
	t.after(() => rmSync(dir, { recursive: true }));
	const cli = fileURLToPath(new URL('../tools/release/stripe-provision.mjs', import.meta.url));
	const result = spawnSync(process.execPath, [cli, '--plan'], {
		encoding: 'utf8',
		env: { ...env, KOFRA_SELLER_CONFIG_DIR: join(dir, 'missing') }
	});
	assert.equal(result.status, 1);
	assert.equal(result.stderr, 'Stripe provisioning failed.\n');
});

test('converts configured rates into the quantities and intervals used by Checkout', () => {
	const plan = provisioningPlan(env);
	assert.equal(plan.statementDescriptor, 'FIXTURE SELLER LLC');
	assert.equal(plan.downloadMultiple, 2);
	assert.deepEqual(
		plan.prices
			.filter((spec) => spec.tax === 'exclusive')
			.map(({ interval, intervalCount, cents }) => [interval, intervalCount, cents]),
		[
			['month', 1, '0.0013'],
			['month', 1, '0.000825'],
			['year', 1, '78000'],
			['year', 2, '150000'],
			['year', 3, '208800'],
			['year', 1, '68400']
		]
	);
	assert.equal(plan.prices.length, 12);
	const withDiscount = structuredClone(catalog);
	withDiscount.PLANS[1].terms[0].first_term = {
		FIRST_TERM_DISCOUNT_PCT: 25,
		coupon_id: 'fixture_coupon'
	};
	const discounted = provisioningPlan({
		...env,
		KOFRA_BILLING_CATALOG: JSON.stringify(withDiscount)
	});
	assert.equal(
		discounted.prices.find(({ setting }) => setting === 'STRIPE_PRICE_BLOCK_1Y_12M').firstTermCents,
		58_500
	);
	assert.throws(
		() => provisioningPlan({ ...env, STRIPE_PRODUCT_TAX_CODE: '' }),
		/STRIPE_PRODUCT_TAX_CODE/
	);
	assert.throws(() => provisioningPlan({ ...env, SELLER_LEGAL_NAME: '' }), /SELLER_LEGAL_NAME/);
	for (const placeholder of ['ACME LLC', 'KOFRA INC']) {
		assert.throws(
			() => provisioningPlan({ ...env, SELLER_LEGAL_NAME: placeholder }),
			/SELLER_LEGAL_NAME/
		);
	}
});

test('reuses matched Stripe objects and requires the saved secret when Stripe omits it on readback', async () => {
	const plan = provisioningPlan(env);
	const records = new Map();
	const account = 'acct_fixture';
	const endpoint = 'https://console.example.com/webhooks/stripe';
	const signingFixture = `whsec_${'a'.repeat(16)}`;
	const make = {
		'/products': (p) => ({
			id: p.id,
			name: p.name,
			tax_code: p.tax_code,
			statement_descriptor: p.statement_descriptor,
			active: true
		}),
		'/billing/meters': (p, id) => ({
			id: `mtr_${id}`,
			status: 'active',
			event_name: p.event_name,
			default_aggregation: { formula: p['default_aggregation[formula]'] },
			customer_mapping: {
				type: p['customer_mapping[type]'],
				event_payload_key: p['customer_mapping[event_payload_key]']
			},
			value_settings: { event_payload_key: p['value_settings[event_payload_key]'] }
		}),
		'/prices': (p, id) => ({
			id: `price_${id}`,
			active: true,
			product: p.product,
			lookup_key: p.lookup_key,
			currency: p.currency,
			billing_scheme: 'per_unit',
			tax_behavior: p.tax_behavior,
			unit_amount_decimal: p.unit_amount_decimal,
			recurring: {
				interval: p['recurring[interval]'],
				interval_count: +p['recurring[interval_count]'],
				usage_type: p['recurring[usage_type]'],
				meter: p['recurring[meter]']
			}
		}),
		'/billing_portal/configurations': (p) => ({
			id: 'bpc_fixture',
			active: true,
			name: p.name,
			features: Object.fromEntries(
				[
					'invoice_history',
					'payment_method_update',
					'subscription_cancel',
					'subscription_update'
				].map((feature) => [feature, { enabled: p[`features[${feature}][enabled]`] === 'true' }])
			)
		}),
		'/webhook_endpoints': (p) => ({
			id: 'we_fixture',
			url: p.url,
			api_version: p.api_version,
			description: p.description,
			status: 'enabled',
			enabled_events: Object.entries(p)
				.filter(([key]) => key.startsWith('enabled_events'))
				.map(([, value]) => value)
		})
	};
	let writes = 0;
	const request = async (path, method, params) => {
		if (method === 'POST') {
			const rows = records.get(path) ?? [];
			const object = { ...make[path](params, rows.length + 1), livemode: false };
			rows.push(object);
			records.set(path, rows);
			writes++;
			return path === '/webhook_endpoints' ? { ...object, secret: signingFixture } : object;
		}
		if (path === '/account') return { id: account };
		if (path === `/tax_codes/${plan.taxCode}`) return { id: plan.taxCode };
		if (path.startsWith('/products/'))
			return records.get('/products')?.find(({ id }) => path.endsWith(`/${id}`)) ?? null;
		return { data: records.get(path) ?? [], has_more: false };
	};
	let receipt;
	const options = {
		request,
		account,
		endpoint,
		live: false,
		record: (value) => {
			receipt = value;
		}
	};
	await provision(plan, options);
	assert.equal(writes, 22);
	assert.equal(receipt.STRIPE_WEBHOOK_SECRET, signingFixture);
	assert.equal(receipt.STRIPE_PRICE_IDS.STRIPE_METER_DOWNLOAD, undefined);
	assert.equal(receipt.STRIPE_METER_DOWNLOAD, 'mtr_1');
	const prior = receipt;
	const hook = records.get('/webhook_endpoints')[0];
	const expected = hook.enabled_events;
	for (const event of [
		'customer.updated',
		'customer.source.deleted',
		'payment_method.detached',
		'source.canceled',
		'source.chargeable',
		'source.failed'
	]) {
		assert.ok(expected.includes(event), event);
		hook.enabled_events = expected.filter((name) => name !== event);
		await assert.rejects(provision(plan, { ...options, prior }), /Kofra webhook/);
		assert.equal(writes, 22);
	}
	hook.enabled_events = expected;
	await provision(plan, { ...options, prior });
	assert.deepEqual(receipt, prior);
	await assert.rejects(provision(plan, options), /Recover the existing signing secret/);
	assert.equal(writes, 22);
	const product = records.get('/products')[0];
	product.statement_descriptor = null;
	await assert.rejects(provision(plan, { ...options, prior }), /product statement descriptor/);
	product.statement_descriptor = plan.statementDescriptor;

	records.get('/prices')[0].unit_amount_decimal = '0.002';
	await assert.rejects(provision(plan, { ...options, prior }), /STRIPE_PRICE_DOWNLOAD_OVERAGE/);
	records.get('/billing/meters').pop();
	await assert.rejects(provision(plan, { ...options, prior }), /A Stripe object is missing/);
	assert.equal(writes, 22);
});
