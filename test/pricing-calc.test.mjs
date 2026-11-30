import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';
import { approvedCatalog, billingConfig } from '../tools/release/billing.mjs';
import { costPolicy, marginRows, validateMargins } from '../tools/release/pricing.mjs';

const catalogFile = 'test/fixtures/pricing/example-catalog.json';
const costsFile = 'test/fixtures/pricing/current-costs.json';
const rawCatalog = readFileSync(catalogFile, 'utf8');
const catalog = approvedCatalog(rawCatalog);
const costs = {
	COST_FIXED_MONTHLY_USD: 0.1,
	COST_VAR_PER_TB_MONTH_USD: 1,
	COST_INGEST_PER_TB_USD: 0.2,
	COST_DOWNLOAD_PER_GB_USD: 0.00001
};

test('rejects missing costs, a sub-50% floor, and underpriced downloads', () => {
	assert.throws(
		() => costPolicy({ ...costs, COST_DOWNLOAD_PER_GB_USD: null }),
		/Missing COST_DOWNLOAD/
	);
	assert.throws(() => costPolicy({ ...costs, MARGIN_FLOOR_PCT: 49 }), /at least 50/);
	assert.throws(
		() => validateMargins(catalog, costPolicy({ ...costs, COST_DOWNLOAD_PER_GB_USD: 0.006 })),
		/Download overage/
	);
});

test('checks Founders first-term margin separately from renewal', () => {
	const founders = { ...catalog, PLANS: [catalog.PLANS.find((plan) => plan.id === 'founders')] };
	const known = costPolicy({
		COST_FIXED_MONTHLY_USD: 16.5,
		COST_VAR_PER_TB_MONTH_USD: 0,
		COST_INGEST_PER_TB_USD: 0,
		COST_DOWNLOAD_PER_GB_USD: 0
	});
	const term = marginRows(founders, known).filter((row) => row.months === 36);
	assert.deepEqual(
		term.map((row) => [row.phase, row.price, row.below]),
		[
			['first', 116_640, true],
			['renewal', 155_520, false]
		]
	);
	assert.throws(() => validateMargins(founders, known), /first/);
	assert.doesNotThrow(() => validateMargins(catalog, costPolicy(costs)));
});

test('billing release refuses to start with unmeasured or below-floor inputs', () => {
	const env = {
		BILLING_ENABLED: 'true',
		STORAGE_SERVICE: 'fixture',
		KOFRA_BILLING_CATALOG: rawCatalog,
		SELLER_LEGAL_NAME: 'Test Seller',
		SELLER_ADDRESS: 'Test Address',
		SUPPORT_EMAIL: `operator${'@'}example.com`,
		BACKUP_PURGE_DAYS: '30',
		...costs
	};
	assert.throws(
		() => billingConfig('staging', { ...env, COST_INGEST_PER_TB_USD: '' }),
		/Missing COST_INGEST/
	);
	assert.throws(
		() => billingConfig('staging', { ...env, COST_FIXED_MONTHLY_USD: '44.41' }),
		/Billing margin cannot be met/
	);
});

test('allows large capacities and rejects decreasing discounts on longer terms', () => {
	const plan = { ...catalog.PLANS.find((plan) => plan.id === 'capacity'), capacity_tb: 200_000 };
	assert.doesNotThrow(() => approvedCatalog(JSON.stringify({ ...catalog, PLANS: [plan] })));
	const terms = [
		{ months: 12, TERM_DISCOUNT_PCT: 20 },
		{ months: 24, TERM_DISCOUNT_PCT: 10 }
	];
	assert.throws(
		() => approvedCatalog(JSON.stringify({ ...catalog, PLANS: [{ ...plan, terms }] })),
		/Longer terms require a larger discount/
	);
});

test('calculator reports current lower bounds and missing costs at all four capacities', () => {
	const output = execFileSync(
		process.execPath,
		['scripts/pricing-calc.mjs', catalogFile, costsFile],
		{
			encoding: 'utf8'
		}
	);
	assert.match(output, /Fixed cost: \$44\.41\/month/);
	assert.match(output, /Variable cost: \$1\.1283\/TB-month/);
	assert.match(output, /download cost unmeasured/);
	assert.match(output, /ingest cost unmeasured/);
	assert.match(output, /list prices as of 2026-11-30/);
	assert.match(output, /iDrive e2 \$6 PAYG \/ ~\$4\.96 yearly/);
	for (const size of [1, 10, 50, 100])
		assert.ok(output.includes(`| storage | ${size} | 1 | PAYG |`));
	assert.ok(
		output.includes(
			'| storage | 1 | 1 | PAYG | $6.00 | known $45.54 | unmeasured | below on known costs |'
		)
	);
});
