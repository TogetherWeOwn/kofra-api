export const COST_SETTINGS = [
	'COST_FIXED_MONTHLY_USD',
	'COST_PORTFOLIO_TB',
	'COST_VAR_PER_TB_MONTH_USD',
	'COST_INGEST_PER_TB_USD',
	'COST_DOWNLOAD_PER_GB_USD',
	'COST_WORKER_GET_PER_GB_USD'
];

export function discountBps(percent) {
	const exact = percent * 100;
	const bps = Math.round(exact);
	if (
		typeof percent !== 'number' ||
		!(percent >= 0 && percent < 100) ||
		Math.abs(exact - bps) > 1e-8
	)
		throw new Error('Discounts must be percentages below 100 with at most two decimal places.');
	return bps;
}

const discount = (cents, bps) => Math.round((cents * (10_000 - bps)) / 10_000);

export function termPrices(plan, term, monthlyCents = plan.monthly_cents) {
	const termPrice = discount(monthlyCents * term.months, discountBps(term.TERM_DISCOUNT_PCT ?? 0));
	const renewal = discount(termPrice, discountBps(plan.FOUNDERS_DISCOUNT_PCT ?? 0));
	const first = discount(renewal, discountBps(term.first_term?.FIRST_TERM_DISCOUNT_PCT ?? 0));
	return { renewal, first, termPrice };
}

export function costPolicy(source, partial = false) {
	const numeric = (key) => {
		const raw = source[key];
		if (raw === undefined || raw === null || raw === '') {
			if (partial) return null;
			throw new Error(`Missing ${key}.`);
		}
		const value =
			typeof raw === 'number'
				? raw
				: typeof raw === 'string' && /^[0-9]+(?:[.][0-9]+)?$/.test(raw)
					? Number(raw)
					: NaN;
		if (!Number.isFinite(value) || value < 0 || value > 1_000_000_000)
			throw new Error(`Invalid ${key}.`);
		return value;
	};
	const floor =
		source.MARGIN_FLOOR_PCT === undefined || source.MARGIN_FLOOR_PCT === ''
			? 50
			: numeric('MARGIN_FLOOR_PCT');
	if (!(floor >= 50 && floor < 100))
		throw new Error('MARGIN_FLOOR_PCT must be at least 50 and below 100.');
	const costs = Object.fromEntries([
		['MARGIN_FLOOR_PCT', floor],
		...COST_SETTINGS.map((key) => [key, numeric(key)])
	]);
	if (costs.COST_PORTFOLIO_TB === 0) throw new Error('Invalid COST_PORTFOLIO_TB.');
	return costs;
}

// A quote bears the fixed monthly cost in proportion to its share of the portfolio's
// stored TB, and never more than the whole fixed cost.
const fixedShare = (costs, size) =>
	costs.COST_PORTFOLIO_TB === null
		? 0
		: (costs.COST_FIXED_MONTHLY_USD ?? 0) * Math.min(size / costs.COST_PORTFOLIO_TB, 1);

const downloadPerGb = (costs) =>
	(costs.COST_DOWNLOAD_PER_GB_USD ?? 0) + (costs.COST_WORKER_GET_PER_GB_USD ?? 0);

// The Worker gate evaluates these sums in the same order, so both agree at the floor.
export function quoteCost(costs, downloadMultiple, size, months, ingest) {
	const known =
		(fixedShare(costs, size) +
			size *
				((costs.COST_VAR_PER_TB_MONTH_USD ?? 0) + 1000 * downloadMultiple * downloadPerGb(costs))) *
			months +
		(ingest ? size * (costs.COST_INGEST_PER_TB_USD ?? 0) : 0);
	const missing = COST_SETTINGS.filter(
		(key) => costs[key] === null && (key !== 'COST_INGEST_PER_TB_USD' || ingest)
	);
	return { known, missing };
}

export function marginRows(catalog, costs, sizes) {
	const rows = [];
	for (const plan of catalog.PLANS) {
		const metered = plan.capacity_tb === undefined;
		const modeledSizes = sizes ?? [
			metered ? plan.minimum_monthly_cents / plan.monthly_cents : plan.capacity_tb
		];
		for (const term of plan.terms) {
			for (const size of modeledSizes) {
				const prices = metered
					? {
							first: sizes
								? Math.max(plan.minimum_monthly_cents, plan.monthly_cents * size)
								: plan.minimum_monthly_cents
						}
					: termPrices(
							plan,
							term,
							sizes ? (plan.monthly_cents * size) / plan.capacity_tb : plan.monthly_cents
						);
				for (const phase of metered ? ['first'] : ['first', 'renewal']) {
					const price = prices[phase];
					const cost = quoteCost(
						costs,
						catalog.DOWNLOAD_MULTIPLE,
						size,
						term.months,
						phase === 'first'
					);
					const below = cost.known * 10_000 > price * (100 - costs.MARGIN_FLOOR_PCT);
					rows.push({
						id: plan.id,
						size,
						months: term.months,
						phase: metered ? 'PAYG' : phase,
						price,
						cost,
						below
					});
				}
			}
		}
	}
	return rows;
}

export function validateMargins(catalog, costs) {
	if (downloadPerGb(costs) * 100 > catalog.PRICE_EXTRA_PER_GB * (100 - costs.MARGIN_FLOOR_PCT))
		throw new Error('Download overage does not meet the configured margin.');

	const rejected = marginRows(catalog, costs).find((row) => row.below || row.cost.missing.length);
	if (rejected)
		throw new Error(
			`Billing margin cannot be met for ${rejected.id}, ${rejected.months} month(s), ${rejected.phase}.`
		);
	// A nonnegative fixed cost means the PAYG minimum-to-unit-price crossover is
	// its worst margin. Validate the marginal rate explicitly as well.
	for (const plan of catalog.PLANS.filter((plan) => plan.capacity_tb === undefined)) {
		const { known } = quoteCost(
			{ ...costs, COST_FIXED_MONTHLY_USD: 0 },
			catalog.DOWNLOAD_MULTIPLE,
			1,
			1,
			true
		);
		if (known * 10_000 > plan.monthly_cents * (100 - costs.MARGIN_FLOOR_PCT))
			throw new Error(`Billing margin cannot be met for ${plan.id} at scale.`);
	}
}
