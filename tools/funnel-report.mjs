import { pathToFileURL } from 'node:url';

const STEPS = ['pricing_view', 'checkout_start', 'paid', 'first_put'];
const DATASETS = new Map([
	['staging', 'kofra_funnel_staging'],
	['production', 'kofra_funnel_production']
]);
const DAY_MS = 86_400_000;
const MAX_AGE_DAYS = 31;

function dayString(time) {
	return new Date(time).toISOString().slice(0, 10);
}

function parseDay(day) {
	if (!/^\d{4}-\d{2}-\d{2}$/.test(day ?? '')) return NaN;
	const time = Date.parse(day);
	return Number.isFinite(time) && dayString(time) === day ? time : NaN;
}

function emptyCounts() {
	return Object.fromEntries(
		STEPS.map((step) => [step, { sampled_points: 0, estimated_events: 0 }])
	);
}

function count(value) {
	const n = typeof value === 'string' && /^\d+$/.test(value) ? Number(value) : value;
	if (!Number.isSafeInteger(n) || n < 0) throw new Error('Invalid Analytics Engine event count');
	return n;
}

export async function funnelReport(
	target,
	from,
	to,
	env = process.env,
	fetcher = fetch,
	now = Date.now()
) {
	const dataset = DATASETS.get(target);
	if (!dataset) throw new Error('Choose staging or production');
	const start = parseDay(from);
	const end = parseDay(to);
	const today = Math.floor(now / DAY_MS) * DAY_MS;
	if (!(start < end && end <= today && start >= today - MAX_AGE_DAYS * DAY_MS)) {
		throw new Error('Choose a nonempty YYYY-MM-DD range within the last 31 complete UTC days');
	}
	const account = env.CLOUDFLARE_ACCOUNT_ID;
	const token = env.CLOUDFLARE_ANALYTICS_TOKEN;
	if (!/^[a-f0-9]{32}$/.test(account ?? '') || !token?.trim()) {
		throw new Error('Set CLOUDFLARE_ACCOUNT_ID and a read-only CLOUDFLARE_ANALYTICS_TOKEN');
	}

	const query = `SELECT formatDateTime(timestamp, '%Y-%m-%d', 'Etc/UTC') AS day,
  blob1 AS step, COUNT() AS sampled_points, SUM(_sample_interval) AS estimated_events
FROM ${dataset}
WHERE timestamp >= toDateTime('${from} 00:00:00')
  AND timestamp < toDateTime('${to} 00:00:00')
  AND blob1 IN (${STEPS.map((step) => `'${step}'`).join(', ')})
GROUP BY day, step
FORMAT JSON`;
	const response = await fetcher(
		`https://api.cloudflare.com/client/v4/accounts/${account}/analytics_engine/sql`,
		{
			method: 'POST',
			headers: { Authorization: `Bearer ${token}`, 'Content-Type': 'text/plain' },
			body: query,
			redirect: 'manual',
			signal: AbortSignal.timeout(15_000)
		}
	).catch((cause) => {
		throw new Error('Analytics Engine request failed', { cause });
	});
	if (!response.ok) throw new Error(`Analytics Engine returned HTTP ${response.status}`);
	const result = await response.json().catch(() => {
		throw new Error('Invalid Analytics Engine response');
	});
	if (!Array.isArray(result?.data) || result.rows !== result.data.length) {
		throw new Error('Invalid Analytics Engine row count');
	}

	const days = new Map();
	for (let day = start; day < end; day += DAY_MS) days.set(dayString(day), emptyCounts());
	const totals = emptyCounts();
	for (const row of result.data) {
		const steps = days.get(row?.day);
		if (!steps || !Object.hasOwn(steps, row.step) || steps[row.step].sampled_points !== 0) {
			throw new Error('Unexpected or duplicate Analytics Engine day and step');
		}
		const sampled = count(row.sampled_points);
		const estimated = count(row.estimated_events);
		if (sampled === 0 || estimated < sampled) throw new Error('Invalid Analytics Engine sampling');
		steps[row.step] = { sampled_points: sampled, estimated_events: estimated };
		totals[row.step].sampled_points = count(totals[row.step].sampled_points + sampled);
		totals[row.step].estimated_events = count(totals[row.step].estimated_events + estimated);
	}

	return {
		target,
		from,
		to,
		days: Array.from(days, ([day, steps]) => ({ day, ...steps })),
		totals
	};
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
	try {
		const args = process.argv.slice(2);
		if (args.length !== 3) {
			throw new Error('Usage: node tools/funnel-report.mjs <staging|production> <from> <to>');
		}
		console.log(JSON.stringify(await funnelReport(...args), null, 2));
	} catch (error) {
		console.error(`Funnel report unavailable: ${error.message}`);
		process.exitCode = 1;
	}
}
