import { readFileSync } from 'node:fs';
import { approvedCatalog } from '../tools/release/billing.mjs';
import { costPolicy, marginRows } from '../tools/release/pricing.mjs';

const [catalogFile, costFile, ...extra] = process.argv.slice(2);
if (!catalogFile || !costFile || extra.length)
	throw new Error('Usage: node scripts/pricing-calc.mjs <catalog.json> <costs.json>');
const catalog = approvedCatalog(readFileSync(catalogFile, 'utf8'));
const costSource = JSON.parse(readFileSync(costFile, 'utf8'));
const costs = costPolicy(costSource, true);
const checkedOn = costSource.COMPARISON_PRICES_CHECKED_ON;
if (typeof checkedOn !== 'string' || !/^[0-9]{4}-[0-9]{2}-[0-9]{2}$/.test(checkedOn))
	throw new Error('Set COMPARISON_PRICES_CHECKED_ON to YYYY-MM-DD.');

const competitors = costSource.COMPARISON_LIST_PRICES;
if (typeof competitors !== 'string' || !competitors.trim() || /[|\r\n]/.test(competitors))
	throw new Error('Set COMPARISON_LIST_PRICES to a single line of benchmark prices.');
const dollars = (value) => `$${value.toFixed(2)}`;
console.log(`Margin floor: ${costs.MARGIN_FLOOR_PCT}%`);
if (costs.COST_FIXED_MONTHLY_USD !== null)
	console.log(`Fixed cost: $${costs.COST_FIXED_MONTHLY_USD}/month`);
if (costs.COST_PORTFOLIO_TB !== null) console.log(`Portfolio: ${costs.COST_PORTFOLIO_TB} TB`);
else console.log('portfolio size unmeasured');
if (costs.COST_VAR_PER_TB_MONTH_USD !== null)
	console.log(`Variable cost: $${costs.COST_VAR_PER_TB_MONTH_USD}/TB-month`);
if (costs.COST_DOWNLOAD_PER_GB_USD === null) console.log('download cost unmeasured');
if (costs.COST_WORKER_GET_PER_GB_USD === null) console.log('Worker GET cost unmeasured');
if (costs.COST_INGEST_PER_TB_USD === null) console.log('ingest cost unmeasured');
console.log(
	'Each row bears its TB share of the fixed monthly cost across the portfolio, up to the whole cost. Capacity examples scale the catalog’s per-TB price.'
);
console.log(
	`| Plan | TB | Months | Charge | Price | Cost | Margin | Floor | Competitor list prices as of ${checkedOn} (USD/TB-month) |`
);
console.log('|---|---:|---:|---|---:|---:|---:|---|---|');
const rows = marginRows(catalog, costs, [1, 10, 50, 100]);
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
	console.log(
		`| ${row.id} | ${row.size} | ${row.months} | ${row.phase} | ${dollars(row.price / 100)} | ${cost} | ${margin} | ${floor} | ${competitors} |`
	);
}

console.log(
	`${rows.filter((row) => row.below).length}/${rows.length} rows below the floor on known costs. ${rows.filter((row) => row.cost.missing.length).length}/${rows.length} rows have unmeasured costs.`
);
