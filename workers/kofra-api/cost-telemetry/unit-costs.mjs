import prices from './prices.json' with { type: 'json' };

const capacitiesTb = [1, 10, 50, 100];
const MIN_READ_SAMPLES = 30;

const rateUsd = (key) => prices.rates[key].usd / prices.rates[key].per;

export function r2ReadRates(usage, covered, streamedObjectGb) {
	const egressUsdPerGb = prices.r2InternetEgressUsdPerGb;
	const assumedBytesPerGet = 16 * 1024 * 1024;
	const classBRequestsPerGb = 1e9 / assumedBytesPerGet;
	const modeled = {
		basis: 'modeled',
		storageClass: 'Standard',
		assumedBytesPerGet,
		classBRequestsPerGb,
		egressUsdPerGb,
		usdPerGb: classBRequestsPerGb * rateUsd('r2StandardClassB') + egressUsdPerGb,
		confidence95: null
	};
	const standardRequests = usage.r2StandardGetRequests ?? 0;
	const infrequentRequests = usage.r2InfrequentGetRequests ?? 0;
	const standardGb = (usage.r2StandardGetResponseBytes ?? 0) / 1e9;
	const infrequentGb = (usage.r2InfrequentGetResponseBytes ?? 0) / 1e9;
	const responseGb = standardGb + infrequentGb;
	const getUsd =
		standardRequests * rateUsd('r2StandardClassB') +
		infrequentRequests * rateUsd('r2InfrequentClassB') +
		infrequentGb * rateUsd('r2InfrequentRetrievalGb');
	const hasGetData = covered && !usage.r2GetVolumeMissing;
	const measured =
		hasGetData && responseGb > 0
			? {
					basis: 'measured_usage_at_list_rates',
					getObjectRequests: standardRequests + infrequentRequests,
					responseGb,
					usdPerGb:
						(standardRequests * rateUsd('r2StandardClassB') +
							infrequentRequests * rateUsd('r2InfrequentClassB') +
							infrequentGb * rateUsd('r2InfrequentRetrievalGb')) /
							responseGb +
						egressUsdPerGb,
					confidence95: null
				}
			: null;
	const r2BucketGetUsdPerStreamedGb =
		hasGetData && streamedObjectGb > 0 ? getUsd / streamedObjectGb : null;
	return { modeled, measured, r2BucketGetUsdPerStreamedGb };
}

export function storageUnitRates(logicalTbMonths, variableUsd, storageBackend, planetScale) {
	const workersSubscription = prices.workersBaseUsdPerMonth;
	const fixed =
		storageBackend === undefined ? null : workersSubscription + planetScale + storageBackend;
	const rate = (usd) => (usd === null || !logicalTbMonths ? null : usd / logicalTbMonths);
	const hotCache = rate(variableUsd.hotCache);
	const safety = rate(variableUsd.safety);
	const variable = hotCache === null || safety === null ? null : hotCache + safety;

	return {
		fixedMonthlyUsd: {
			planetScale,
			workersSubscription,
			storageBackend: storageBackend ?? null,
			hyperdrive: 0,
			total: fixed
		},
		variableR2UsdPerTbMonth: { hotCache, safety, total: variable },
		capacityCosts: capacitiesTb.map((storedTb) => ({
			storedTb,
			fixedUsdPerTbMonth: fixed === null ? null : fixed / storedTb,
			variableR2UsdPerTbMonth: variable,
			totalUsdPerTbMonth: fixed === null || variable === null ? null : fixed / storedTb + variable
		}))
	};
}

export function validReadSamples(samples) {
	return (
		Array.isArray(samples) &&
		samples.length > 0 &&
		samples.length <= 64 &&
		samples.every((sample) => {
			if (!Array.isArray(sample) || sample.length !== 3) return false;
			const [bytes, cpuMs, requests] = sample;
			return (
				Number.isSafeInteger(bytes) &&
				bytes > 0 &&
				Number.isFinite(cpuMs) &&
				cpuMs >= 0 &&
				cpuMs <= Number.MAX_SAFE_INTEGER &&
				Number.isSafeInteger(requests) &&
				requests > 0
			);
		})
	);
}

export function readWorkerRate(sample) {
	const sampleSize = sample?.getSamples.length ?? 0;
	const unavailable = { usdPerGb: null, confidence95: null, sampleSize };
	if (sampleSize < MIN_READ_SAMPLES) return unavailable;

	const { workerRequests, workerCpuMs } = prices.rates;
	const pairs = sample.getSamples.map(([bytes, cpuMs, requests]) => ({
		gb: bytes / 1e9,
		cost:
			(requests * workerRequests.usd) / workerRequests.per +
			(cpuMs * workerCpuMs.usd) / workerCpuMs.per
	}));
	const gb = pairs.reduce((total, pair) => total + pair.gb, 0);
	const usdPerGb = pairs.reduce((total, pair) => total + pair.cost, 0) / gb;
	// Linearized standard error of a ratio of paired cost and volume totals.
	const residualSquares = pairs.reduce(
		(total, pair) => total + (pair.cost - usdPerGb * pair.gb) ** 2,
		0
	);
	const spread = (1.96 * Math.sqrt((residualSquares * sampleSize) / (sampleSize - 1))) / gb;
	return {
		usdPerGb,
		sampleSize,
		source: sample.source,
		observedOn: sample.observedOn,
		confidence95: { lower: Math.max(0, usdPerGb - spread), upper: usdPerGb + spread }
	};
}
