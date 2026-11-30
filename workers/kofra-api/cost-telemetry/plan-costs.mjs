import scenarios from './plan-scenarios.json' with { type: 'json' };

export function projectPlans({ logicalTbMonths, atRestUsd, downloadedGb, storageActivityUsd }) {
	const atRestCosts = Object.values(atRestUsd);
	const atRestUsdPerTbMonth =
		logicalTbMonths && atRestCosts.every((cost) => cost !== null)
			? atRestCosts.reduce((sum, cost) => sum + cost, 0) / logicalTbMonths
			: null;
	const downloadAllocatedUsdPerGb =
		downloadedGb && storageActivityUsd !== null ? storageActivityUsd / downloadedGb : null;
	const { targetMarginFraction } = scenarios;

	return {
		targetMarginFraction,
		atRestUsdPerTbMonth,
		downloadAllocatedUsdPerGb,
		plans: scenarios.plans.map((plan) => {
			const atRestMonthlyUsd =
				atRestUsdPerTbMonth === null ? null : atRestUsdPerTbMonth * plan.storedTb;
			const downloadMonthlyUsd =
				downloadAllocatedUsdPerGb === null ? null : downloadAllocatedUsdPerGb * plan.downloadGb;
			const monthlyCostUsd =
				atRestMonthlyUsd === null || downloadMonthlyUsd === null
					? null
					: atRestMonthlyUsd + downloadMonthlyUsd;
			const modeledMarginFraction =
				monthlyCostUsd === null || plan.monthlyRevenueUsd === 0
					? null
					: 1 - monthlyCostUsd / plan.monthlyRevenueUsd;
			return {
				...plan,
				atRestUsdPerTbMonth,
				downloadAllocatedUsdPerGb,
				atRestMonthlyUsd,
				downloadMonthlyUsd,
				monthlyCostUsd,
				modeledMarginFraction,
				meetsTargetInModel:
					modeledMarginFraction === null ? null : modeledMarginFraction >= targetMarginFraction
			};
		})
	};
}
