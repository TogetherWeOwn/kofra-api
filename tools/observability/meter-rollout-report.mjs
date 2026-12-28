import { fileURLToPath } from 'node:url';

const MESSAGE = '$metadata.message';
const SIGNALS = new Map([
	['cron: billing usage report could not be prepared', 'preparationFailures'],
	['cron: billing usage report is missing daily usage', 'missingDailyUsage'],
	['cron: billing usage period is missing', 'missingPeriods'],
	['cron: billing meter event delivery failed', 'deliveryFailures'],
	['cron: billing usage left for reconciliation', 'leftForReconciliation'],
	['cron: billing work failed', 'billingJobFailures']
]);

function parseUtc(value) {
	const time = Date.parse(value);
	if (
		!/^\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}Z$/.test(value) ||
		!Number.isFinite(time) ||
		new Date(time).toISOString() !== value.replace('Z', '.000Z')
	)
		throw new Error('Use UTC timestamps in YYYY-MM-DDTHH:mm:ssZ format');
	return time;
}

const filter = (key, value) => ({ key, value, type: 'string', operation: 'eq' });

export async function meterRolloutReport({ account, token, worker, start, end }, fetcher = fetch) {
	if (!/^[a-f0-9]{32}$/.test(account ?? '') || !token) {
		throw new Error('Set CLOUDFLARE_ACCOUNT_ID and CLOUDFLARE_API_TOKEN');
	}
	if (!/^[a-z0-9][a-z0-9-]{0,62}$/.test(worker ?? '')) {
		throw new Error('Provide a Worker script name');
	}
	const from = parseUtc(start);
	const to = parseUtc(end);
	if (to <= from || to - from > 86_400_000) {
		throw new Error('Choose a window longer than zero and at most 24 hours');
	}

	const response = await fetcher(
		`https://api.cloudflare.com/client/v4/accounts/${account}/workers/observability/telemetry/query`,
		{
			method: 'POST',
			redirect: 'error',
			signal: AbortSignal.timeout(30_000),
			headers: { Authorization: `Bearer ${token}`, 'Content-Type': 'application/json' },
			body: JSON.stringify({
				queryId: 'kofra-meter-rollout',
				dry: true,
				view: 'calculations',
				ignoreSeries: true,
				timeframe: { from, to },
				parameters: {
					filters: [
						filter('$metadata.service', worker),
						filter('$workers.eventType', 'scheduled'),
						{
							kind: 'group',
							filterCombination: 'or',
							filters: Array.from(SIGNALS.keys(), (message) => filter(MESSAGE, message))
						}
					],
					calculations: [{ operator: 'count' }],
					groupBys: [{ value: MESSAGE, type: 'string' }]
				}
			})
		}
	).catch(() => {
		throw new Error('Could not reach Workers Observability');
	});
	if (!response.ok) {
		throw new Error(`Workers Observability request failed (HTTP ${response.status})`);
	}
	const body = await response.json().catch(() => {
		throw new Error('Workers Observability returned invalid JSON');
	});
	const result = body?.result;
	const calculation = result?.calculations?.[0];
	const abrLevel = result?.statistics?.abr_level ?? 1;
	if (
		body?.success !== true ||
		calculation?.calculation !== 'count' ||
		!Array.isArray(calculation.aggregates) ||
		!Number.isFinite(abrLevel) ||
		abrLevel < 1
	)
		throw new Error('Workers Observability did not return valid metering counts');

	const counts = Object.fromEntries(Array.from(SIGNALS.values(), (key) => [key, 0]));
	let estimated = abrLevel > 1 ? true : null;
	for (const row of calculation.aggregates) {
		const group = row?.groups?.[0];
		const key = SIGNALS.get(group?.value);
		if (
			row?.groups?.length !== 1 ||
			group?.key !== MESSAGE ||
			!key ||
			counts[key] !== 0 ||
			!Number.isFinite(row.value) ||
			row.value <= 0 ||
			!Number.isFinite(row.sampleInterval) ||
			row.sampleInterval < 1
		)
			throw new Error('Workers Observability returned an invalid metering count');

		// Workers Observability already weights the calculation by sample interval.
		counts[key] = row.value;
		estimated ||= row.sampleInterval > 1;
	}
	return {
		worker,
		start,
		end,
		counts,
		estimated
	};
}

if (process.argv[1] === fileURLToPath(import.meta.url)) {
	const [worker, start, end, ...extra] = process.argv.slice(2);
	if (!end || extra.length) {
		console.error(
			'Usage: node tools/observability/meter-rollout-report.mjs WORKER START_UTC END_UTC'
		);
		process.exitCode = 1;
	} else {
		try {
			const report = await meterRolloutReport({
				worker,
				start,
				end,
				account: process.env.CLOUDFLARE_ACCOUNT_ID,
				token: process.env.CLOUDFLARE_API_TOKEN
			});
			console.log(JSON.stringify(report, null, 2));
		} catch (error) {
			console.error(error.message);
			process.exitCode = 1;
		}
	}
}
