import { env } from 'node:process';

const DAY_MS = 24 * 60 * 60 * 1000;
const UTC_INSTANT = /^\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}Z$/;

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

export async function apiHttpReport({ account, token, worker, start, end }, fetcher = fetch) {
	if (!/^[a-f0-9]{32}$/.test(account ?? '') || !token) {
		throw new Error('Set CLOUDFLARE_ACCOUNT_ID and CLOUDFLARE_API_TOKEN');
	}
	if (!/^[a-z0-9][a-z0-9-]{0,62}$/.test(worker ?? '')) {
		throw new Error('Provide a Worker script name');
	}
	const from = instant(start);
	const to = instant(end);
	if (to <= from || to - from > DAY_MS) {
		throw new Error('Choose a window longer than zero and at most 24 hours');
	}
	const filters = [
		['$metadata.service', worker],
		['msg', 'request'],
		['entry', 'public']
	].map(([key, value]) => ({ key, value, type: 'string', operation: 'eq' }));
	const response = await fetcher(
		`https://api.cloudflare.com/client/v4/accounts/${account}/workers/observability/telemetry/query`,
		{
			method: 'POST',
			redirect: 'error',
			signal: AbortSignal.timeout(30_000),
			headers: { Authorization: `Bearer ${token}`, 'Content-Type': 'application/json' },
			body: JSON.stringify({
				queryId: 'kofra-api-http-report',
				dry: true,
				view: 'calculations',
				ignoreSeries: true,
				limit: 500,
				timeframe: { from, to },
				parameters: {
					filters,
					calculations: [{ operator: 'count' }],
					groupBys: [{ type: 'number', value: 'status' }]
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
	const calculation = body?.result?.calculations?.[0];
	if (
		body?.success !== true ||
		calculation?.calculation !== 'count' ||
		!Array.isArray(calculation.aggregates)
	) {
		throw new Error('Workers Observability did not return HTTP status counts');
	}
	const abrLevel = body.result.statistics?.abr_level ?? 1;
	if (!Number.isFinite(abrLevel) || abrLevel < 1) {
		throw new Error('Workers Observability returned an invalid sampling level');
	}
	let estimated = abrLevel > 1;
	let responses = 0;
	let unavailable503 = 0;
	let other5xx = 0;
	const statuses = new Set();
	// The provider's count calculation is already weighted by sample interval.
	for (const { value: count, groups, sampleInterval } of calculation.aggregates) {
		const status = groups?.[0]?.value;
		if (
			groups?.length !== 1 ||
			groups[0].key !== 'status' ||
			!Number.isInteger(status) ||
			status < 100 ||
			status > 599 ||
			statuses.has(status) ||
			!Number.isFinite(count) ||
			count <= 0 ||
			!Number.isFinite(sampleInterval) ||
			sampleInterval < 1
		) {
			throw new Error('Workers Observability returned an invalid HTTP status count');
		}
		statuses.add(status);
		estimated ||= sampleInterval > 1;
		responses += count;
		if (status === 503) unavailable503 += count;
		else if (status >= 500) other5xx += count;
	}
	return {
		worker,
		start,
		end,
		responses,
		unavailable503,
		other5xx,
		rate503: responses ? unavailable503 / responses : null,
		rateOther5xx: responses ? other5xx / responses : null,
		estimated
	};
}

if (import.meta.main) {
	const [worker, start, end, ...extra] = process.argv.slice(2);
	if (!end || extra.length) {
		console.error('Usage: node tools/observability/api-http-report.mjs WORKER START_UTC END_UTC');
		process.exitCode = 1;
	} else {
		try {
			const report = await apiHttpReport({
				account: env.CLOUDFLARE_ACCOUNT_ID,
				token: env.CLOUDFLARE_API_TOKEN,
				worker,
				start,
				end
			});
			console.log(JSON.stringify(report, null, 2));
		} catch (error) {
			console.error(error.message);
			process.exitCode = 1;
		}
	}
}
