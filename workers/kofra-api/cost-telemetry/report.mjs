import { addUsage, datasets } from './analytics.mjs';
import {
	logicalStorageFromPortfolioSnapshot,
	managedStorageFromDailySamples,
	readContractedTbMonths,
	sumDailyStorageGbMonths
} from './storage-units.mjs';
import { r2ReadRates, readWorkerRate, storageUnitRates } from './unit-costs.mjs';
import prices from './prices.json' with { type: 'json' };

const DAY_MS = 86_400_000;

const sourceMetrics = {
	workers: ['workerRequests', 'workerCpuMs'],
	d1: ['d1RowsRead', 'd1RowsWritten'],
	d1Storage: ['d1StorageGbMonth'],
	r2Operations: [
		'r2StandardClassA',
		'r2StandardClassB',
		'r2InfrequentClassA',
		'r2InfrequentClassB',
		'r2InfrequentRetrievalGb'
	],
	r2Storage: ['r2StandardGbMonth', 'r2InfrequentGbMonth'],
	queues: ['queueOperations'],
	doRequests: ['doRequests'],
	doCompute: ['doDurationGbSeconds', 'doRowsRead', 'doRowsWritten'],
	doStorage: ['doStorageGbMonth'],
	analytics: ['analyticsPoints'],
	hyperdrive: ['hyperdriveQueries']
};

const activitySources = {
	workers: ['workers'],
	d1: ['d1'],
	r2: ['r2Operations'],
	other: ['queues', 'doRequests', 'doCompute']
};

function overage(quantity, rate) {
	const units = Math.max(0, quantity - rate.included) / rate.per;
	return (rate.rounded ? Math.ceil(units) : units) * rate.usd;
}

function daysBetween([start, end]) {
	const first = Date.parse(start);
	return Array.from({ length: (Date.parse(end) - first) / DAY_MS }, (_, i) =>
		new Date(first + i * DAY_MS).toISOString().slice(0, 10)
	);
}

function listCost(metric, quantity) {
	const rate = prices.rates[metric];
	return (quantity * rate.usd) / rate.per;
}

function coverageFor(days, rows) {
	const observedDays = new Set(rows.map(({ day }) => day));
	const missingDays = days.filter((day) => !observedDays.has(day));
	const interval = Math.max(0, ...rows.map(({ usage }) => usage.maxSampleInterval ?? 0));
	return { observedDays: observedDays.size, missingDays, maxSampleInterval: interval || null };
}

function r2Problem(source, usage) {
	if (source === 'r2Storage' && (usage.r2UnclassifiedGbMonth || usage.r2InfrequentGbMonth)) {
		return 'storage_class_or_minimum_duration';
	}
	if (source === 'r2Operations' && usage.r2UnclassifiedRequests) {
		return 'unclassified_r2_operations';
	}
	return null;
}

function costLines(days, rows, fromMonthStart) {
	const lines = {};
	const coverage = {};
	const totals = {};
	const problems = {};
	for (const source of Object.keys(datasets)) {
		const data = rows.filter(({ dataset }) => dataset === source);
		const status = coverageFor(days, data);
		coverage[source] = status;
		const account = {};
		const resources = {};
		for (const { usage } of data) {
			addUsage(account, usage.account);
			for (const [role, quantities] of Object.entries(usage.resources)) {
				addUsage((resources[role] ??= {}), quantities);
				addUsage((totals[role] ??= {}), quantities);
			}
		}

		const projectProblem = Object.values(resources)
			.map((usage) => r2Problem(source, usage))
			.find(Boolean);
		if (projectProblem) problems[source] = projectProblem;
		const accountProblem = r2Problem(source, account);
		if (accountProblem) status.marginalEstimateUnavailable = accountProblem;
		const complete =
			fromMonthStart && days.length > 0 && status.missingDays.length === 0 && !accountProblem;

		for (const metric of sourceMetrics[source]) {
			const rate = prices.rates[metric];
			const quantities = Object.fromEntries(
				Object.entries(resources).map(([role, usage]) => [role, usage[metric] ?? 0])
			);
			const project = Object.values(quantities).reduce((sum, quantity) => sum + quantity, 0);
			const accountQuantity = account[metric] ?? 0;
			const billable = rate.billed !== false;
			lines[metric] = {
				accountQuantity,
				projectQuantity: project,
				resources: quantities,
				observedListUsd: !status.observedDays ? null : billable ? listCost(metric, project) : 0,
				accountOverageUsd: !complete ? null : billable ? overage(accountQuantity, rate) : 0,
				projectMarginalUsd: !complete
					? null
					: billable
						? overage(accountQuantity, rate) - overage(accountQuantity - project, rate)
						: 0
			};
		}
	}
	return { lines, coverage, totals, problems };
}

function sumCost(lines, metrics, ready, field = 'observedListUsd') {
	const billed = metrics.filter(
		(metric) => prices.rates[metric].billed !== false && prices.rates[metric].usd > 0
	);
	return ready && billed.every((metric) => lines[metric][field] !== null)
		? billed.reduce((sum, metric) => sum + lines[metric][field], 0)
		: null;
}

const divide = (cost, units) => (cost === null || !units ? null : cost / units);

function roleListCost(lines, metrics, role) {
	return metrics.reduce(
		(sum, metric) => sum + listCost(metric, lines[metric].resources[role] ?? 0),
		0
	);
}

/**
 * @param {{
 *   month: string;
 *   bounds: [string, string];
 *   fixedPlanUsd: import('./unit-costs.mjs').ProratedFixedPlanUsd;
 *   monthly: boolean;
 *   scope: Record<string, any>;
 *   rows: Array<{ day: string; dataset: string; usage: string }>;
 *   coverage: Array<{ day: string; complete: number; stored_bytes: number }>;
 *   workspace: string | null;
 *   samples: Array<{ day: string; stored_bytes: number }>;
 * }} input
 */
export function buildReport({
	month,
	bounds,
	fixedPlanUsd,
	monthly,
	scope,
	rows,
	coverage,
	workspace,
	samples
}) {
	const days = daysBetween(bounds);
	const parsedRows = rows.map((row) => ({ ...row, usage: JSON.parse(row.usage) }));
	const downloadRows = parsedRows.filter(({ dataset }) => dataset === 'downloads');
	const streamedRows = parsedRows.filter(({ dataset }) => dataset === 'streamedDownloads');
	const {
		lines,
		coverage: analyticsCoverage,
		totals,
		problems
	} = costLines(days, parsedRows, monthly && bounds[0] === month + '-01');
	analyticsCoverage.downloads = coverageFor(days, downloadRows);
	analyticsCoverage.streamedDownloads = coverageFor(days, streamedRows);
	const ready = (...sources) =>
		days.length > 0 &&
		sources.every((key) => analyticsCoverage[key].missingDays.length === 0 && !problems[key]);
	const r2Metrics = sourceMetrics.r2Storage;
	const storageSources = ['r2Storage', 'd1Storage', 'doStorage'];
	const storageMetrics = storageSources.flatMap((source) => sourceMetrics[source]);
	const allActivitySources = Object.values(activitySources).flat();
	const r2Usd = sumCost(lines, r2Metrics, ready('r2Storage'));
	const storageUsd = sumCost(lines, storageMetrics, ready(...storageSources));
	const marginalStorageUsd = sumCost(
		lines,
		storageMetrics,
		ready(...storageSources),
		'projectMarginalUsd'
	);
	const marginalActivityUsd = sumCost(
		lines,
		allActivitySources.flatMap((source) => sourceMetrics[source]),
		ready(...allActivitySources),
		'projectMarginalUsd'
	);
	const activityBySource = Object.fromEntries(
		Object.entries(activitySources).map(([source, inputs]) => [
			source,
			sumCost(
				lines,
				inputs.flatMap((dataset) => sourceMetrics[dataset]),
				ready(...inputs)
			)
		])
	);
	const activityCosts = Object.values(activityBySource);
	const activityUsd = activityCosts.includes(null)
		? null
		: activityCosts.reduce((total, cost) => total + cost, 0);
	const workersCovered = ready('workers');
	const managementCosts = {
		apiWorker: workersCovered ? roleListCost(lines, sourceMetrics.workers, 'api') : null,
		consoleWorker: workersCovered ? roleListCost(lines, sourceMetrics.workers, 'console') : null,
		d1Activity: activityBySource.d1,
		d1Storage: sumCost(lines, sourceMetrics.d1Storage, ready('d1Storage'))
	};
	const managementComponents = Object.values(managementCosts);
	const apiCron = totals.api?.cronInvocations ?? 0;
	const apiCronCpuMs = totals.api?.cronCpuMs ?? 0;
	const physicalGbMonths = r2Metrics.reduce(
		(sum, metric) => sum + lines[metric].projectQuantity,
		0
	);
	const fetchInvocations = totals.storage?.fetchInvocations ?? 0;
	const millionFetches = ready('workers') ? fetchInvocations / 1e6 : null;
	const missingWorkspaceDays = days.filter(
		(day) => !coverage.some((row) => row.day === day && row.complete === 1)
	);
	const managedStorage = managedStorageFromDailySamples(coverage);
	const managedGbMonths = managedStorage.gbMonths;
	const logicalCoverage = days.length > 0 && missingWorkspaceDays.length === 0;
	const canAllocate =
		logicalCoverage && scope.managedStorageCoversScope === true && managedGbMonths > 0;
	const workspaceGbMonths = sumDailyStorageGbMonths(samples);
	const {
		workersBase: workersBaseUsd,
		planetScale: planetScaleUsd,
		storageBackend: storageBackendUsd
	} = fixedPlanUsd;
	const portfolio = scope.portfolioStorage;
	const inPeriod =
		portfolio && portfolio.observedOn >= bounds[0] && portfolio.observedOn < bounds[1];
	const logicalStorage = canAllocate
		? managedStorage
		: inPeriod
			? logicalStorageFromPortfolioSnapshot(portfolio.storedTb, days.length)
			: null;
	const logicalTbMonths = readContractedTbMonths(logicalStorage);
	const downloadSamplePoints = downloadRows.reduce((sum, row) => sum + row.usage.rowCount, 0);
	const downloadedGb = ready('downloads')
		? downloadRows.reduce((sum, row) => sum + row.usage.downloadResponseBytes, 0) / 1e9
		: null;
	const streamedObjectGb = ready('streamedDownloads')
		? streamedRows.reduce((sum, row) => sum + row.usage.streamedObjectBytes, 0) / 1e9
		: null;
	const variableStorageUsd = {
		hotCache: ready('r2Storage') ? roleListCost(lines, r2Metrics, 'cache') : null,
		safety: ready('r2Storage') ? roleListCost(lines, r2Metrics, 'safety') : null
	};
	const readSample = scope.downloadReadSample;
	const readDayInPeriod =
		readSample && readSample.observedOn >= bounds[0] && readSample.observedOn < bounds[1];
	const r2ReadUsage = {};
	addUsage(r2ReadUsage, totals.cache ?? {});
	addUsage(r2ReadUsage, totals.safety ?? {});
	const r2ReadCoverage =
		ready('r2Operations') &&
		parsedRows
			.filter(({ dataset }) => dataset === 'r2Operations')
			.every(({ usage }) => usage.getObjectVolumesIncluded === true);
	const { r2BucketGetUsdPerStreamedGb, ...readRates } = r2ReadRates(
		r2ReadUsage,
		r2ReadCoverage,
		streamedObjectGb
	);
	const infrastructureListUsd =
		storageUsd === null || activityUsd === null
			? null
			: storageUsd + activityUsd + workersBaseUsd + planetScaleUsd;
	const infrastructureMarginalUsd =
		marginalStorageUsd === null || marginalActivityUsd === null
			? null
			: marginalStorageUsd + marginalActivityUsd + workersBaseUsd + planetScaleUsd;

	return {
		month,
		from: bounds[0],
		until: bounds[1],
		priceAsOf: prices.asOf,
		currency: prices.currency,
		analyticsCoverage,
		problems,
		lines,
		invocations: {
			apiCron,
			apiCronCpuMs,
			storageCron: totals.storage?.cronInvocations ?? 0,
			storageCronCpuMs: totals.storage?.cronCpuMs ?? 0,
			storageFetch: fetchInvocations
		},
		listUsd: {
			storage: storageUsd,
			activity: activityUsd,
			workersBase: workersBaseUsd,
			planetScale: planetScaleUsd,
			storageBackend: storageBackendUsd,
			infrastructure: infrastructureListUsd,
			infrastructureWithStorageBackend:
				infrastructureListUsd === null || storageBackendUsd === null
					? null
					: infrastructureListUsd + storageBackendUsd
		},
		marginalUsd: {
			storage: marginalStorageUsd,
			activity: marginalActivityUsd,
			infrastructure: infrastructureMarginalUsd,
			infrastructureWithStorageBackend:
				infrastructureMarginalUsd === null || storageBackendUsd === null
					? null
					: infrastructureMarginalUsd + storageBackendUsd
		},
		managementPlane: {
			listUsd: {
				...managementCosts,
				apiCron: workersCovered
					? listCost('workerRequests', apiCron) + listCost('workerCpuMs', apiCronCpuMs)
					: null,
				total: managementComponents.includes(null)
					? null
					: managementComponents.reduce((sum, cost) => sum + cost, 0)
			}
		},
		unitCosts: {
			r2PhysicalGbMonths: physicalGbMonths,
			r2UsdPerPhysicalGbMonth: divide(r2Usd, physicalGbMonths),
			storageUsdPerManagedGbMonth: canAllocate ? divide(storageUsd, managedGbMonths) : null,
			activityUsdPerMillionStorageFetches: divide(activityUsd, millionFetches),
			activityUsdPerMillionStorageFetchesBySource: Object.fromEntries(
				Object.entries(activityBySource).map(([source, cost]) => [
					source,
					divide(cost, millionFetches)
				])
			)
		},
		storageRates: {
			basis: {
				logicalTbMonths,
				logicalStorageSource: canAllocate
					? 'workspace_samples'
					: inPeriod
						? 'portfolio_snapshot'
						: null,
				portfolioObservedOn: !canAllocate && inPeriod ? portfolio.observedOn : null
			},
			...storageUnitRates(
				logicalStorage,
				variableStorageUsd,
				scope.storageBackendUsdPerMonth,
				scope.planetScaleUsdPerMonth
			)
		},
		downloads: {
			sampledResponseGb: downloadedGb,
			responseSamplePoints: downloadSamplePoints,
			streamedObjectGb,
			streamedObjectSamplePoints: streamedRows.reduce((sum, row) => sum + row.usage.rowCount, 0),
			r2BucketGetUsdPerStreamedGb,
			r2ReadRates: readRates,
			readWorkerRate: readWorkerRate(readDayInPeriod ? readSample : null)
		},
		workspaceCoverage: {
			missingDays: missingWorkspaceDays,
			managedObservedGbMonths: managedGbMonths
		},
		workspace:
			workspace === null
				? null
				: {
						id: workspace,
						observedDays: samples.length,
						observedGbMonths: workspaceGbMonths,
						r2StorageAllocationUsd:
							canAllocate && samples.length > 0 && r2Usd !== null
								? (r2Usd * workspaceGbMonths) / managedGbMonths
								: null,
						requestAllocationUsd: null
					}
	};
}
