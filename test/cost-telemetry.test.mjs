import assert from 'node:assert/strict';
import { execFileSync, spawnSync } from 'node:child_process';
import {
	copyFileSync,
	mkdtempSync,
	readFileSync,
	readdirSync,
	rmSync,
	writeFileSync
} from 'node:fs';
import { createRequire } from 'node:module';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { DatabaseSync } from 'node:sqlite';
import { test } from 'node:test';
import { fileURLToPath, pathToFileURL } from 'node:url';
import { runInNewContext } from 'node:vm';
import { ESLint, Linter } from 'eslint';
import { contractedStorageUnitsRule } from '../tools/lint/contracted-storage-units.mjs';
import { approvedCatalog } from '../tools/release/billing.mjs';
import { costPolicy, validateMargins } from '../tools/release/pricing.mjs';
import {
	datasets,
	measure,
	measureDownloads,
	normalize,
	parseScope
} from '../workers/kofra-api/cost-telemetry/analytics.mjs';
import { collect, serveCostReport } from '../workers/kofra-api/cost-telemetry/runtime.mjs';
import { privateFetch } from '../workers/kofra-api/private-fetch.mjs';
import {
	logicalStorageFromPortfolioSnapshot,
	managedStorageFromDailySamples
} from '../workers/kofra-api/cost-telemetry/storage-units.mjs';
import {
	prorateCalendarMonthFixedUsd,
	storageUnitRates
} from '../workers/kofra-api/cost-telemetry/unit-costs.mjs';

const fixtures = JSON.parse(
	readFileSync(new URL('./fixtures/cost-telemetry/cloudflare-day.json', import.meta.url))
);
const tag = (digit) => digit.repeat(32);
const scope = {
	accountId: tag('a'),
	apiWorker: 'fixture-api',
	consoleWorker: 'fixture-console',
	storageWorker: 'fixture-storage',
	databaseId: '11111111-1111-1111-1111-111111111111',
	safetyBucket: 'fixture-safety',
	cacheBucket: 'fixture-cache',
	queues: [tag('2')],
	permitGate: tag('3'),
	analyticsDataset: 'fixture_metrics',
	hyperdrive: [tag('4'), tag('5')],
	planetScaleUsdPerMonth: 24,
	storageBackendUsdPerMonth: 6,
	managedStorageCoversScope: true
};
const first = '2026-11-01';
const second = '2026-11-02';
const now = Date.parse('2026-11-03T02:15:00Z');
const reportPath = 'https://api.example.com/internal/cost/v1/report';

function setup(t) {
	const sql = new DatabaseSync(':memory:');
	t.after(() => sql.close());
	for (const file of readdirSync('migrations')
		.filter((file) => file.endsWith('.sql'))
		.sort()) {
		sql.exec(readFileSync(`migrations/${file}`, 'utf8'));
	}
	sql.exec(readFileSync('migrations/pending/cost-telemetry/0007_cost_telemetry.sql', 'utf8'));
	const db = {
		prepare: (statement) => ({
			bind: (...params) => {
				const query = sql.prepare(statement);
				const bindings = Object.fromEntries(params.map((value, i) => [`?${i + 1}`, value]));
				return {
					all: async () => ({ results: query.all(bindings) }),
					run: async () => query.run(bindings)
				};
			}
		}),
		batch: async (statements) => {
			sql.exec('BEGIN');
			try {
				const results = await Promise.all(statements.map((statement) => statement.all()));
				sql.exec('COMMIT');
				return results;
			} catch (error) {
				sql.exec('ROLLBACK');
				throw error;
			}
		}
	};
	return {
		sql,
		env: {
			DB: db,
			COST_TELEMETRY_ENABLED: 'true',
			COST_TELEMETRY_SCOPE: JSON.stringify(scope),
			COST_TELEMETRY_ANALYTICS_TOKEN: 'fixture-token-never-used-outside-tests'
		}
	};
}

function abortedBodyResponse() {
	return new Response(
		new ReadableStream({
			start(controller) {
				controller.enqueue(new TextEncoder().encode('{"data":'));
			},
			pull(controller) {
				controller.error(new DOMException('synthetic-body-secret timeout', 'TimeoutError'));
			}
		}),
		{ status: 200, headers: { 'Content-Type': 'application/json' } }
	);
}

function cloudflare(env, outcome = () => null) {
	const { accountId } = JSON.parse(env.COST_TELEMETRY_SCOPE);
	return async (url, options) => {
		assert.equal(options.method, 'POST');
		assert.equal(options.redirect, 'manual');
		assert.equal(options.signal, undefined);
		assert.equal(options.headers.Authorization, 'Bearer ' + env.COST_TELEMETRY_ANALYTICS_TOKEN);
		if (url.endsWith('/analytics_engine/sql')) {
			assert.equal(options.headers['Content-Type'], 'text/plain');
			assert.equal(
				url,
				`https://api.cloudflare.com/client/v4/accounts/${accountId}/analytics_engine/sql`
			);
			const day = /timestamp >= toDateTime\('(\d{4}-\d{2}-\d{2}) /.exec(options.body)[1];
			const streamed = options.body.includes("index1 = 'get.body.v1'");
			if (streamed) {
				assert.match(options.body, /SUM\(_sample_interval \* double1\)/);
				assert.doesNotMatch(options.body, /double4|double5/);
			} else {
				assert.match(options.body, /SUM\(_sample_interval \* double5 \* double4\)/);
				assert.match(
					options.body,
					/AND blob1 = 'req' AND blob2 = 'GET' AND blob3 = '2xx' AND blob4 = 's3'/
				);
			}
			const key = streamed ? 'streamedDownloads' : 'downloads';
			const result = outcome(key, day);
			if (result === 'request') throw new Error('Private outbound request failed');
			if (result === 'mid_body_abort') return abortedBodyResponse();
			if (result === 'empty')
				return Response.json({ data: [{ points: '0', bytes: null }], rows: 1 });
			if (result === 'zero') return Response.json({ data: [{ points: '1', bytes: 0 }], rows: 1 });
			if (result) return new Response(null, { status: 503 });
			return Response.json(fixtures[key]);
		}
		assert.equal(url, 'https://api.cloudflare.com/client/v4/graphql');
		assert.equal(options.headers['Content-Type'], 'application/json');
		const { query, variables } = JSON.parse(options.body);
		assert.equal(variables.account, accountId);
		const key = Object.keys(datasets).find((name) => query.includes(datasets[name].name + '('));
		assert.ok(key, query);
		const result = outcome(key, variables.day);
		if (result === 'request') throw new Error('Private outbound request failed');
		if (result === 'mid_body_abort') return abortedBodyResponse();
		if (result === 'empty')
			return Response.json({ data: { viewer: { accounts: [{ usage: [] }] } } });
		if (result) return Response.json({ ...fixtures[key], errors: [{ message: 'provider error' }] });
		return Response.json(fixtures[key]);
	};
}

test('disabled telemetry makes no D1 calls and no network requests', async () => {
	let attempts = 0;
	const fetcher = () => {
		attempts++;
	};
	for (const flag of [undefined, 'false', 'off']) {
		const env = {
			COST_TELEMETRY_ENABLED: flag,
			get DB() {
				attempts++;
				return null;
			}
		};
		await collect(now, env, fetcher);
		const response = await serveCostReport(new Request(reportPath), env, now);
		assert.equal(response.status, 404);
		assert.equal(response.headers.get('cache-control'), 'no-store');
	}
	assert.equal(attempts, 0);
});

test('normalizes recorded analytics by role and refuses truncated or partial envelopes', () => {
	const measured = Object.fromEntries(
		Object.entries(datasets).map(([key, dataset]) => [
			key,
			normalize(fixtures[key], dataset, parseScope(JSON.stringify(scope)))
		])
	);
	assert.deepEqual(measured.workers.resources.api, {
		workerRequests: 1440,
		workerCpuMs: 4085,
		cronInvocations: 1440,
		cronCpuMs: 4000,
		fetchInvocations: 17
	});
	assert.equal(measured.workers.maxSampleInterval, 10);
	assert.equal(measured.workers.resources.console.workerRequests, 30);
	assert.equal(measured.workers.resources.console.workerCpuMs, 200);
	assert.equal(measured.d1.resources.api.d1RowsRead, 12000);
	assert.equal(measured.d1.account.d1RowsRead, 20000);
	assert.deepEqual(measured.r2Operations.resources, {
		safety: { r2StandardClassA: 2000 },
		cache: {
			r2StandardClassB: 3000,
			r2StandardGetRequests: 3000,
			r2StandardGetResponseBytes: 10000000000
		}
	});
	assert.equal(measured.r2Storage.resources.safety.r2StandardGbMonth, 20);
	assert.equal(measured.queues.resources.storage.queueOperations, 1500);
	assert.equal(measured.doCompute.resources.storage.doDurationGbSeconds, 0.125);
	assert.equal(measured.analytics.resources.storage.analyticsPoints, 650);
	assert.equal(measured.hyperdrive.resources.storage.hyperdriveQueries, 4545);
	assert.ok(!JSON.stringify(measured).includes('fixture-'));

	assert.throws(() =>
		normalize({ ...fixtures.d1, errors: [{ message: 'partial' }] }, datasets.d1, scope)
	);
	const group = fixtures.d1.data.viewer.accounts[0].usage[0];
	assert.throws(() =>
		normalize(
			{ data: { viewer: { accounts: [{ usage: Array(10000).fill(group) }] } } },
			datasets.d1,
			scope
		)
	);
});

test('only storage class may be null in an analytics dimension', () => {
	const normalizeDimensions = (dimensions) =>
		normalize(
			{
				data: {
					viewer: { accounts: [{ usage: [{ dimensions, sum: { requests: 2 } }] }] }
				}
			},
			datasets.r2Operations,
			scope
		);
	const dimensions = { bucketName: scope.cacheBucket, actionType: 'GetObject', storageClass: null };
	assert.deepEqual(normalizeDimensions(dimensions).resources, {
		cache: { r2UnclassifiedRequests: 2 }
	});
	for (const invalid of [
		{ ...dimensions, bucketName: null },
		{ ...dimensions, actionType: 1 },
		{ ...dimensions, storageClass: undefined }
	]) {
		assert.throws(() => normalizeDimensions(invalid), /analytics dimension/);
	}
});

test('refuses a provider redirect without resending the token', async () => {
	let calls = 0;
	await assert.rejects(
		measure(datasets.workers, scope, 'fixture', second, (_url, options) => {
			calls++;
			assert.equal(options.redirect, 'manual');
			return Response.redirect('https://redirect.example.com');
		}),
		/analytics HTTP/
	);
	assert.equal(calls, 1);
});

test('download analytics only interpolate validated dataset, account and date', async () => {
	const fetcher = () => assert.fail('unexpected network request');
	for (const [input, day] of [
		[{ ...scope, analyticsDataset: 'fixture.other' }, second],
		[{ ...scope, accountId: 'untrusted/account' }, second],
		[scope, '2026-11-31']
	]) {
		for (const dataset of ['downloads', 'streamedDownloads']) {
			await assert.rejects(
				measureDownloads(input, 'fixture', day, dataset, fetcher),
				/download scope/
			);
		}
	}
});

test('retries missing days without duplicating totals or erasing previous snapshots', async (t) => {
	const { sql, env } = setup(t);
	let clock = now;
	t.mock.method(Date, 'now', () => clock);
	t.mock.method(console, 'error', () => {});
	await collect(
		now,
		env,
		cloudflare(env, (key, day) => key === 'queues' && day === second)
	);
	assert.equal(sql.prepare('SELECT COUNT(*) AS n FROM cost_analytics_days').get().n, 38);
	const original = sql
		.prepare(
			"SELECT observed_at, usage FROM cost_analytics_days WHERE day = ? AND dataset = 'workers'"
		)
		.get(second);
	await collect(now + 3_600_000, env, cloudflare(env));
	assert.equal(sql.prepare('SELECT COUNT(*) AS n FROM cost_analytics_days').get().n, 39);
	clock += 10;
	await collect(
		now,
		env,
		cloudflare(env, (key) => key === 'workers')
	);
	await collect(
		now,
		env,
		cloudflare(env, (key) => (key === 'workers' ? 'empty' : null))
	);
	assert.deepEqual(
		sql
			.prepare(
				"SELECT observed_at, usage FROM cost_analytics_days WHERE day = ? AND dataset = 'workers'"
			)
			.get(second),
		original
	);
	assert.equal(sql.prepare('SELECT COUNT(*) AS n FROM cost_analytics_days').get().n, 39);
});

test('late analytics responses cannot overwrite a newer collection or affect another account', async (t) => {
	const { env } = setup(t);
	const other = setup(t).env;
	other.COST_TELEMETRY_SCOPE = JSON.stringify({ ...scope, accountId: tag('b') });
	other.COST_TELEMETRY_ANALYTICS_TOKEN = 'another-synthetic-fixture-token';
	let clock = now;
	t.mock.method(Date, 'now', () => clock);
	const started = Promise.withResolvers();
	const resume = Promise.withResolvers();
	const answer = cloudflare(env);
	const late = collect(now, env, async (url, init) => {
		started.resolve(true);
		await resume.promise;
		return answer(url, init);
	});
	assert.equal(
		await Promise.race([started.promise, late.then(() => false)]),
		true,
		'collection finished before starting the delayed request'
	);
	clock++;
	await Promise.all([
		collect(
			now,
			env,
			cloudflare(env, (key) => (['queues', 'downloads'].includes(key) ? 'empty' : null))
		),
		collect(now, other, cloudflare(other))
	]);
	resume.resolve();
	await late;
	const report = async (account) =>
		(await serveCostReport(new Request(reportPath + '?day=' + second), account, now)).json();
	const newer = await report(env);
	const separate = await report(other);
	assert.equal(newer.lines.queueOperations.projectQuantity, 0);
	assert.equal(newer.downloads.sampledResponseGb, 0);
	assert.ok(separate.lines.queueOperations.projectQuantity > 0);
	assert.ok(separate.downloads.sampledResponseGb > 0);
});

test('the collector reaches both analytics interfaces through the private bridge', async (t) => {
	// Node cannot tell which requests survive the Worker Loader RPC; workerd can.
	const worker = createRequire(new URL('../workers/kofra-api/package.json', import.meta.url));
	const { Miniflare } = await import(
		pathToFileURL(createRequire(worker.resolve('wrangler')).resolve('miniflare'))
	);
	const env = setup(t).env;
	const answer = cloudflare(env);
	const outbound = [];
	const source = (path) =>
		readFileSync(new URL(`../workers/kofra-api/${path}`, import.meta.url), 'utf8');
	const modules = {
		'main.mjs': {
			type: 'esm',
			// The scheduled handler in entry.mjs, without the Rust build.
			contents: `import { collect } from './cost-telemetry/runtime.mjs';
				import { privateFetch } from './private-fetch.mjs';
				export default { async fetch(request, env) {
					const at = Number(new URL(request.url).searchParams.get('at'));
					await collect(at, env, (url, init) => privateFetch(env, new Request(url, init)));
					return new Response(null, { status: 204 });
				} };`
		},
		'private-fetch.mjs': { type: 'esm', contents: source('private-fetch.mjs') },
		'cost-telemetry/prices.json': { type: 'json', contents: source('cost-telemetry/prices.json') }
	};
	for (const file of readdirSync(new URL('../workers/kofra-api/cost-telemetry', import.meta.url)))
		if (file.endsWith('.mjs'))
			modules[`cost-telemetry/${file}`] = {
				type: 'esm',
				contents: source(`cost-telemetry/${file}`)
			};
	const mf = new Miniflare({
		workers: [
			{
				config: {
					name: 'collector',
					compatibilityDate: /compatibility_date: '(.+)'/.exec(
						readFileSync('tools/release/deploy.mjs', 'utf8')
					)[1],
					manifest: { mainModule: 'main.mjs', modulesRoot: '/', modules },
					env: {
						DB: { type: 'd1', id: 'DB' },
						PRIVATE_FETCH: { type: 'worker-loader' },
						API_VERSION: { type: 'version-metadata' },
						...Object.fromEntries(
							[
								'COST_TELEMETRY_ENABLED',
								'COST_TELEMETRY_SCOPE',
								'COST_TELEMETRY_ANALYTICS_TOKEN'
							].map((name) => [name, { type: 'text', value: env[name] }])
						),
						KOFRA_ENV: { type: 'text', value: 'production' }
					}
				},
				dev: {
					outboundService: {
						type: 'fetcher',
						handler: async (request) => {
							outbound.push(new URL(request.url).hostname);
							return answer(request.url, {
								method: request.method,
								redirect: 'manual',
								headers: {
									Authorization: request.headers.get('Authorization'),
									'Content-Type': request.headers.get('Content-Type')
								},
								body: await request.text()
							});
						}
					}
				}
			}
		],
		logRequests: false
	});
	t.after(() => mf.dispose());
	const db = await mf.getD1Database('DB');
	await db
		.prepare(
			readFileSync('migrations/pending/cost-telemetry/0007_cost_telemetry.sql', 'utf8').split(
				';'
			)[0]
		)
		.run();
	const response = await mf.dispatchFetch(`http://collector/?at=${now + 3_600_000}`);
	assert.equal(response.status, 204);
	const { results } = await db
		.prepare('SELECT day, COUNT(*) AS sources FROM cost_analytics_days GROUP BY day ORDER BY day')
		.all();
	assert.deepEqual(results, [
		{ day: '2026-10-31', sources: 13 },
		{ day: first, sources: 13 },
		{ day: second, sources: 13 }
	]);
	assert.deepEqual(outbound, Array(39).fill('api.cloudflare.com'));
});

test('a failed source names its stage without bodies or secrets', async (t) => {
	const sources = [...Object.keys(datasets), 'downloads', 'streamedDownloads'];
	const cases = [
		[
			'request',
			'request',
			() => async () => {
				throw new Error('Private outbound request failed');
			}
		],
		[
			'http_403',
			'http_403',
			() => async () =>
				Response.json({ errors: [{ message: 'synthetic-body-secret' }] }, { status: 403 })
		],
		[
			'rejected',
			'rejected',
			() => async () =>
				Response.json({ data: null, errors: [{ message: 'synthetic-body-secret' }] })
		],
		['rejected mid-body abort', 'rejected', () => async () => abortedBodyResponse()],
		[
			'write',
			'write',
			(env, sql) => {
				sql.exec(`CREATE TRIGGER refuse BEFORE INSERT ON cost_analytics_days
				BEGIN SELECT RAISE(ABORT, 'synthetic write failure'); END`);
				return cloudflare(env);
			}
		]
	];
	for (const [label, stage, fetcher] of cases) {
		await t.test(label, async (t) => {
			const { sql, env } = setup(t);
			const error = t.mock.method(console, 'error', () => {});
			await collect(now + 3_600_000, env, fetcher(env, sql));
			const lines = error.mock.calls.map(({ arguments: line }) => line);
			assert.deepEqual(
				lines.toSorted(),
				sources
					.flatMap((key) => Array(3).fill(['cost telemetry: dataset unavailable', key, stage]))
					.toSorted()
			);
			assert.doesNotMatch(JSON.stringify(lines), /synthetic-body-secret|fixture-token/);
			assert.equal(sql.prepare('SELECT COUNT(*) AS n FROM cost_analytics_days').get().n, 0);
		});
	}
});

test('measured zero is stored and reported separately from failed reads across both interfaces', async (t) => {
	const { sql, env } = setup(t);
	const error = t.mock.method(console, 'error', () => {});
	const report = async (query) =>
		(await serveCostReport(new Request(reportPath + query), env, now)).json();
	await collect(
		now,
		env,
		cloudflare(env, (key, day) => {
			if (day === '2026-10-31' && key === 'streamedDownloads') return 'empty';
			if (day === first && key === 'queues') return 'empty';
			if (day === first && key === 'downloads') return 'empty';
			if (day === first && key === 'streamedDownloads') return 'zero';
			if (day === second && key === 'queues') return 'request';
			if (day === second && key === 'downloads') return 'http_503';
			if (day === second && key === 'streamedDownloads') return 'mid_body_abort';
			return null;
		})
	);
	assert.deepEqual(error.mock.calls.map(({ arguments: line }) => line).toSorted(), [
		['cost telemetry: dataset unavailable', 'downloads', 'http_503'],
		['cost telemetry: dataset unavailable', 'queues', 'request'],
		['cost telemetry: dataset unavailable', 'streamedDownloads', 'rejected']
	]);
	const counts = sql
		.prepare('SELECT day, COUNT(*) AS sources FROM cost_analytics_days GROUP BY day ORDER BY day')
		.all();
	assert.deepEqual(counts.map(Object.values), [
		['2026-10-31', 12],
		[first, 13],
		[second, 10]
	]);
	const zeroDay = await report('?day=' + first);
	assert.deepEqual(zeroDay.analyticsCoverage.queues.missingDays, []);
	assert.deepEqual(zeroDay.analyticsCoverage.downloads.missingDays, []);
	assert.deepEqual(zeroDay.analyticsCoverage.streamedDownloads.missingDays, []);
	assert.equal(zeroDay.lines.queueOperations.projectQuantity, 0);
	assert.equal(zeroDay.lines.queueOperations.observedListUsd, 0);
	assert.ok(zeroDay.listUsd.activity > 0);
	assert.ok(zeroDay.listUsd.infrastructure > 0);
	assert.equal(zeroDay.downloads.sampledResponseGb, 0);
	assert.equal(zeroDay.downloads.streamedObjectGb, 0);
	assert.equal(zeroDay.downloads.streamedObjectSamplePoints, 1);
	const failedDay = await report('?day=' + second);
	assert.deepEqual(failedDay.analyticsCoverage.queues.missingDays, [second]);
	assert.deepEqual(failedDay.analyticsCoverage.downloads.missingDays, [second]);
	assert.deepEqual(failedDay.analyticsCoverage.streamedDownloads.missingDays, [second]);
	assert.equal(failedDay.listUsd.activity, null);
	assert.equal(failedDay.listUsd.infrastructure, null);
	assert.equal(failedDay.downloads.sampledResponseGb, null);
	assert.equal(failedDay.downloads.streamedObjectGb, null);
});

test('scheduled collection preserves the 15 second bridge timeout without caller AbortSignals', async (t) => {
	const { sql, env } = setup(t);
	const error = t.mock.method(console, 'error', () => {});
	const timers = [];
	const pendingTimeouts = new Set();
	const urls = [];
	const bridgeEnv = {
		API_VERSION: { id: 'fixture-version' },
		PRIVATE_FETCH: {
			get(id, configure) {
				assert.equal(id, 'kofra-api-outbound:fixture-version');
				const config = configure();
				return {
					getEntrypoint() {
						return {
							async send(request) {
								const { modules, mainModule, env: workerEnv } = await config;
								const source = modules[mainModule]
									.replace("import { WorkerEntrypoint } from 'cloudflare:workers';", '')
									.replace('export default class', '(class');
								const Worker = runInNewContext(`${source})`, {
									URL,
									AbortSignal: {
										timeout(ms) {
											const controller = new AbortController();
											timers.push(ms);
											pendingTimeouts.add(controller.signal);
											setImmediate(() =>
												controller.abort(new DOMException('synthetic timeout', 'TimeoutError'))
											);
											return controller.signal;
										}
									},
									fetch: (outbound, { signal }) => {
										urls.push(new URL(outbound.url).pathname);
										if (!pendingTimeouts.has(signal)) throw new Error('missing bridge timeout');
										return new Promise((_, reject) =>
											signal.addEventListener('abort', () => {
												pendingTimeouts.delete(signal);
												reject(signal.reason);
											})
										);
									},
									WorkerEntrypoint: class {
										env = workerEnv;
									}
								});
								return new Worker().send(request);
							}
						};
					}
				};
			}
		}
	};
	await collect(now + 3_600_000, env, (url, init) => {
		assert.equal(init.signal, undefined);
		return privateFetch(bridgeEnv, new Request(url, init));
	});
	const sources = [...Object.keys(datasets), 'downloads', 'streamedDownloads'];
	assert.equal(timers.length, 39);
	assert.equal(pendingTimeouts.size, 0, 'fetch must observe every bridge timeout');
	assert.ok(timers.every((ms) => ms === 15_000));
	assert.equal(urls.filter((path) => path === '/client/v4/graphql').length, 33);
	assert.equal(
		urls.filter((path) => path === `/client/v4/accounts/${scope.accountId}/analytics_engine/sql`)
			.length,
		6
	);
	assert.deepEqual(
		error.mock.calls.map(({ arguments: line }) => line).toSorted(),
		sources
			.flatMap((key) => Array(3).fill(['cost telemetry: dataset unavailable', key, 'request']))
			.toSorted()
	);
	assert.equal(sql.prepare('SELECT COUNT(*) AS n FROM cost_analytics_days').get().n, 0);
	const report = await (await serveCostReport(new Request(reportPath), env, now)).json();
	assert.equal(report.listUsd.infrastructure, null);
	assert.equal(report.downloads.sampledResponseGb, null);
	assert.equal(report.downloads.streamedObjectGb, null);
	for (const key of sources) {
		assert.deepEqual(report.analyticsCoverage[key].missingDays, [first, second], key);
	}
});

test('cost analytics bridge type contract rejects AbortSignal statically', () => {
	const tsc = createRequire(new URL('../sdk/typescript/package.json', import.meta.url)).resolve(
		'typescript/bin/tsc'
	);
	const configPath = fileURLToPath(
		new URL('../tools/tsconfig.cost-telemetry-bridge.json', import.meta.url)
	);
	execFileSync(process.execPath, [tsc, '-p', configPath], { encoding: 'utf8' });

	const scratch = mkdtempSync(join(tmpdir(), 'kofra-bridge-type-'));
	try {
		const analyticsPath = fileURLToPath(
			new URL('../workers/kofra-api/cost-telemetry/analytics.mjs', import.meta.url)
		);
		const probePath = join(scratch, 'negative-signal.mjs');
		const probeConfigPath = join(scratch, 'tsconfig.json');
		writeFileSync(
			probePath,
			`/** @typedef {import(${JSON.stringify(analyticsPath)}).BridgeRequestInit} BridgeRequestInit */\n` +
				`/** @type {BridgeRequestInit} */\n` +
				`export const invalidBridgeInit = {\n` +
				`\tmethod: 'POST',\n` +
				`\theaders: { Authorization: 'Bearer fixture', 'Content-Type': 'application/json' },\n` +
				`\tbody: '{}',\n` +
				`\tredirect: 'manual',\n` +
				`\tsignal: AbortSignal.timeout(15_000)\n` +
				`};\n`
		);
		writeFileSync(probeConfigPath, JSON.stringify({ extends: configPath, files: [probePath] }));
		const negative = spawnSync(process.execPath, [tsc, '-p', probeConfigPath], {
			encoding: 'utf8'
		});
		assert.notEqual(negative.status, 0, 'BridgeRequestInit must reject a supplied AbortSignal');
		assert.match(`${negative.stdout}\n${negative.stderr}`, /TS2322/);
	} finally {
		rmSync(scratch, { recursive: true, force: true });
	}
});

test('the collector refuses a caller signal before invoking the bridge', async (t) => {
	// Inject the original defect upstream of the runtime check without changing the Worker.
	const dir = mkdtempSync(join(tmpdir(), 'kofra-bridge-init-'));
	t.after(() => rmSync(dir, { recursive: true, force: true }));
	const source = new URL('../workers/kofra-api/cost-telemetry/', import.meta.url);
	for (const file of readdirSync(source)) {
		if (file.endsWith('.mjs') || file === 'prices.json')
			copyFileSync(new URL(file, source), join(dir, file));
	}
	const path = join(dir, 'analytics.mjs');
	const analytics = readFileSync(path, 'utf8');
	const unsafe = analytics.replace(
		'fetcher(url, init)',
		'fetcher(url, { ...init, signal: new AbortController().signal })'
	);
	assert.notEqual(unsafe, analytics);
	writeFileSync(path, unsafe);
	const { collect } = await import(pathToFileURL(join(dir, 'runtime.mjs')));
	const { env } = setup(t);
	const error = t.mock.method(console, 'error', () => {});
	const bridge = t.mock.fn();
	const sources = [...Object.keys(datasets), 'downloads', 'streamedDownloads'];
	await collect(now, env, bridge);
	assert.equal(bridge.mock.callCount(), 0);
	assert.deepEqual(
		error.mock.calls.map(({ arguments: line }) => line).toSorted(),
		sources
			.flatMap((key) => Array(3).fill(['cost telemetry: dataset unavailable', key, 'request']))
			.toSorted()
	);
});

test('lint rejects caller signals up to entry and limits direct calls in the collector', async () => {
	const eslint = new ESLint();
	const forbidden = async (file, source) => {
		const [result] = await eslint.lintText(source, { filePath: 'workers/kofra-api/' + file });
		return result.messages.some(({ ruleId }) => ruleId === 'no-restricted-syntax');
	};
	for (const file of ['entry.mjs', 'cost-telemetry/analytics.mjs', 'cost-telemetry/runtime.mjs']) {
		for (const code of [
			'AbortSignal.timeout(15000)',
			'new AbortController()',
			'({ signal: undefined })',
			'({ "signal": null })'
		]) {
			assert.ok(await forbidden(file, code), file + ' allowed ' + code);
		}
		for (const code of ['fetch(url)', 'globalThis.fetch(url)', 'fetcher(url, init)']) {
			assert.equal(await forbidden(file, code), file !== 'entry.mjs', file + ' ' + code);
		}
	}
	assert.equal(
		await forbidden('private-fetch.mjs', 'fetch(url, { signal: AbortSignal.timeout(15000) })'),
		false
	);
});

test('the deployed spend-alert off setting skips the report during the daily refresh', async (t) => {
	const { sql, env } = setup(t);
	const batch = t.mock.method(env.DB, 'batch');
	env.SPEND_ALERT_OWNER_EMAIL = 'off';
	env.SPEND_COLLECTED_REVENUE_MTD = 'off';
	await collect(now, env, cloudflare(env));
	assert.equal(sql.prepare('SELECT COUNT(*) AS n FROM cost_analytics_days').get().n, 39);
	assert.equal(batch.mock.callCount(), 1);
});

test('keeps declared lengths separate and retries days without streamed observations', async (t) => {
	const { env } = setup(t);
	let clock = now;
	t.mock.method(Date, 'now', () => clock);
	const error = t.mock.method(console, 'error', () => {});
	const report = async (query = '') =>
		(await serveCostReport(new Request(reportPath + query), env, now)).json();
	await collect(
		now,
		env,
		cloudflare(env, (key, day) => (key === 'streamedDownloads' && day === first ? 'empty' : null))
	);
	const partial = await report();
	assert.deepEqual(partial.analyticsCoverage.streamedDownloads.missingDays, [first]);
	assert.equal(partial.downloads.sampledResponseGb, 8);
	assert.equal(partial.downloads.streamedObjectGb, null);
	assert.equal(partial.downloads.r2BucketGetUsdPerStreamedGb, null);
	clock += 3_600_000;
	await collect(
		clock,
		env,
		cloudflare(env, (key, day) => (key === 'streamedDownloads' && day === first ? 'zero' : null))
	);
	const zero = await report('?day=' + first);
	assert.equal(zero.downloads.streamedObjectGb, 0);
	assert.equal(zero.downloads.streamedObjectSamplePoints, 1);
	assert.equal(zero.downloads.r2BucketGetUsdPerStreamedGb, null);
	clock += 100;
	await collect(
		now,
		env,
		cloudflare(env, (key) => key === 'streamedDownloads' && 'empty')
	);
	const refreshed = await report();
	assert.deepEqual(refreshed.analyticsCoverage.streamedDownloads.missingDays, []);
	assert.equal(refreshed.downloads.streamedObjectGb, 1.5);
	assert.equal(refreshed.downloads.streamedObjectSamplePoints, 31);
	assert.equal(error.mock.callCount(), 0);
});

test('workspace sample batches converge on duplicate cursors and an empty population', async (t) => {
	const { sql, env } = setup(t);
	const sampleSql = (file) =>
		readFileSync(
			new URL(`../workers/kofra-api/src/cost_samples/${file}.sql`, import.meta.url),
			'utf8'
		);
	const insert = env.DB.prepare(sampleSql('insert'));
	const advance = env.DB.prepare(sampleSql('advance'));
	const applyPage = (
		day,
		cursor,
		last,
		createdAt,
		samples,
		finished,
		expected = Object.keys(samples).length
	) => {
		const sizes = Object.values(samples);
		return env.DB.batch([
			insert.bind(day, now, JSON.stringify(samples), cursor),
			advance.bind(
				day,
				last,
				createdAt,
				expected,
				sizes.length,
				sizes.reduce((sum, bytes) => sum + bytes, 0),
				finished,
				cursor
			)
		]);
	};
	sql.exec(`INSERT INTO api_workspaces (id, tenant_id, state, created_at) VALUES
		('ws_fixture', 't_fixture', 'active', 15), ('ws_other', 't_other', 'active', 15)`);

	await applyPage(first, '', 'ws_fixture', 15, { ws_fixture: 12 }, 0);
	await applyPage(first, '', 'ws_fixture', 15, { ws_fixture: 120 }, 0);
	await applyPage(first, 'ws_fixture', 'ws_other', 15, { ws_other: 18 }, 1);
	await applyPage(first, 'ws_fixture', 'ws_other', 15, { ws_other: 180 }, 1);
	await applyPage(second, '', '', 0, {}, 1);
	await applyPage(second, '', '', 0, {}, 1);
	await applyPage('2026-11-03', '', 'ws_other', 15, { ws_fixture: 12 }, 1, 2);

	const coverage = sql
		.prepare(
			'SELECT expected, observed, stored_bytes, complete FROM cost_workspace_coverage ORDER BY day'
		)
		.all();
	assert.deepEqual(coverage.map(Object.values), [
		[2, 2, 30, 1],
		[0, 0, 0, 1],
		[2, 1, 12, 0]
	]);
	assert.deepEqual(
		sql
			.prepare('SELECT stored_bytes FROM cost_workspace_days WHERE day = ? ORDER BY workspace_id')
			.all(first)
			.map(Object.values),
		[[12], [18]]
	);
});

test('reports marginal and list costs and allocates only covered storage', async (t) => {
	const { sql, env } = setup(t);
	await collect(now, env, cloudflare(env));
	sql.exec(`INSERT INTO api_workspaces (id, tenant_id, state, created_at) VALUES
		('ws_fixture', 't_fixture', 'active', 0), ('ws_other', 't_other', 'active', 0)`);
	for (const day of [first, second]) {
		sql
			.prepare('INSERT INTO cost_workspace_coverage VALUES (?, ?, ?, ?, ?, ?, ?, ?)')
			.run(day, 'ws_other', 0, 2, 2, 300e9, 1, 1);
		const insert = sql.prepare('INSERT INTO cost_workspace_days VALUES (?, ?, ?, ?)');
		insert.run(day, 'ws_fixture', now, 100e9);
		insert.run(day, 'ws_other', now, 200e9);
	}
	const response = await serveCostReport(
		new Request(reportPath + '?workspace=ws_fixture'),
		env,
		now
	);
	assert.equal(response.status, 200);
	const report = await response.json();
	assert.equal(report.lines.r2StandardGbMonth.projectQuantity, 42);
	assert.equal(report.lines.r2StandardGbMonth.projectMarginalUsd, 0.48);
	assert.equal(report.lines.r2StandardClassA.projectMarginalUsd, 4.5);
	assert.equal(report.lines.analyticsPoints.observedListUsd, 0);
	assert.equal(report.lines.hyperdriveQueries.observedListUsd, 0);
	assert.equal(report.invocations.apiCron, 2880);
	assert.equal(report.invocations.storageFetch, 20000);
	assert.equal(report.unitCosts.r2UsdPerPhysicalGbMonth, 0.015);
	assert.equal(report.listUsd.planetScale, 1.6);
	assert.equal(report.listUsd.storageBackend, 0.4);
	assert.equal(
		report.listUsd.infrastructureWithStorageBackend,
		report.listUsd.infrastructure + 0.4
	);
	assert.equal(report.marginalUsd.storage, 0.48);
	assert.ok(Math.abs(report.marginalUsd.activity - 4.507482) < 1e-12);
	assert.ok(
		Math.abs(report.marginalUsd.infrastructure - (0.48 + 4.507482 + (29 * 2) / 30)) < 1e-12
	);
	assert.equal(
		report.marginalUsd.infrastructureWithStorageBackend,
		report.marginalUsd.infrastructure + 0.4
	);
	const bySource = report.unitCosts.activityUsdPerMillionStorageFetchesBySource;
	assert.deepEqual(Object.keys(bySource), ['workers', 'd1', 'r2', 'other']);
	assert.ok(Math.abs(bySource.workers - 1.58267) < 1e-12);
	assert.ok(Math.abs(bySource.d1 - 0.0352) < 1e-12);
	assert.ok(Math.abs(bySource.r2 - 1.008) < 1e-12);
	assert.ok(Math.abs(bySource.other - 0.06608445) < 1e-12);
	const sum = Object.values(bySource).reduce((total, cost) => total + cost, 0);
	assert.ok(Math.abs(report.unitCosts.activityUsdPerMillionStorageFetches - sum) < 1e-12);
	assert.ok(Math.abs(report.workspace.r2StorageAllocationUsd - 0.21) < 1e-9);
	assert.equal(report.workspace.requestAllocationUsd, null);
	const { storageRates, downloads } = report;
	assert.equal(downloads.sampledResponseGb, 8);
	assert.equal(downloads.responseSamplePoints, 160);
	assert.equal(downloads.streamedObjectGb, 3);
	assert.equal(downloads.streamedObjectSamplePoints, 60);
	assert.ok(Math.abs(downloads.r2BucketGetUsdPerStreamedGb - 0.00072) < 1e-12);
	assert.deepEqual(downloads.r2ReadRates.modeled, {
		basis: 'modeled',
		storageClass: 'Standard',
		assumedBytesPerGet: 16777216,
		classBRequestsPerGb: 1e9 / 16777216,
		egressUsdPerGb: 0,
		usdPerGb: (1e9 / 16777216) * 0.00000036,
		confidence95: null
	});
	assert.equal(downloads.r2ReadRates.measured.getObjectRequests, 6000);
	assert.equal(downloads.r2ReadRates.measured.responseGb, 20);
	assert.ok(Math.abs(downloads.r2ReadRates.measured.usdPerGb - 0.000108) < 1e-12);
	assert.deepEqual(downloads.readWorkerRate, { usdPerGb: null, confidence95: null, sampleSize: 0 });
	assert.equal(storageRates.basis.logicalStorageSource, 'workspace_samples');
	assert.equal(storageRates.fixedMonthlyUsd.total, 35);
	assert.ok(Math.abs(storageRates.variableR2UsdPerTbMonth.hotCache - 1.5) < 1e-9);
	assert.ok(Math.abs(storageRates.variableR2UsdPerTbMonth.safety - 30) < 1e-9);
	assert.deepEqual(
		storageRates.capacityCosts.map(({ storedTb }) => storedTb),
		[1, 10, 50, 100]
	);
	assert.ok(Math.abs(storageRates.capacityCosts[1].totalUsdPerTbMonth - 35) < 1e-9);

	const dayResponse = await serveCostReport(new Request(reportPath + '?day=' + second), env, now);
	const oneDay = await dayResponse.json();
	assert.equal(oneDay.lines.r2StandardGbMonth.projectMarginalUsd, null);
	assert.equal(oneDay.lines.r2StandardGbMonth.projectQuantity, 21);
	assert.equal(oneDay.listUsd.storageBackend, 0.2);
	const firstDay = await (
		await serveCostReport(new Request(reportPath + '?day=' + first), env, now)
	).json();
	assert.equal(firstDay.lines.r2StandardGbMonth.projectMarginalUsd, null);
	assert.deepEqual(firstDay.marginalUsd, {
		storage: null,
		activity: null,
		infrastructure: null,
		infrastructureWithStorageBackend: null
	});
	sql.prepare("DELETE FROM cost_analytics_days WHERE dataset IN ('analytics', 'hyperdrive')").run();
	const withoutUnbilled = await (await serveCostReport(new Request(reportPath), env, now)).json();
	assert.equal(withoutUnbilled.listUsd.activity, report.listUsd.activity);
	assert.deepEqual(withoutUnbilled.marginalUsd, report.marginalUsd);
	sql
		.prepare(
			`UPDATE cost_analytics_days SET usage = json_remove(usage, '$.getObjectVolumesIncluded')
		WHERE dataset = 'r2Operations' AND day = ?`
		)
		.run(first);
	const legacy = await (await serveCostReport(new Request(reportPath), env, now)).json();
	assert.equal(legacy.downloads.r2ReadRates.measured, null);
	assert.equal(legacy.downloads.r2BucketGetUsdPerStreamedGb, null);
	assert.equal(legacy.listUsd.activity, report.listUsd.activity);
	sql.prepare('DELETE FROM cost_workspace_coverage WHERE day = ?').run(second);
	sql.prepare("DELETE FROM cost_analytics_days WHERE day = ? AND dataset = 'queues'").run(second);
	const incomplete = await (
		await serveCostReport(new Request(reportPath + '?workspace=ws_fixture'), env, now)
	).json();
	assert.equal(incomplete.workspace.r2StorageAllocationUsd, null);
	assert.equal(incomplete.listUsd.infrastructure, null);
	assert.equal(incomplete.listUsd.storageBackend, 0.4);
	assert.equal(incomplete.listUsd.infrastructureWithStorageBackend, null);
	assert.deepEqual(incomplete.marginalUsd, {
		storage: report.marginalUsd.storage,
		activity: null,
		infrastructure: null,
		infrastructureWithStorageBackend: null
	});
	assert.equal(incomplete.unitCosts.activityUsdPerMillionStorageFetches, null);
	assert.deepEqual(incomplete.unitCosts.activityUsdPerMillionStorageFetchesBySource, {
		...bySource,
		other: null
	});
	assert.deepEqual(incomplete.analyticsCoverage.queues.missingDays, [second]);
	assert.equal(incomplete.storageRates.variableR2UsdPerTbMonth.total, null);
	assert.equal(incomplete.downloads.readWorkerRate.usdPerGb, null);

	env.COST_TELEMETRY_SCOPE = JSON.stringify({
		...scope,
		portfolioStorage: { storedTb: 2, observedOn: second }
	});
	const snapshot = await (await serveCostReport(new Request(reportPath), env, now)).json();
	assert.equal(snapshot.storageRates.basis.logicalStorageSource, 'portfolio_snapshot');
	assert.equal(snapshot.storageRates.basis.portfolioObservedOn, second);
	assert.ok(Math.abs(snapshot.storageRates.variableR2UsdPerTbMonth.total - 4.725) < 1e-9);
});

test('requires a covered positive fetch count for every activity rate', async (t) => {
	const { sql, env } = setup(t);
	await collect(now, env, cloudflare(env));
	const report = async () => (await serveCostReport(new Request(reportPath), env, now)).json();
	sql.prepare("DELETE FROM cost_analytics_days WHERE dataset = 'workers' AND day = ?").run(second);
	const unavailable = { workers: null, d1: null, r2: null, other: null };
	const partial = await report();
	assert.equal(partial.invocations.storageFetch, 10000);
	assert.deepEqual(partial.unitCosts.activityUsdPerMillionStorageFetchesBySource, unavailable);
	await collect(now, env, cloudflare(env));
	sql
		.prepare(
			`UPDATE cost_analytics_days
			SET usage = json_set(usage, '$.resources.storage.fetchInvocations', 0)
			WHERE dataset = 'workers'`
		)
		.run();
	const zero = await report();
	assert.equal(zero.invocations.storageFetch, 0);
	assert.deepEqual(zero.analyticsCoverage.workers.missingDays, []);
	assert.deepEqual(zero.unitCosts.activityUsdPerMillionStorageFetchesBySource, unavailable);
});

test('reports covered management costs with API cron included once', async (t) => {
	const { sql, env } = setup(t);
	const costs = async () => {
		const response = await serveCostReport(new Request(reportPath), env, now);
		assert.equal(response.status, 200);
		return (await response.json()).managementPlane.listUsd;
	};
	await collect(
		now,
		env,
		cloudflare(env, (dataset, day) => dataset === 'd1Storage' && day === second)
	);
	const incomplete = await costs();
	assert.equal(incomplete.d1Storage, null);
	assert.equal(incomplete.total, null);
	await collect(now, env, cloudflare(env));
	const complete = await costs();
	const expected = {
		apiWorker: 0.0010274,
		consoleWorker: 0.000026,
		d1Activity: 0.000704,
		d1Storage: 0.0006,
		apiCron: 0.001024,
		total: 0.0023574
	};
	for (const [component, usd] of Object.entries(expected)) {
		assert.ok(Math.abs(complete[component] - usd) < 1e-12, component);
		if (component !== 'd1Storage' && component !== 'total') {
			assert.equal(incomplete[component], complete[component]);
		}
	}
	sql
		.prepare(
			`UPDATE cost_analytics_days
			SET usage = json_remove(usage, '$.resources.api', '$.resources.console')
			WHERE dataset IN ('workers', 'd1', 'd1Storage')`
		)
		.run();
	const zero = Object.fromEntries(Object.keys(expected).map((component) => [component, 0]));
	assert.deepEqual(await costs(), zero);
});

test('uses 30 days for both R2 storage and its logical storage denominator', async (t) => {
	const { sql, env } = setup(t);
	sql.exec(
		"INSERT INTO api_workspaces (id, tenant_id, state, created_at) VALUES ('ws_fixture', 't_fixture', 'active', 0)"
	);
	const months = [
		{ month: '2026-02', calDays: 28, nextFirst: '2026-03-01' },
		{ month: '2028-02', calDays: 29, nextFirst: '2028-03-01' },
		{ month: '2026-11', calDays: 30, nextFirst: '2026-12-01' },
		{ month: '2026-12', calDays: 31, nextFirst: '2027-01-01' }
	];
	const normalizedByDataset = Object.fromEntries(
		Object.entries(datasets).map(([key, ds]) => [
			key,
			normalize(fixtures[key], ds, parseScope(JSON.stringify(scope)))
		])
	);
	const upsertAnalytics = sql.prepare(
		'INSERT OR REPLACE INTO cost_analytics_days (day, dataset, observed_at, row_count, usage) VALUES (?, ?, ?, ?, ?)'
	);
	const upsertCoverage = sql.prepare(
		'INSERT OR REPLACE INTO cost_workspace_coverage VALUES (?, ?, ?, ?, ?, ?, ?, ?)'
	);
	const upsertWorkspaceDay = sql.prepare(
		'INSERT OR REPLACE INTO cost_workspace_days VALUES (?, ?, ?, ?)'
	);
	const catalog = approvedCatalog(
		readFileSync(new URL('./fixtures/pricing/example-catalog.json', import.meta.url), 'utf8')
	);
	const baseMarginCosts = {
		COST_INGEST_PER_TB_USD: 0.2,
		COST_DOWNLOAD_PER_GB_USD: 0.00001,
		COST_WORKER_GET_PER_GB_USD: 0,
		COST_STRIPE_FEE_PCT: 0,
		COST_STRIPE_FEE_PER_PAYMENT_USD: 0
	};

	for (const { month, calDays, nextFirst } of months) {
		const reportTime = Date.parse(`${month}-03T02:15:00Z`);
		await collect(reportTime, env, cloudflare(env));
		for (const day of [`${month}-01`, `${month}-02`]) {
			upsertCoverage.run(day, 'ws_fixture', 0, 1, 1, 300e9, 1, 1);
			upsertWorkspaceDay.run(day, 'ws_fixture', reportTime, 150e9);
		}

		env.COST_TELEMETRY_SCOPE = JSON.stringify(scope);
		const sampled = await (
			await serveCostReport(new Request(`${reportPath}?workspace=ws_fixture`), env, reportTime)
		).json();
		assert.equal(sampled.storageRates.basis.logicalTbMonths, 0.02);
		assert.ok(Math.abs(sampled.storageRates.variableR2UsdPerTbMonth.hotCache - 1.5) < 1e-9);
		assert.ok(Math.abs(sampled.storageRates.variableR2UsdPerTbMonth.safety - 30) < 1e-9);
		assert.ok(Math.abs(sampled.storageRates.variableR2UsdPerTbMonth.total - 31.5) < 1e-9);
		assert.equal(sampled.workspace.observedGbMonths, 10);
		assert.ok(Math.abs(sampled.workspace.r2StorageAllocationUsd - 0.315) < 1e-9);
		assert.equal(sampled.listUsd.workersBase, 10 / calDays);
		assert.equal(sampled.listUsd.planetScale, 48 / calDays);
		assert.equal(sampled.listUsd.storageBackend, 12 / calDays);

		const singleDay = await (
			await serveCostReport(new Request(`${reportPath}?day=${month}-02`), env, reportTime)
		).json();
		assert.equal(singleDay.storageRates.basis.logicalTbMonths, 0.01);
		assert.ok(Math.abs(singleDay.storageRates.variableR2UsdPerTbMonth.total - 31.5) < 1e-9);
		assert.equal(singleDay.listUsd.planetScale, 24 / calDays);

		env.COST_TELEMETRY_SCOPE = JSON.stringify({
			...scope,
			managedStorageCoversScope: false,
			portfolioStorage: { storedTb: 2, observedOn: `${month}-02` }
		});
		const snapshot = await (await serveCostReport(new Request(reportPath), env, reportTime)).json();
		assert.equal(snapshot.storageRates.basis.logicalTbMonths, 4 / 30);
		assert.ok(Math.abs(snapshot.storageRates.variableR2UsdPerTbMonth.total - 4.725) < 1e-9);

		const fullNow = Date.parse(`${nextFirst}T02:15:00Z`);
		for (let d = 1; d <= calDays; d++) {
			const day = `${month}-${String(d).padStart(2, '0')}`;
			for (const [key, usage] of Object.entries(normalizedByDataset)) {
				upsertAnalytics.run(day, key, fullNow, usage.rowCount, JSON.stringify(usage));
			}
			upsertCoverage.run(day, 'ws_fixture', 0, 1, 1, 300e9, 1, 1);
			upsertWorkspaceDay.run(day, 'ws_fixture', fullNow, 150e9);
		}
		env.COST_TELEMETRY_SCOPE = JSON.stringify(scope);
		const fullSampled = await (
			await serveCostReport(
				new Request(`${reportPath}?month=${month}&workspace=ws_fixture`),
				env,
				fullNow
			)
		).json();
		assert.ok(
			Math.abs(fullSampled.storageRates.basis.logicalTbMonths - (0.3 * calDays) / 30) < 1e-12
		);
		assert.ok(Math.abs(fullSampled.storageRates.variableR2UsdPerTbMonth.total - 31.5) < 1e-9);
		assert.ok(
			Math.abs(
				fullSampled.unitCosts.storageUsdPerManagedGbMonth -
					sampled.unitCosts.storageUsdPerManagedGbMonth
			) < 1e-9
		);
		assert.equal(fullSampled.listUsd.workersBase, 5);
		assert.equal(fullSampled.listUsd.planetScale, 24);
		assert.equal(fullSampled.listUsd.storageBackend, 6);

		env.COST_TELEMETRY_SCOPE = JSON.stringify({
			...scope,
			managedStorageCoversScope: false,
			portfolioStorage: { storedTb: 2, observedOn: `${month}-15` }
		});
		const fullSnapshot = await (
			await serveCostReport(new Request(`${reportPath}?month=${month}`), env, fullNow)
		).json();
		assert.ok(
			Math.abs(fullSnapshot.storageRates.basis.logicalTbMonths - (2 * calDays) / 30) < 1e-12
		);
		assert.ok(Math.abs(fullSnapshot.storageRates.variableR2UsdPerTbMonth.total - 4.725) < 1e-9);

		const scaledVarCost = fullSnapshot.storageRates.variableR2UsdPerTbMonth.total / 3;
		assert.doesNotThrow(() =>
			validateMargins(
				catalog,
				costPolicy({ ...baseMarginCosts, COST_VAR_PER_TB_MONTH_USD: scaledVarCost })
			)
		);
	}
});

test('storageUnitRates rejects unbranded numbers and forged storage objects', () => {
	const variable = { hotCache: 0.03, safety: 0.6 };
	const fromSamples = managedStorageFromDailySamples([
		{ stored_bytes: 300e9 },
		{ stored_bytes: 300e9 }
	]);
	const fromSnapshot = logicalStorageFromPortfolioSnapshot(2, 2);
	for (const bad of [
		0.02,
		4 / 28,
		0,
		{ tbMonths: 0.02 },
		{ [Symbol('Contracted30DayStorageTbMonths')]: true, tbMonths: 0.02 },
		{ ...fromSamples, tbMonths: (fromSamples.gbMonths * 30) / 28 / 1000 },
		Object.assign({}, fromSnapshot, { tbMonths: 4 / 28 }),
		Object.create(fromSamples, { tbMonths: { value: 4 / 28 } }),
		new Proxy(fromSamples, {
			get(target, prop, receiver) {
				return prop === 'tbMonths' ? 4 / 28 : Reflect.get(target, prop, receiver);
			}
		})
	]) {
		assert.throws(
			() => storageUnitRates(bad, variable, 6, 24),
			(err) => err instanceof TypeError && err.message.includes('storage-units.mjs')
		);
	}
	assert.throws(
		() => new fromSamples.constructor(Symbol('fake'), 4 / 28),
		(err) => err instanceof TypeError && err.message.includes('storage-units.mjs')
	);
	assert.equal(storageUnitRates(null, variable, 6, 24).variableR2UsdPerTbMonth.total, null);
	assert.ok(
		Math.abs(storageUnitRates(fromSamples, variable, 6, 24).variableR2UsdPerTbMonth.total - 31.5) <
			1e-9
	);
	assert.ok(
		Math.abs(
			storageUnitRates(fromSnapshot, variable, 6, 24).variableR2UsdPerTbMonth.total - 4.725
		) < 1e-9
	);

	assert.throws(
		() =>
			prorateCalendarMonthFixedUsd({
				calendarMonthDays: 27,
				dayCount: 1,
				planetScaleUsdPerMonth: 24,
				storageBackendUsdPerMonth: 6
			}),
		RangeError
	);
	assert.throws(
		() =>
			prorateCalendarMonthFixedUsd({
				calendarMonthDays: 28,
				dayCount: 29,
				planetScaleUsdPerMonth: 24,
				storageBackendUsdPerMonth: 6
			}),
		RangeError
	);
});

test('lint rule rejects calendar month length and raw 30-day storage arithmetic', () => {
	const linter = new Linter({ configType: 'flat' });
	const lint = (code, filename) =>
		linter.verify(
			code,
			[
				{
					files: ['**/*.mjs'],
					languageOptions: { ecmaVersion: 'latest', sourceType: 'module' },
					plugins: { kofra: { rules: { 'contracted-storage-units': contractedStorageUnitsRule } } },
					rules: { 'kofra/contracted-storage-units': 'error' }
				}
			],
			filename
		);

	for (const [filename, code, expected] of [
		[
			'workers/kofra-api/cost-telemetry/report.mjs',
			'const logicalTbMonths = (managedGbMonths * 30) / monthDays / 1000;',
			/storage-units\.mjs|unit-costs\.mjs/
		],
		[
			'workers/kofra-api/cost-telemetry/report.mjs',
			'const logicalTbMonths = (portfolio.storedTb * days.length) / monthDays;',
			/storage-units\.mjs|unit-costs\.mjs/
		],
		[
			'workers/kofra-api/cost-telemetry/analytics.mjs',
			'const GB_MONTH = 30e9; const x = max.payloadSize / GB_MONTH;',
			/storage-units\.mjs/
		],
		[
			'workers/kofra-api/cost-telemetry/runtime.mjs',
			'buildReport({ month, bounds, monthDays: 28 });',
			/prorateCalendarMonthFixedUsd/
		],
		[
			'workers/kofra-api/cost-telemetry/report.mjs',
			'storageUnitRates(managedGbMonths / 1000, variableStorageUsd, 6, 24);',
			/storage-units\.mjs/
		],
		[
			'workers/kofra-api/cost-telemetry/storage-units.mjs',
			'const next = new Date(0); next.setUTCMonth(1);',
			/calendar month length/
		]
	]) {
		const messages = lint(code, filename);
		assert.ok(messages.length > 0, `expected lint error for ${filename}: ${code}`);
		assert.ok(
			messages.some((item) => expected.test(item.message)),
			`${filename}: ${messages.map((item) => item.message).join('; ')}`
		);
	}

	assert.deepEqual(
		lint(
			'const allocation = (r2Usd * workspaceGbMonths) / managedGbMonths;',
			'workers/kofra-api/cost-telemetry/report.mjs'
		),
		[]
	);
	assert.deepEqual(
		lint(
			'const GB_MONTH = 30e9; export const x = (bytes) => bytes / GB_MONTH;',
			'workers/kofra-api/cost-telemetry/storage-units.mjs'
		),
		[]
	);
});

test('period infrastructure costs distinguish an unknown backend fee from zero', async (t) => {
	const { env } = setup(t);
	await collect(now, env, cloudflare(env));
	const report = async (storageBackendUsdPerMonth) => {
		env.COST_TELEMETRY_SCOPE = JSON.stringify({ ...scope, storageBackendUsdPerMonth });
		const response = await serveCostReport(new Request(reportPath), env, now);
		assert.equal(response.status, 200);
		return response.json();
	};
	const unconfigured = await report(undefined);
	const knownZero = await report(0);
	assert.equal(unconfigured.listUsd.storageBackend, null);
	assert.equal(knownZero.listUsd.storageBackend, 0);
	for (const estimate of ['listUsd', 'marginalUsd']) {
		assert.ok(unconfigured[estimate].infrastructure > 0);
		assert.equal(unconfigured[estimate].infrastructureWithStorageBackend, null);
		assert.equal(
			knownZero[estimate].infrastructureWithStorageBackend,
			unconfigured[estimate].infrastructure
		);
	}
});

test('an unclassified account-wide R2 operation leaves marginal activity unavailable', async (t) => {
	const { sql, env } = setup(t);
	await collect(now, env, cloudflare(env));
	sql
		.prepare(
			`UPDATE cost_analytics_days
			SET usage = json_set(usage, '$.account.r2UnclassifiedRequests', 1)
			WHERE dataset = 'r2Operations' AND day = ?`
		)
		.run(second);
	const report = await (await serveCostReport(new Request(reportPath), env, now)).json();
	assert.ok(report.listUsd.infrastructureWithStorageBackend > 0);
	assert.equal(
		report.analyticsCoverage.r2Operations.marginalEstimateUnavailable,
		'unclassified_r2_operations'
	);
	assert.deepEqual(report.marginalUsd, {
		storage: 0.48,
		activity: null,
		infrastructure: null,
		infrastructureWithStorageBackend: null
	});
});

test('an unclassified account-wide R2 storage class leaves marginal storage unavailable', async (t) => {
	const { sql, env } = setup(t);
	await collect(now, env, cloudflare(env));
	sql
		.prepare(
			`UPDATE cost_analytics_days
			SET usage = json_set(usage, '$.account.r2UnclassifiedGbMonth', 1)
			WHERE dataset = 'r2Storage' AND day = ?`
		)
		.run(second);
	const report = await (await serveCostReport(new Request(reportPath), env, now)).json();
	assert.ok(report.listUsd.infrastructureWithStorageBackend > 0);
	assert.equal(
		report.analyticsCoverage.r2Storage.marginalEstimateUnavailable,
		'storage_class_or_minimum_duration'
	);
	assert.equal(report.marginalUsd.storage, null);
	assert.ok(report.marginalUsd.activity > 0);
	assert.equal(report.marginalUsd.infrastructure, null);
	assert.equal(report.marginalUsd.infrastructureWithStorageBackend, null);
});

test('prices R2 GET attempts on streamed days with no R2 response bytes', async (t) => {
	const { sql, env } = setup(t);
	await collect(now, env, cloudflare(env));
	const report = async () => (await serveCostReport(new Request(reportPath), env, now)).json();
	const change = sql.prepare(`UPDATE cost_analytics_days
		SET usage = json_set(usage, '$.resources.cache.r2StandardGetResponseBytes', 0)
		WHERE dataset = 'r2Operations'`);
	change.run();
	const { downloads } = await report();
	assert.equal(downloads.r2ReadRates.measured, null);
	assert.ok(Math.abs(downloads.r2BucketGetUsdPerStreamedGb - 0.00072) < 1e-12);
	sql
		.prepare(
			`UPDATE cost_analytics_days
		SET usage = json_set(usage, '$.resources.cache.r2StandardGetRequests', 0)
		WHERE dataset = 'r2Operations'`
		)
		.run();
	assert.equal((await report()).downloads.r2BucketGetUsdPerStreamedGb, 0);
});

test('read rates require paired GET samples from the selected period', async (t) => {
	const { env } = setup(t);
	const getSamples = Array.from({ length: 30 }, (_, i) => [1e9, i % 2 ? 10 : 30, 1]);
	const readRate = async (samples, observedOn = second) => {
		env.COST_TELEMETRY_SCOPE = JSON.stringify({
			...scope,
			downloadReadSample: { source: 'staging', observedOn, getSamples: samples }
		});
		const response = await serveCostReport(new Request(reportPath + '?day=' + second), env, now);
		assert.equal(response.status, 200);
		return (await response.json()).downloads.readWorkerRate;
	};
	const result = await readRate(getSamples);
	assert.equal(result.source, 'staging');
	assert.equal(result.sampleSize, 30);
	assert.ok(Math.abs(result.usdPerGb - 0.0000007) < 1e-14);
	assert.ok(result.confidence95.lower < result.usdPerGb);
	assert.ok(result.confidence95.upper > result.usdPerGb);
	assert.deepEqual(await readRate(getSamples.slice(0, 2)), {
		usdPerGb: null,
		confidence95: null,
		sampleSize: 2
	});
	assert.deepEqual(await readRate(getSamples, first), {
		usdPerGb: null,
		confidence95: null,
		sampleSize: 0
	});
});

test('the report rejects writes and ambiguous date queries before touching D1', async () => {
	const env = {
		COST_TELEMETRY_ENABLED: 'true',
		get DB() {
			return assert.fail('unexpected D1 access');
		}
	};
	assert.equal(
		(await serveCostReport(new Request(reportPath, { method: 'POST' }), env, now)).status,
		404
	);
	for (const query of [
		'month=2026-00',
		'day=2026-02-30',
		'day=2026-12-01',
		'day=2026-11-01&month=2026-11',
		'workspace=ws_a&workspace=ws_b'
	]) {
		assert.equal(
			(await serveCostReport(new Request(reportPath + '?' + query), env, now)).status,
			400,
			query
		);
	}
});
