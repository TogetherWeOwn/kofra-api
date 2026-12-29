import { datasets, measure, measureDownloads, parseScope } from './analytics.mjs';
import { buildReport } from './report.mjs';
import { emailSpendAlert } from './spend-alert.mjs';
import { prorateCalendarMonthFixedUsd } from './unit-costs.mjs';

const DAY_MS = 86_400_000;
const UPSERT = `INSERT INTO cost_analytics_days (day, dataset, observed_at, row_count, usage)
	VALUES (?1, ?2, ?3, ?4, ?5)
	ON CONFLICT(day, dataset) DO UPDATE SET
		observed_at = excluded.observed_at, row_count = excluded.row_count, usage = excluded.usage
	WHERE excluded.observed_at > cost_analytics_days.observed_at
	  AND (excluded.row_count > 0 OR cost_analytics_days.row_count = 0)`;

/** @typedef {import('./analytics.mjs').AnalyticsFetcher} AnalyticsFetcher */
/** @typedef {import('./analytics.mjs').BridgeRequestInit} BridgeRequestInit */
/** @typedef {'request' | `http_${number}` | 'rejected' | 'write'} FailureStage */

const STAGE = /** @type {const} */ ({
	request: 'request',
	rejected: 'rejected',
	write: 'write'
});

export const utcDay = (ms) => new Date(ms).toISOString().slice(0, 10);
export const enabled = (env) => env.COST_TELEMETRY_ENABLED === 'true';

/**
 * @param {BridgeRequestInit} init
 */
function assertBridgeSafeInit(init) {
	if (init.signal !== undefined) {
		throw new TypeError('analytics bridge request cannot carry AbortSignal');
	}
}

/**
 * @param {any} db
 * @param {ReturnType<typeof parseScope>} scope
 * @param {string} token
 * @param {string} day
 * @param {number} observedAt
 * @param {string} key
 * @param {AnalyticsFetcher} fetcher
 */
async function collectSource(db, scope, token, day, observedAt, key, fetcher) {
	/** @type {FailureStage} */
	let stage = STAGE.request;
	/** @type {AnalyticsFetcher} */
	const answered = async (url, init) => {
		assertBridgeSafeInit(init);
		const response = await fetcher(url, init);
		stage = response.ok ? STAGE.rejected : `http_${response.status}`;
		return response;
	};
	try {
		const usage =
			key === 'downloads' || key === 'streamedDownloads'
				? await measureDownloads(scope, token, day, key, answered)
				: await measure(datasets[key], scope, token, day, answered);
		if (key === 'streamedDownloads' && usage.rowCount === 0) return;
		stage = STAGE.write;
		await db
			.prepare(UPSERT)
			.bind(day, key, observedAt, usage.rowCount, JSON.stringify(usage))
			.run();
	} catch {
		console.error('cost telemetry: dataset unavailable', key, stage);
	}
}

/**
 * @param {any} db
 * @param {ReturnType<typeof parseScope>} scope
 * @param {string} token
 * @param {string} day
 * @param {boolean} refresh
 * @param {AnalyticsFetcher} fetcher
 */
async function collectDay(db, scope, token, day, refresh, fetcher) {
	const seen = refresh
		? []
		: (
				await db.prepare('SELECT dataset FROM cost_analytics_days WHERE day = ?1').bind(day).all()
			).results.map(({ dataset }) => dataset);
	const pending = [...Object.keys(datasets), 'downloads', 'streamedDownloads'].filter(
		(key) => !seen.includes(key)
	);
	const observedAt = Date.now();
	// Workers allows six simultaneous outgoing connections. Keep room for
	// D1 and the other cron work, and commit each successful source on its own.
	for (let start = 0; start < pending.length; start += 3) {
		await Promise.all(
			pending
				.slice(start, start + 3)
				.map((key) => collectSource(db, scope, token, day, observedAt, key, fetcher))
		);
	}
}

/**
 * @param {number} scheduledTime
 * @param {any} env
 * @param {AnalyticsFetcher} [fetcher]
 */
export async function collect(scheduledTime, env, fetcher = fetch) {
	if (!enabled(env)) return;
	const time = new Date(scheduledTime);
	if (time.getUTCMinutes() !== 15) return;
	try {
		const scope = parseScope(env.COST_TELEMETRY_SCOPE);
		const token = env.COST_TELEMETRY_ANALYTICS_TOKEN;
		if (typeof token !== 'string' || !/^[A-Za-z0-9_-]{20,256}$/.test(token))
			throw new Error('token');
		const refresh = time.getUTCHours() === 2;
		for (const ago of [1, 2, 3]) {
			await collectDay(
				env.DB,
				scope,
				token,
				utcDay(scheduledTime - ago * DAY_MS),
				refresh && ago <= 2,
				fetcher
			);
		}

		if (refresh) {
			const cutoff = utcDay(scheduledTime - 400 * DAY_MS);
			await env.DB.batch([
				env.DB.prepare('DELETE FROM cost_analytics_days WHERE day < ?1').bind(cutoff),
				env.DB.prepare(
					`DELETE FROM cost_workspace_days WHERE (day, workspace_id) IN (
						SELECT day, workspace_id FROM cost_workspace_days WHERE day < ?1
						ORDER BY day, workspace_id LIMIT 2000
					)`
				).bind(cutoff),
				env.DB.prepare('DELETE FROM cost_workspace_coverage WHERE day < ?1').bind(cutoff)
			]);
			const spendAlertRecipient = env.SPEND_ALERT_OWNER_EMAIL;
			if (spendAlertRecipient && spendAlertRecipient !== 'off') {
				try {
					const report = await serveCostReport(
						new Request('https://cost.internal/internal/cost/v1/report'),
						env,
						scheduledTime
					);
					if (report.ok) await emailSpendAlert(env, await report.json());
				} catch {
					console.error('cost telemetry: spend alert unavailable');
				}
			}
		}
	} catch {
		console.error('cost telemetry: collection unavailable');
	}
}

function response(status, body) {
	return Response.json(body, { status, headers: { 'Cache-Control': 'no-store' } });
}

export async function serveCostReport(request, env, now = Date.now()) {
	const url = new URL(request.url);
	if (!enabled(env) || request.method !== 'GET' || url.pathname !== '/internal/cost/v1/report') {
		return response(404, { error: 'not_found' });
	}

	const requestedMonth = url.searchParams.get('month');
	const day = url.searchParams.get('day');
	const workspace = url.searchParams.get('workspace');
	const today = utcDay(now);
	const month = requestedMonth ?? (day ?? today).slice(0, 7);
	if (
		url.search.length > 256 ||
		!/^(?:20\d\d)-(?:0[1-9]|1[0-2])$/.test(month) ||
		(day !== null && (requestedMonth !== null || !/^20\d\d-\d\d-\d\d$/.test(day))) ||
		(workspace !== null && !/^ws_[A-Za-z0-9_-]{1,64}$/.test(workspace)) ||
		[...url.searchParams].some(
			([key]) =>
				!['month', 'day', 'workspace'].includes(key) || url.searchParams.getAll(key).length !== 1
		)
	)
		return response(400, { error: 'invalid_query' });

	const monthStart = Date.parse(month + '-01');
	const next = new Date(monthStart);
	next.setUTCMonth(next.getUTCMonth() + 1);
	const start = day === null ? monthStart : Date.parse(day);
	const end = day === null ? Math.min(next.getTime(), Date.parse(today)) : start + DAY_MS;
	if (
		!Number.isFinite(start) ||
		(day !== null && (utcDay(start) !== day || day >= today)) ||
		start > end ||
		start < now - 430 * DAY_MS
	)
		return response(400, { error: 'invalid_period' });

	try {
		const scope = parseScope(env.COST_TELEMETRY_SCOPE);
		/** @type {[string, string]} */
		const bounds = [utcDay(start), utcDay(end)];
		const db = env.DB;
		const statements = [
			db
				.prepare('SELECT day, dataset, usage FROM cost_analytics_days WHERE day >= ?1 AND day < ?2')
				.bind(...bounds),
			db
				.prepare(
					`SELECT day, expected, observed, complete, finished, stored_bytes
				FROM cost_workspace_coverage WHERE day >= ?1 AND day < ?2`
				)
				.bind(...bounds)
		];
		if (workspace !== null) {
			statements.push(
				db
					.prepare(
						`SELECT day, stored_bytes FROM cost_workspace_days
				WHERE day >= ?1 AND day < ?2 AND workspace_id = ?3`
					)
					.bind(...bounds, workspace)
			);
		}
		const [analytics, coverage, tenant] = await db.batch(statements);
		const fixedPlanUsd = prorateCalendarMonthFixedUsd({
			calendarMonthDays: (next.getTime() - monthStart) / DAY_MS,
			dayCount: (end - start) / DAY_MS,
			planetScaleUsdPerMonth: scope.planetScaleUsdPerMonth,
			storageBackendUsdPerMonth: scope.storageBackendUsdPerMonth
		});
		return response(
			200,
			buildReport({
				month,
				bounds,
				fixedPlanUsd,
				monthly: day === null,
				scope,
				rows: analytics.results,
				coverage: coverage.results,
				workspace,
				samples: tenant?.results ?? []
			})
		);
	} catch {
		return response(503, { error: 'report_unavailable' });
	}
}
