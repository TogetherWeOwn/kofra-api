import { readFileSync } from 'node:fs';
import { pathToFileURL } from 'node:url';
import { stripe } from '../release/stripe-provision.mjs';

const meters = ['storage', 'download'];
const outcomes = new Set([
	'summary_match',
	'quantity_mismatch',
	'boundary_usage',
	'report_missing',
	'delivery_unconfirmed'
]);

class ReadbackError extends Error {}

const id = (value, prefix) =>
	typeof value === 'string' && new RegExp(`^${prefix}[a-zA-Z0-9_]{1,100}$`, 'u').test(value);
const units = (value) => Number.isSafeInteger(value) && value >= 0;
const currency = (value) => (typeof value === 'string' && /^[a-z]{3}$/u.test(value) ? value : null);

function decimalRate(value) {
	if (typeof value !== 'string' || !/^\d{1,16}(?:\.\d{1,12})?$/u.test(value)) return null;
	const [whole, fraction = ''] = value.split('.');
	const cents = whole.replace(/^0+(?=\d)/u, '');
	const subcents = fraction.replace(/0+$/u, '');
	return subcents ? `${cents}.${subcents}` : cents;
}

function validateInput(input) {
	const { invoice, customer, subscription, prices, period, unitCents } = input ?? {};
	if (
		!id(invoice, 'in_') ||
		!id(customer, 'cus_') ||
		!id(subscription, 'sub_') ||
		!id(prices?.storage, 'price_') ||
		!id(prices?.download, 'price_') ||
		prices.storage === prices.download
	)
		throw new ReadbackError('Supply the invoice, customer, subscription and distinct prices.');
	const rates = Object.fromEntries(meters.map((meter) => [meter, decimalRate(unitCents?.[meter])]));
	if (meters.some((meter) => rates[meter] === null || rates[meter] === '0'))
		throw new ReadbackError('Supply both approved metered unit rates as decimal cents strings.');
	if (
		period?.status !== 'compared' ||
		!units(period.period_start) ||
		!units(period.period_end) ||
		period.period_start === 0 ||
		period.period_start >= period.period_end
	)
		throw new ReadbackError('Supply the reconciliation response for a closed PAYG period.');
	for (const meter of meters) {
		const report = period[meter];
		if (
			report?.meter !== meter ||
			!outcomes.has(report.outcome) ||
			(report.outcome === 'report_missing'
				? report.report_mb !== null
				: !units(report.report_mb) ||
					!units(report.stripe_inner_mb) ||
					!units(report.stripe_outer_mb))
		)
			throw new ReadbackError('The reconciliation response has invalid meter results.');
	}
	return rates;
}

function invoiceLine(lines, price, { invoice, subscription, period }) {
	const candidates = lines.filter((line) => line?.pricing?.price_details?.price === price);
	if (candidates.length !== 1) return null;
	const [line] = candidates;
	const parent = line.parent?.subscription_item_details;
	if (
		line.object !== 'line_item' ||
		line.invoice !== invoice ||
		line.pricing.type !== 'price_details' ||
		line.parent?.type !== 'subscription_item_details' ||
		parent?.subscription !== subscription ||
		parent.proration !== false ||
		line.period?.start !== period.period_start ||
		line.period?.end !== period.period_end ||
		typeof line.quantity_decimal !== 'string' ||
		!/^\d{1,16}(?:\.0{1,12})?$/u.test(line.quantity_decimal)
	)
		return null;
	const quantity = Number(line.quantity_decimal);
	if (!units(quantity) || (line.quantity != null && line.quantity !== quantity)) return null;
	return {
		quantity,
		currency: currency(line.currency),
		unitCents: decimalRate(line.pricing.unit_amount_decimal)
	};
}

export async function meterInvoiceReadback(input, live, request) {
	const rates = validateInput(input);
	const { invoice, customer, subscription, prices, period } = input;
	const path = `/invoices/${invoice}`;
	const result = await request(path, 'GET');
	if (
		result?.object !== 'invoice' ||
		result.id !== invoice ||
		result.livemode !== live ||
		result.customer !== customer ||
		result.parent?.type !== 'subscription_details' ||
		result.parent.subscription_details?.subscription !== subscription ||
		result.billing_reason !== 'subscription_cycle' ||
		!['open', 'paid', 'uncollectible'].includes(result.status) ||
		!units(result.status_transitions?.finalized_at) ||
		result.status_transitions.finalized_at < period.period_end
	)
		throw new ReadbackError('Stripe did not return the expected finalized renewal invoice.');
	const lines = await request(`${path}/lines`, 'GET', { limit: '100' });
	if (lines?.object !== 'list' || lines.has_more !== false || !Array.isArray(lines.data))
		throw new ReadbackError('Stripe did not return a complete invoice line list.');

	const results = Object.fromEntries(
		meters.map((meter) => {
			const report = period[meter];
			const line = invoiceLine(lines.data, prices[meter], input);
			const invoiceMb = line?.quantity ?? null;
			let outcome = 'line_unverified';
			if (invoiceMb !== null && report.report_mb !== null) {
				outcome = invoiceMb === report.report_mb ? 'quantity_match' : 'quantity_mismatch';
			}
			return [
				meter,
				{
					reportMb: report.report_mb,
					invoiceMb,
					summary: report.outcome,
					outcome,
					expectedUnitCents: rates[meter],
					invoiceUnitCents: line?.unitCents ?? null,
					currency: line?.currency ?? null
				}
			];
		})
	);
	const invoiceCurrency = currency(result.currency);
	const matches = meters.every((meter) => {
		const report = period[meter];
		return (
			results[meter].outcome === 'quantity_match' &&
			results[meter].currency === 'usd' &&
			results[meter].invoiceUnitCents === rates[meter] &&
			report.outcome === 'summary_match' &&
			report.stripe_inner_mb === report.report_mb &&
			report.stripe_outer_mb === report.report_mb &&
			report.delivery_accepted_before_close === true &&
			report.event_in_period === true
		);
	});
	return {
		status: matches && invoiceCurrency === 'usd' ? 'invoice_match' : 'review_required',
		invoiceStatus: result.status,
		invoiceCurrency,
		periodStart: period.period_start,
		periodEnd: period.period_end,
		...results
	};
}

if (process.argv[1] && pathToFileURL(process.argv[1]).href === import.meta.url) {
	try {
		const [mode, ...extra] = process.argv.slice(2);
		if (extra.length || !['test', 'live'].includes(mode))
			throw new ReadbackError('Use meter-invoice-readback.mjs test|live with JSON on stdin.');
		const key = process.env.STRIPE_INVOICE_READ_KEY;
		if (!new RegExp(`^rk_${mode}_[A-Za-z0-9]{10,100}$`, 'u').test(key ?? ''))
			throw new ReadbackError('Set a restricted Stripe invoice read key for the requested mode.');
		const input = JSON.parse(readFileSync(0, 'utf8'));
		const result = await meterInvoiceReadback(input, mode === 'live', stripe(key));
		console.log(JSON.stringify(result, null, 2));
		if (result.status !== 'invoice_match') process.exitCode = 2;
	} catch (error) {
		console.error(error instanceof ReadbackError ? error.message : 'Invoice readback failed.');
		process.exitCode = 1;
	}
}
