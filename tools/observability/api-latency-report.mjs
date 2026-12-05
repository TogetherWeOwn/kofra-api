import { env } from 'node:process';
import { pathToFileURL } from 'node:url';

const DAY_MS = 86_400_000;
const UTC_INSTANT = /^\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}Z$/;
const DURATION = { key: 'durationMs', keyType: 'number' };

function instant(value) {
	const ms = Date.parse(value);
	if (
		!UTC_INSTANT.test(value) ||
		!Number.isFinite(ms) ||
		new Date(ms).toISOString() !== value.replace('Z', '.000Z')
	) {
		throw new Error('Use UTC timestamps in YYYY-MM-DDTHH:mm:ssZ format');
	}
	return ms;
}

function aggregate(calculations, name) {
	const matches = calculations.filter((item) => item?.calculation === name);
	const rows = matches[0]?.aggregates;
	if (matches.length !== 1 || !Array.isArray(rows) || rows.length > 1) {
		throw new Error('Workers Observability returned invalid latency aggregates');
	}
	if (!rows.length) return { value: 0, count: 0, sampleInterval: 0 };

	const row = rows[0];
	if (
		!Number.isFinite(row?.value) ||
		row.value < 0 ||
		!Number.isFinite(row.count) ||
		row.count < 0 ||
		!Number.isFinite(row.sampleInterval) ||
		row.sampleInterval < (row.count > 0 ? 1 : 0) ||
		(row.count === 0 && row.value !== 0) ||
		row.groups?.length
	) {
		throw new Error('Workers Observability returned invalid latency aggregates');
	}
	return row;
}

export async function apiLatencyReport(
	{ account, token, worker, start, end, operation },
	fetcher = fetch
) {
	if (!/^[a-f0-9]{32}$/.test(account ?? '') || !token) {
		throw new Error('Set CLOUDFLARE_ACCOUNT_ID and CLOUDFLARE_API_TOKEN');
	}
	if (!/^[a-z0-9][a-z0-9-]{0,62}$/.test(worker ?? '')) {
		throw new Error('Provide a Worker script name');
	}
	if (operation !== undefined && !/^[a-z][a-z0-9_.]{0,63}$/.test(operation)) {
		throw new Error('Provide a fixed API operation label');
	}
	const from = instant(start);
	const to = instant(end);
	if (from < 0 || to <= from || to - from > DAY_MS) {
		throw new Error('Choose a window longer than zero and at most 24 hours');
	}

	const stringFilters = [
		['$metadata.service', worker],
		['msg', 'request'],
		['entry', 'public']
	];
	if (operation !== undefined) stringFilters.push(['op', operation]);
	const filters = stringFilters.map(([key, value]) => ({
		key,
		value,
		type: 'string',
		operation: 'eq'
	}));
	filters.push({ key: DURATION.key, value: 0, type: 'number', operation: 'gte' });

	const response = await fetcher(
		`https://api.cloudflare.com/client/v4/accounts/${account}/workers/observability/telemetry/query`,
		{
			method: 'POST',
			redirect: 'error',
			signal: AbortSignal.timeout(30_000),
			headers: { Authorization: `Bearer ${token}`, 'Content-Type': 'application/json' },
			body: JSON.stringify({
				queryId: 'kofra-api-latency-report',
				dry: true,
				view: 'calculations',
				ignoreSeries: true,
				timeframe: { from, to },
				parameters: {
					filters,
					calculations: [
						{ operator: 'count' },
						{ operator: 'median', ...DURATION },
						{ operator: 'p95', ...DURATION }
					]
				}
			})
		}
	).catch(() => {
		throw new Error('Could not reach Workers Observability');
	});
	if (!response.ok)
		throw new Error(`Workers Observability request failed (HTTP ${response.status})`);
	const body = await response.json().catch(() => {
		throw new Error('Workers Observability returned invalid JSON');
	});
	const result = body?.result;
	if (body?.success !== true || !Array.isArray(result?.calculations)) {
		throw new Error('Workers Observability did not return latency aggregates');
	}
	const count = aggregate(result.calculations, 'count');
	const median = aggregate(result.calculations, 'median(durationMs)');
	const p95 = aggregate(result.calculations, 'p95(durationMs)');
	const abrLevel = result.statistics?.abr_level ?? 1;
	if (
		!Number.isFinite(abrLevel) ||
		abrLevel < 1 ||
		count.count !== count.value ||
		median.count !== count.count ||
		p95.count !== count.count ||
		median.value > p95.value
	) {
		throw new Error('Workers Observability returned inconsistent latency aggregates');
	}

	return {
		worker,
		start,
		end,
		operation: operation ?? null,
		timedResponses: count.value,
		p50Ms: count.value > 0 ? median.value : null,
		p95Ms: count.value > 0 ? p95.value : null,
		sampled: abrLevel > 1 || [count, median, p95].some(({ sampleInterval }) => sampleInterval > 1)
	};
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
	const [worker, start, end, operation, ...extra] = process.argv.slice(2);
	if (!end || extra.length) {
		console.error(
			'Usage: node tools/observability/api-latency-report.mjs WORKER START_UTC END_UTC [OPERATION]'
		);
		process.exitCode = 1;
	} else {
		try {
			const report = await apiLatencyReport({
				account: env.CLOUDFLARE_ACCOUNT_ID,
				token: env.CLOUDFLARE_API_TOKEN,
				worker,
				start,
				end,
				operation
			});
			console.log(JSON.stringify(report, null, 2));
		} catch (error) {
			console.error(error.message);
			process.exitCode = 1;
		}
	}
}
