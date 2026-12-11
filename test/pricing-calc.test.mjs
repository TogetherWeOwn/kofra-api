import assert from 'node:assert/strict';
import { execFileSync, spawnSync } from 'node:child_process';
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { test } from 'node:test';
import { approvedCatalog, billingConfig } from '../tools/release/billing.mjs';
import { costPolicy, marginRows, validateMargins } from '../tools/release/pricing.mjs';

const catalogFile = 'test/fixtures/pricing/example-catalog.json';
const costsFile = 'test/fixtures/pricing/example-costs.json';
const rawCatalog = readFileSync(catalogFile, 'utf8');
const catalog = approvedCatalog(rawCatalog);
const costs = {
	COST_VAR_PER_TB_MONTH_USD: 1,
	COST_INGEST_PER_TB_USD: 0.2,
	COST_DOWNLOAD_PER_GB_USD: 0.00001,
	COST_WORKER_GET_PER_GB_USD: 0,
	COST_STRIPE_FEE_PCT: 0,
	COST_STRIPE_FEE_PER_PAYMENT_USD: 0
};

test('rejects missing costs, a sub-50% floor, and underpriced downloads', () => {
	assert.throws(
		() => costPolicy({ ...costs, COST_DOWNLOAD_PER_GB_USD: null }),
		/Missing COST_DOWNLOAD/
	);
	assert.throws(() => costPolicy({ ...costs, MARGIN_FLOOR_PCT: 49 }), /at least 50/);
	assert.throws(() => costPolicy({ ...costs, COST_STRIPE_FEE_PCT: 101 }), /Invalid COST_STRIPE/);
	assert.throws(
		() => validateMargins(catalog, costPolicy({ ...costs, COST_DOWNLOAD_PER_GB_USD: 0.006 })),
		/Download overage/
	);
});

test('checks Founders first-term margin separately from renewal', () => {
	const founders = { ...catalog, PLANS: [catalog.PLANS.find((plan) => plan.id === 'founders')] };
	const known = costPolicy({
		...costs,
		COST_VAR_PER_TB_MONTH_USD: 1.65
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

test('validator reports finance inputs and keeps them outside the gate', (t) => {
	const dir = mkdtempSync(join(tmpdir(), 'pricing-calc-'));
	t.after(() => rmSync(dir, { recursive: true }));
	const source = join(dir, 'costs.json');
	const run = (inputs) => {
		writeFileSync(source, JSON.stringify(inputs));
		return spawnSync(
			process.execPath,
			['scripts/pricing-calc.mjs', '--validate', catalogFile, source],
			{
				encoding: 'utf8'
			}
		);
	};
	const report = run({ ...costs, COST_FIXED_MONTHLY_USD: 120, COST_PORTFOLIO_TB: 8 });
	assert.equal(report.status, 0, report.stderr);
	assert.match(report.stdout, /Fixed cost: \$120\.00\/month/);
	assert.match(report.stdout, /Portfolio: 8 TB/);
	assert.match(report.stdout, /Fixed share \| Break-even TB/);
	assert.match(
		report.stdout,
		/\| capacity \| 10 \| 12 \| first \| \$720\.00 \| \$125\.60 \| 82\.56% \| passes \| \$1440\.00 \| 24\.23 \|/
	);
	assert.match(report.stdout, /Billing margin validation passed/);

	const unknown = run({ ...costs, COST_FIXED_MONTHLY_USD: 'unavailable', COST_PORTFOLIO_TB: 0 });
	assert.equal(unknown.status, 0, unknown.stderr);
	assert.match(unknown.stdout, /fixed cost unmeasured\nportfolio size unmeasured/);

	const below = run({ ...costs, COST_STRIPE_FEE_PER_PAYMENT_USD: 0.31 });
	assert.equal(below.status, 1);
	assert.match(below.stderr, /Billing margin cannot be met for storage, 1 month/);
});

test('rejects a plan below the variable floor even with no fixed cost', () => {
	const variable = {
		...costs,
		COST_VAR_PER_TB_MONTH_USD: 3.5
	};
	for (const id of ['storage', 'capacity'])
		assert.throws(
			() =>
				validateMargins(
					{ ...catalog, PLANS: catalog.PLANS.filter((plan) => plan.id === id) },
					costPolicy(variable)
				),
			new RegExp(`Billing margin cannot be met for ${id}`)
		);
});

test('keeps the overage floor and counts the Worker GET cost in it', () => {
	const overageOnly = { ...catalog, PLANS: [] };
	const download = {
		...costs,
		COST_DOWNLOAD_PER_GB_USD: 0.004,
		COST_STRIPE_FEE_PCT: 5,
		COST_STRIPE_FEE_PER_PAYMENT_USD: 1
	};
	assert.doesNotThrow(() =>
		validateMargins(overageOnly, costPolicy({ ...download, COST_WORKER_GET_PER_GB_USD: 0.001 }))
	);
	assert.throws(
		() =>
			validateMargins(overageOnly, costPolicy({ ...download, COST_WORKER_GET_PER_GB_USD: 0.002 })),
		/Download overage/
	);
});

test('agrees with the Worker gate at the exact PAYG floor', () => {
	const payg = {
		...catalog,
		PLANS: [{ ...catalog.PLANS.find((plan) => plan.id === 'storage'), minimum_monthly_cents: 100 }]
	};
	const floor = {
		...costs,
		COST_VAR_PER_TB_MONTH_USD: 2.25,
		COST_INGEST_PER_TB_USD: 0.75,
		COST_DOWNLOAD_PER_GB_USD: 0
	};
	assert.doesNotThrow(() => validateMargins(payg, costPolicy(floor)));
	assert.throws(
		() => validateMargins(payg, costPolicy({ ...floor, COST_STRIPE_FEE_PCT: 0.01 })),
		/Billing margin cannot be met for storage/
	);
	const summed = {
		...payg,
		PLANS: [{ ...payg.PLANS[0], minimum_monthly_cents: 130 }]
	};
	assert.throws(
		() =>
			validateMargins(
				summed,
				costPolicy({ ...floor, COST_VAR_PER_TB_MONTH_USD: 2.5, COST_INGEST_PER_TB_USD: 0.5 })
			),
		/Billing margin cannot be met for storage/
	);
});

test('charges the Worker GET cost on included downloads', () => {
	const capacity = { ...catalog, PLANS: catalog.PLANS.filter((plan) => plan.id === 'capacity') };
	const served = costs;
	assert.doesNotThrow(() => validateMargins(capacity, costPolicy(served)));
	assert.throws(
		() => validateMargins(capacity, costPolicy({ ...served, COST_WORKER_GET_PER_GB_USD: 0.0015 })),
		/Billing margin cannot be met for capacity/
	);
});

test('billing release refuses to start with unmeasured or below-floor inputs', () => {
	const env = {
		BILLING_ENABLED: 'true',
		STORAGE_SERVICE: 'fixture',
		KOFRA_BILLING_CATALOG: rawCatalog,
		SELLER_LEGAL_NAME: 'Test Seller',
		SELLER_ADDRESS: 'Test Address',
		SELLER_JURISDICTION: 'Fixture Jurisdiction',
		SUPPORT_EMAIL: `operator${'@'}example.com`,
		BACKUP_PURGE_DAYS: '30',
		...costs
	};
	assert.throws(
		() => billingConfig('staging', { ...env, COST_INGEST_PER_TB_USD: '' }),
		/Missing COST_INGEST/
	);
	assert.throws(
		() => billingConfig('staging', { ...env, COST_STRIPE_FEE_PER_PAYMENT_USD: '' }),
		/Missing COST_STRIPE_FEE_PER_PAYMENT_USD/
	);
	assert.throws(
		() => billingConfig('staging', { ...env, COST_STRIPE_FEE_PER_PAYMENT_USD: '0.31' }),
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

test('calculator reports known cost lower bounds and missing costs at all four capacities', () => {
	const output = execFileSync(
		process.execPath,
		['scripts/pricing-calc.mjs', catalogFile, costsFile],
		{
			encoding: 'utf8'
		}
	);
	assert.match(output, /Fixed cost: \$20\.00\/month/);
	assert.match(output, /Portfolio: 40 TB/);
	assert.match(output, /Worker GET cost unmeasured/);
	assert.match(output, /Variable cost: \$1\.25\/TB-month/);
	assert.match(output, /download cost unmeasured/);
	assert.match(output, /ingest cost unmeasured/);
	assert.match(output, /list prices as of 2026-11-30/);
	assert.match(output, /B2 \$6\.95/);
	for (const size of [1, 10, 50, 100])
		assert.ok(output.includes(`| storage | ${size} | 1 | PAYG |`));
	assert.ok(
		output.includes(
			'| storage | 1 | 1 | PAYG | $6.00 | known $1.25 | unmeasured | unmeasured | $0.50 | unmeasured |'
		)
	);
});
