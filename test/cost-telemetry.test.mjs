import assert from 'node:assert/strict';
import { readFileSync, readdirSync } from 'node:fs';
import { DatabaseSync } from 'node:sqlite';
import { test } from 'node:test';
import { datasets, normalize, parseScope } from '../workers/kofra-api/cost-telemetry/analytics.mjs';
import { collect, serveCostReport } from '../workers/kofra-api/cost-telemetry/runtime.mjs';

const fixtures = JSON.parse(
	readFileSync(new URL('./fixtures/cost-telemetry/cloudflare-day.json', import.meta.url))
);
const tag = (digit) => digit.repeat(32);
const scope = {
	accountId: tag('a'),
	apiWorker: 'fixture-api',
	storageWorker: 'fixture-storage',
	databaseId: '11111111-1111-1111-1111-111111111111',
	safetyBucket: 'fixture-safety',
	cacheBucket: 'fixture-cache',
	queues: [tag('2')],
	permitGate: tag('3'),
	analyticsDataset: 'fixture_metrics',
	hyperdrive: [tag('4'), tag('5')],
	planetScaleUsdPerMonth: 24,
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

function cloudflare(env, unavailable = () => false) {
	return async (url, options) => {
		assert.equal(url, 'https://api.cloudflare.com/client/v4/graphql');
		assert.equal(options.redirect, 'error');
		assert.equal(options.headers.Authorization, 'Bearer ' + env.COST_TELEMETRY_ANALYTICS_TOKEN);
		const { query, variables } = JSON.parse(options.body);
		assert.equal(variables.account, scope.accountId);
		const key = Object.keys(datasets).find((name) => query.includes(datasets[name].name + '('));
		assert.ok(key, query);
		return Response.json(
			unavailable(key, variables.day)
				? { ...fixtures[key], errors: [{ message: 'provider error' }] }
				: fixtures[key]
		);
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
	assert.equal(measured.d1.resources.api.d1RowsRead, 12000);
	assert.equal(measured.d1.account.d1RowsRead, 20000);
	assert.deepEqual(measured.r2Operations.resources, {
		safety: { r2StandardClassA: 2000 },
		cache: { r2StandardClassB: 3000 }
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

test('retries missing days without duplicating totals or erasing previous snapshots', async (t) => {
	const { sql, env } = setup(t);
	t.mock.method(console, 'error', () => {});
	await collect(
		now,
		env,
		cloudflare(env, (key, day) => key === 'queues' && day === second)
	);
	assert.equal(sql.prepare('SELECT COUNT(*) AS n FROM cost_analytics_days').get().n, 32);
	const original = sql
		.prepare(
			"SELECT observed_at, usage FROM cost_analytics_days WHERE day = ? AND dataset = 'workers'"
		)
		.get(second);
	await collect(now + 3_600_000, env, cloudflare(env));
	assert.equal(sql.prepare('SELECT COUNT(*) AS n FROM cost_analytics_days').get().n, 33);
	await collect(
		now,
		env,
		cloudflare(env, (key) => key === 'workers')
	);
	assert.deepEqual(
		sql
			.prepare(
				"SELECT observed_at, usage FROM cost_analytics_days WHERE day = ? AND dataset = 'workers'"
			)
			.get(second),
		original
	);
	assert.equal(sql.prepare('SELECT COUNT(*) AS n FROM cost_analytics_days').get().n, 33);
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
	assert.ok(report.unitCosts.activityUsdPerMillionStorageFetches > 0);
	assert.ok(Math.abs(report.workspace.r2StorageAllocationUsd - 0.21) < 1e-9);
	assert.equal(report.workspace.requestAllocationUsd, null);

	const dayResponse = await serveCostReport(new Request(reportPath + '?day=' + second), env, now);
	const oneDay = await dayResponse.json();
	assert.equal(oneDay.lines.r2StandardGbMonth.projectMarginalUsd, null);
	assert.equal(oneDay.lines.r2StandardGbMonth.projectQuantity, 21);
	sql.prepare('DELETE FROM cost_workspace_coverage WHERE day = ?').run(second);
	sql.prepare("DELETE FROM cost_analytics_days WHERE day = ? AND dataset = 'queues'").run(second);
	const incomplete = await (
		await serveCostReport(new Request(reportPath + '?workspace=ws_fixture'), env, now)
	).json();
	assert.equal(incomplete.workspace.r2StorageAllocationUsd, null);
	assert.equal(incomplete.listUsd.infrastructure, null);
	assert.equal(incomplete.unitCosts.activityUsdPerMillionStorageFetches, null);
	assert.deepEqual(incomplete.analyticsCoverage.queues.missingDays, [second]);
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
