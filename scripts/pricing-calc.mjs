import { readFileSync } from 'node:fs';
import { approvedCatalog } from '../tools/release/billing.mjs';
import {
	costPolicy,
	fixedCostForQuote,
	fixedCostReport,
	marginRows,
	validateMargins
} from '../tools/release/pricing.mjs';

const validate = process.argv[2] === '--validate';
const [catalogFile, costFile, ...extra] = process.argv.slice(validate ? 3 : 2);
if (!catalogFile || !costFile || extra.length)
	throw new Error('Usage: node scripts/pricing-calc.mjs [--validate] <catalog.json> <costs.json>');
const catalog = approvedCatalog(readFileSync(catalogFile, 'utf8'));
const costSource = JSON.parse(readFileSync(costFile, 'utf8'));
const costs = costPolicy(costSource, true);
const checkedOn = costSource.COMPARISON_PRICES_CHECKED_ON;
const competitors = costSource.COMPARISON_LIST_PRICES;
if (!validate) {
	if (typeof checkedOn !== 'string' || !/^[0-9]{4}-[0-9]{2}-[0-9]{2}$/.test(checkedOn))
		throw new Error('Set COMPARISON_PRICES_CHECKED_ON to YYYY-MM-DD.');
	if (typeof competitors !== 'string' || !competitors.trim() || /[|\r\n]/.test(competitors))
		throw new Error('Set COMPARISON_LIST_PRICES to a single line of benchmark prices.');
}
const fixed = fixedCostReport(costSource);
const dollars = (value) => `$${value.toFixed(2)}`;
console.log(`Variable margin floor: ${costs.MARGIN_FLOOR_PCT}%`);
if (fixed.fixedMonthly !== null) console.log(`Fixed cost: ${dollars(fixed.fixedMonthly)}/month`);
else console.log('fixed cost unmeasured');
if (fixed.portfolioTb !== null) console.log(`Portfolio: ${fixed.portfolioTb} TB`);
else console.log('portfolio size unmeasured');
if (costs.COST_VAR_PER_TB_MONTH_USD !== null)
	console.log(`Variable cost: $${costs.COST_VAR_PER_TB_MONTH_USD}/TB-month`);
if (costs.COST_DOWNLOAD_PER_GB_USD === null) console.log('download cost unmeasured');
if (costs.COST_WORKER_GET_PER_GB_USD === null) console.log('Worker GET cost unmeasured');
if (costs.COST_INGEST_PER_TB_USD === null) console.log('ingest cost unmeasured');
if (costs.COST_STRIPE_FEE_PCT === null || costs.COST_STRIPE_FEE_PER_PAYMENT_USD === null)
	console.log('Stripe fee unmeasured');
console.log(
	'Fixed share and break-even TB are informational. Break-even assumes the portfolio earns this quote’s variable contribution per TB-month.'
);
if (!validate) console.log('Capacity examples scale the catalog’s per-TB price.');
const comparisonHeading = validate
	? ''
	: ` Competitor list prices as of ${checkedOn} (USD/TB-month) |`;
console.log(
	`| Plan | TB | Months | Charge | Price | Variable cost | Variable margin | Floor | Fixed share | Break-even TB |${comparisonHeading}`
);
console.log(`|---|---:|---:|---|---:|---:|---:|---|---:|---:|${validate ? '' : '---|'}`);
const rows = marginRows(catalog, costs, validate ? undefined : [1, 10, 50, 100]);
for (const row of rows) {
	const missing = row.cost.missing.length > 0;
	const cost = `${missing ? 'known ' : ''}${dollars(row.cost.known)}`;
	const margin =
		missing || row.price === 0
			? 'unmeasured'
			: `${((1 - (row.cost.known * 100) / row.price) * 100).toFixed(2)}%`;
	const floor = row.below
		? missing
			? 'below on known costs'
			: 'below floor'
		: missing
			? 'unmeasured'
			: 'passes';
	const { fixedShare, breakEvenTb } = fixedCostForQuote(fixed, row);
	const share = fixedShare === null ? 'unmeasured' : dollars(fixedShare);
	const breakEven =
		breakEvenTb === null
			? 'unmeasured'
			: Number.isFinite(breakEvenTb)
				? breakEvenTb.toFixed(2)
				: 'unreachable';
	console.log(
		`| ${row.id} | ${row.size} | ${row.months} | ${row.phase} | ${dollars(row.price / 100)} | ${cost} | ${margin} | ${floor} | ${share} | ${breakEven} |${validate ? '' : ` ${competitors} |`}`
	);
}

console.log(
	`${rows.filter((row) => row.below).length}/${rows.length} rows below the floor on known costs. ${rows.filter((row) => row.cost.missing.length).length}/${rows.length} rows have unmeasured costs.`
);

if (validate) {
	try {
		validateMargins(catalog, costPolicy(costSource));
		console.log('Billing margin validation passed.');
	} catch (error) {
		console.error(error.message);
		process.exitCode = 1;
	}
}
