import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import { test } from 'node:test';
import { fileURLToPath } from 'node:url';
import { apiLatencyReport } from '../tools/observability/api-latency-report.mjs';

const options = {
	account: '0'.repeat(32),
	token: 'test-token',
	worker: 'api-example',
	start: '2026-01-01T10:00:00Z',
	end: '2026-01-01T11:00:00Z'
};

function providerResult({ values = [20, 0, 204], sampleInterval = 1, abrLevel = 1 } = {}) {
	const [count] = values;
	return {
		success: true,
		result: {
			statistics: { abr_level: abrLevel },
			calculations: ['count', 'median(durationMs)', 'p95(durationMs)'].map(
				(calculation, index) => ({
					calculation,
					aggregates: [{ value: values[index], count, sampleInterval }]
				})
			)
		}
	};
}

test('queries only timed public responses and returns provider-weighted p50 and p95', async () => {
	const fetcher = async (url, init) => {
		assert.equal(
			new URL(url).pathname,
			`/client/v4/accounts/${options.account}/workers/observability/telemetry/query`
		);
		assert.equal(init.method, 'POST');
		assert.equal(init.redirect, 'error');
		assert.equal(init.headers.Authorization, 'Bearer test-token');
		const query = JSON.parse(init.body);
		assert.equal(query.dry, true);
		assert.equal(query.view, 'calculations');
		assert.equal(query.ignoreSeries, true);
		assert.deepEqual(query.timeframe, {
			from: Date.parse(options.start),
			to: Date.parse(options.end)
		});
		assert.deepEqual(query.parameters, {
			filters: [
				{ key: '$metadata.service', value: options.worker, type: 'string', operation: 'eq' },
				{ key: 'msg', value: 'request', type: 'string', operation: 'eq' },
				{ key: 'entry', value: 'public', type: 'string', operation: 'eq' },
				{ key: 'op', value: 'buckets.list', type: 'string', operation: 'eq' },
				{ key: 'durationMs', value: 0, type: 'number', operation: 'gte' }
			],
			calculations: [
				{ operator: 'count' },
				{ operator: 'median', key: 'durationMs', keyType: 'number' },
				{ operator: 'p95', key: 'durationMs', keyType: 'number' }
			]
		});
		return Response.json(providerResult({ sampleInterval: 2 }));
	};
	const { worker, start, end } = options;
	assert.deepEqual(await apiLatencyReport({ ...options, operation: 'buckets.list' }, fetcher), {
		worker,
		start,
		end,
		operation: 'buckets.list',
		timedResponses: 20,
		p50Ms: 0,
		p95Ms: 204,
		sampled: true
	});
});

test('returns null percentiles when Cloudflare reports zero observations', async () => {
	const response = providerResult({ values: [0, 0, 0], sampleInterval: 0 });
	const report = await apiLatencyReport(options, async () => Response.json(response));
	assert.equal(report.operation, null);
	assert.equal(report.timedResponses, 0);
	assert.equal(report.p50Ms, null);
	assert.equal(report.p95Ms, null);
	assert.equal(report.sampled, false);
});

test('reports query-level sampling even when the aggregate interval is one', async () => {
	const report = await apiLatencyReport(options, async () =>
		Response.json(providerResult({ abrLevel: 2 }))
	);
	assert.equal(report.sampled, true);
});

test('rejects malformed or inconsistent provider aggregates', async () => {
	for (const change of [
		(calculations) => calculations.pop(),
		(calculations) => (calculations[1].aggregates[0].value = -1),
		(calculations) => (calculations[2].aggregates[0].count = 0),
		(calculations) => (calculations[2].aggregates[0].count = 10),
		(calculations) => (calculations[0].aggregates[0].count = 10),
		(calculations) => (calculations[0].aggregates[0].groups = [{ value: 'unexpected' }])
	]) {
		const response = providerResult();
		change(response.result.calculations);
		await assert.rejects(
			apiLatencyReport(options, async () => Response.json(response)),
			/latency aggregates/
		);
	}
});

test('rejects invalid labels and windows before contacting Cloudflare', async () => {
	const fetcher = () => assert.fail('invalid input reached Cloudflare');
	for (const invalid of [
		{ operation: '/v1/buckets/example' },
		{ worker: 'api.example.com' },
		{ start: '2026-02-31T10:00:00Z' },
		{ end: options.start },
		{ end: '2026-01-02T10:00:01Z' }
	]) {
		await assert.rejects(apiLatencyReport({ ...options, ...invalid }, fetcher));
	}
});

test('provider and network errors omit response contents and request credentials', async () => {
	await assert.rejects(
		apiLatencyReport(options, async () => new Response('private provider text', { status: 403 })),
		{ message: 'Workers Observability request failed (HTTP 403)' }
	);
	await assert.rejects(
		apiLatencyReport(options, async () => {
			throw new Error(options.token);
		}),
		{ message: 'Could not reach Workers Observability' }
	);
});

test('direct CLI invocation with missing arguments prints usage and fails', () => {
	const script = fileURLToPath(
		new URL('../tools/observability/api-latency-report.mjs', import.meta.url)
	);
	const result = spawnSync(process.execPath, [script], { encoding: 'utf8' });
	assert.equal(result.status, 1);
	assert.match(result.stderr, /^Usage: node tools\/observability\/api-latency-report\.mjs /);
});
