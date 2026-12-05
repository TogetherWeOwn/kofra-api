import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import test from 'node:test';
import { meterInvoiceReadback } from '../tools/observability/meter-invoice-readback.mjs';

function fixture() {
	const start = 1_767_225_600;
	const end = start + 31 * 86_400;
	const report = (meter, mb) => ({
		meter,
		outcome: 'summary_match',
		report_mb: mb,
		stripe_inner_mb: mb,
		stripe_outer_mb: mb,
		delivery_accepted_before_close: true,
		event_in_period: true
	});
	const input = {
		invoice: 'in_example',
		customer: 'cus_example',
		subscription: 'sub_example',
		prices: { storage: 'price_storage', download: 'price_download' },
		unitCents: { storage: '0.000725', download: '0.0012' },
		period: {
			status: 'compared',
			period_start: start,
			period_end: end,
			storage: report('storage', 450),
			download: report('download', 0)
		}
	};
	const invoice = {
		object: 'invoice',
		id: input.invoice,
		customer: input.customer,
		livemode: false,
		status: 'paid',
		currency: 'usd',
		billing_reason: 'subscription_cycle',
		status_transitions: { finalized_at: end },
		parent: {
			type: 'subscription_details',
			subscription_details: { subscription: input.subscription }
		}
	};
	const line = (price, quantity, unitAmount) => ({
		object: 'line_item',
		invoice: input.invoice,
		currency: 'usd',
		pricing: { type: 'price_details', price_details: { price }, unit_amount_decimal: unitAmount },
		parent: {
			type: 'subscription_item_details',
			subscription_item_details: { subscription: input.subscription, proration: false }
		},
		period: { start, end },
		quantity,
		quantity_decimal: `${quantity}.000`
	});
	const lines = {
		object: 'list',
		has_more: false,
		data: [
			line(input.prices.storage, 450, '0.000725000000'),
			line(input.prices.download, 0, '0.0012'),
			line('price_other', 1, '500')
		]
	};
	const calls = [];
	const run = () =>
		meterInvoiceReadback(input, false, async (...args) => {
			calls.push(args);
			return args[0].endsWith('/lines') ? lines : invoice;
		});
	return { input, invoice, lines, calls, run };
}

test('reads one invoice and a bounded line list, and reports quantities without IDs', async () => {
	const { run, calls, input } = fixture();
	assert.deepEqual(await run(), {
		status: 'invoice_match',
		invoiceStatus: 'paid',
		invoiceCurrency: 'usd',
		periodStart: input.period.period_start,
		periodEnd: input.period.period_end,
		storage: {
			reportMb: 450,
			invoiceMb: 450,
			summary: 'summary_match',
			outcome: 'quantity_match',
			expectedUnitCents: '0.000725',
			invoiceUnitCents: '0.000725',
			currency: 'usd'
		},
		download: {
			reportMb: 0,
			invoiceMb: 0,
			summary: 'summary_match',
			outcome: 'quantity_match',
			expectedUnitCents: '0.0012',
			invoiceUnitCents: '0.0012',
			currency: 'usd'
		}
	});
	assert.deepEqual(calls, [
		['/invoices/in_example', 'GET'],
		['/invoices/in_example/lines', 'GET', { limit: '100' }]
	]);
});

test('rejects rate drift even for a fully reconciled zero-usage line', async () => {
	const { lines, run } = fixture();
	lines.data[1].pricing.unit_amount_decimal = '0.001200000001';
	const result = await run();
	assert.equal(result.status, 'review_required');
	assert.equal(result.download.outcome, 'quantity_match');
	assert.equal(result.download.expectedUnitCents, '0.0012');
	assert.equal(result.download.invoiceUnitCents, '0.001200000001');
});

test('keeps missing rates and unexpected currencies inconclusive', async () => {
	for (const value of [undefined, '1e-4', 0.000725]) {
		const { lines, run } = fixture();
		lines.data[0].pricing.unit_amount_decimal = value;
		const result = await run();
		assert.equal(result.status, 'review_required');
		assert.equal(result.storage.invoiceUnitCents, null);
	}
	const lineMismatch = fixture();
	lineMismatch.lines.data[0].currency = 'eur';
	const lineResult = await lineMismatch.run();
	assert.equal(lineResult.storage.currency, 'eur');
	assert.equal(lineResult.status, 'review_required');

	const invoiceMismatch = fixture();
	invoiceMismatch.invoice.currency = 'eur';
	const invoiceResult = await invoiceMismatch.run();
	assert.equal(invoiceResult.invoiceCurrency, 'eur');
	assert.equal(invoiceResult.status, 'review_required');
});

test('detects lower invoiced usage even when Stripe aggregated all reported usage', async () => {
	const { lines, run } = fixture();
	lines.data[0].quantity = 0;
	lines.data[0].quantity_decimal = '0';
	const result = await run();
	assert.equal(result.status, 'review_required');
	assert.equal(result.storage.outcome, 'quantity_mismatch');
	assert.equal(result.storage.invoiceMb, 0);
});

test('matching invoice quantities still require confirmed meter delivery', async () => {
	const { input, run } = fixture();
	input.period.storage.outcome = 'delivery_unconfirmed';
	input.period.storage.delivery_accepted_before_close = false;
	const result = await run();
	assert.equal(result.status, 'review_required');
	assert.equal(result.storage.outcome, 'quantity_match');
});

test('compares finalized uncollectible invoices and reports collection status', async () => {
	const { invoice, run } = fixture();
	invoice.status = 'uncollectible';
	const result = await run();
	assert.equal(result.status, 'invoice_match');
	assert.equal(result.invoiceStatus, 'uncollectible');
});

test('refuses partial, wrong-mode, wrong-customer and unfinalized invoice evidence', async () => {
	for (const patch of [
		{ status: 'draft' },
		{ status: 'void' },
		{ billing_reason: 'subscription_update' },
		{ customer: 'cus_other' },
		{
			parent: { type: 'subscription_details', subscription_details: { subscription: 'sub_other' } }
		},
		{ livemode: true },
		{ status_transitions: { finalized_at: null } }
	]) {
		const { invoice, run, calls } = fixture();
		Object.assign(invoice, patch);
		await assert.rejects(run, /expected finalized renewal invoice/u);
		assert.equal(calls.length, 1);
	}
	const { lines, run } = fixture();
	lines.has_more = true;
	await assert.rejects(run, /complete invoice line list/u);
});

test('keeps missing zero, split periods, prorations and fractional quantities inconclusive', async () => {
	for (const alter of [
		(lines) => lines.splice(1, 1),
		(lines) => lines.push(lines[1]),
		(lines) => lines[1].period.end--,
		(lines) => (lines[1].parent.subscription_item_details.proration = true),
		(lines) => (lines[1].invoice = 'in_other'),
		(lines) => (lines[1].quantity_decimal = '0.1'),
		(lines) => (lines[1].quantity = 1)
	]) {
		const { lines, run } = fixture();
		alter(lines.data);
		const result = await run();
		assert.equal(result.status, 'review_required');
		assert.equal(result.download.outcome, 'line_unverified');
		assert.equal(result.download.invoiceMb, null);
	}
});

test('a missing report stays inconclusive even when the invoice line has zero quantity', async () => {
	const { input, run } = fixture();
	input.period.download = { meter: 'download', outcome: 'report_missing', report_mb: null };
	const result = await run();
	assert.equal(result.status, 'review_required');
	assert.equal(result.download.invoiceMb, 0);
	assert.equal(result.download.reportMb, null);
});

test('performs no Stripe requests before the period comparison is complete', async () => {
	const { input, run, calls } = fixture();
	input.period = { status: 'waiting_for_summary' };
	await assert.rejects(run, /closed PAYG period/u);
	assert.deepEqual(calls, []);
});

test('requires both positive decimal rates before requesting Stripe data', async () => {
	for (const rate of [undefined, 0.0012, '0.00', '1e-4', '0.0000000000001']) {
		const { input, run, calls } = fixture();
		input.unitCents.download = rate;
		await assert.rejects(run, /approved metered unit rates/u);
		assert.deepEqual(calls, []);
	}
});

test('the CLI rejects a missing key without printing private input', () => {
	const child = spawnSync(
		process.execPath,
		['tools/observability/meter-invoice-readback.mjs', 'test'],
		{
			env: {},
			input: JSON.stringify(fixture().input),
			encoding: 'utf8'
		}
	);
	assert.equal(child.status, 1);
	assert.equal(child.stdout, '');
	assert.equal(child.stderr, 'Set a restricted Stripe invoice read key for the requested mode.\n');
});
