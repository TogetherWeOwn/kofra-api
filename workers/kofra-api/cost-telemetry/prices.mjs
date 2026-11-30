// Public Workers Paid and Standard rates. The database plan is priced using
// the deployment's fixed monthly quote because region, size and HA can vary.
export const prices = {
	asOf: '2026-11-30',
	currency: 'USD',
	sources: {
		workers: 'https://developers.cloudflare.com/workers/platform/pricing/',
		d1: 'https://developers.cloudflare.com/d1/platform/pricing/',
		r2: 'https://developers.cloudflare.com/r2/pricing/',
		queue: 'https://developers.cloudflare.com/queues/platform/pricing/',
		do: 'https://developers.cloudflare.com/durable-objects/platform/pricing/',
		analytics: 'https://developers.cloudflare.com/analytics/analytics-engine/pricing/',
		hyperdrive: 'https://developers.cloudflare.com/hyperdrive/platform/pricing/',
		postgres: 'https://planetscale.com/pricing'
	},
	workersBaseUsdPerMonth: 5,
	// Each rate specifies the included monthly usage, the unit size and USD
	// per unit. A rounded charge uses whole billing units above the allowance.
	rates: {
		workerRequests: { included: 10e6, per: 1e6, usd: 0.3 },
		workerCpuMs: { included: 30e6, per: 1e6, usd: 0.02 },
		d1RowsRead: { included: 25e9, per: 1e6, usd: 0.001 },
		d1RowsWritten: { included: 50e6, per: 1e6, usd: 1 },
		d1StorageGbMonth: { included: 5, per: 1, usd: 0.75 },
		r2StandardGbMonth: { included: 10, per: 1, usd: 0.015, rounded: true },
		r2StandardClassA: { included: 1e6, per: 1e6, usd: 4.5, rounded: true },
		r2StandardClassB: { included: 10e6, per: 1e6, usd: 0.36, rounded: true },
		r2InfrequentGbMonth: { included: 0, per: 1, usd: 0.01, rounded: true },
		r2InfrequentClassA: { included: 0, per: 1e6, usd: 9, rounded: true },
		r2InfrequentClassB: { included: 0, per: 1e6, usd: 0.9, rounded: true },
		r2InfrequentRetrievalGb: { included: 0, per: 1, usd: 0.01, rounded: true },
		queueOperations: { included: 1e6, per: 1e6, usd: 0.4 },
		doRequests: { included: 1e6, per: 1e6, usd: 0.15, rounded: true },
		doDurationGbSeconds: { included: 400_000, per: 1e6, usd: 12.5, rounded: true },
		doRowsRead: { included: 25e9, per: 1e6, usd: 0.001 },
		doRowsWritten: { included: 50e6, per: 1e6, usd: 1 },
		doStorageGbMonth: { included: 5, per: 1, usd: 0.2 },
		analyticsPoints: { included: 10e6, per: 1e6, usd: 0.25, billed: false },
		hyperdriveQueries: { included: 0, per: 1, usd: 0 }
	}
};
