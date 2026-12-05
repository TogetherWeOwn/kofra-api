import assert from 'node:assert/strict';
import test from 'node:test';
import { apiHttpReport } from '../tools/observability/api-http-report.mjs';

const config = {
	account: '0'.repeat(32),
	token: 'synthetic',
	worker: 'example-api',
	start: '2026-01-01T00:00:00Z',
	end: '2026-01-02T00:00:00Z'
};

function aggregate(status, value, sampleInterval = 1) {
	return { value, sampleInterval, groups: [{ key: 'status', value: status }] };
}

function reportResponse(aggregates, abrLevel = 1) {
	return Response.json({
		success: true,
		result: {
			statistics: { abr_level: abrLevel },
			calculations: [{ calculation: 'count', aggregates }]
		}
	});
}

test('queries only public request aggregates and reports separate 503 and other 5xx rates', async () => {
	const report = await apiHttpReport(config, async (url, options) => {
		assert.equal(new URL(url).hostname, 'api.cloudflare.com');
		assert.equal(options.method, 'POST');
		assert.equal(options.redirect, 'error');
		const query = JSON.parse(options.body);
		assert.equal(query.dry, true);
		assert.equal(query.view, 'calculations');
		assert.deepEqual(query.timeframe, {
			from: Date.parse(config.start),
			to: Date.parse(config.end)
		});
		assert.deepEqual(
			query.parameters.filters.map(({ key, value }) => [key, value]),
			[
				['$metadata.service', config.worker],
				['msg', 'request'],
				['entry', 'public']
			]
		);
		assert.deepEqual(query.parameters.groupBys, [{ type: 'number', value: 'status' }]);
		return reportResponse([
			aggregate(200, 15),
			aggregate(404, 2),
			aggregate(500, 1),
			{ ...aggregate(503, 4, 2), count: 2 }
		]);
	});
	assert.deepEqual(report, {
		worker: config.worker,
		start: config.start,
		end: config.end,
		responses: 22,
		unavailable503: 4,
		other5xx: 1,
		rate503: 4 / 22,
		rateOther5xx: 1 / 22,
		estimated: true
	});
});

test('leaves rates unavailable without observations', async () => {
	const report = await apiHttpReport(config, async () => reportResponse([]));
	assert.equal(report.responses, 0);
	assert.equal(report.rate503, null);
	assert.equal(report.rateOther5xx, null);
	assert.equal(report.estimated, false);
});

test('marks counts as estimates when Cloudflare samples the query', async () => {
	const report = await apiHttpReport(config, async () => reportResponse([aggregate(200, 2)], 2));
	assert.equal(report.estimated, true);
});

test('rejects invalid UTC windows before requesting Cloudflare', async () => {
	const neverFetch = () => assert.fail('invalid window reached Cloudflare');
	await assert.rejects(apiHttpReport({ ...config, end: config.start }, neverFetch), /24 hours/);
	await assert.rejects(
		apiHttpReport({ ...config, end: '2026-01-02T00:00:01Z' }, neverFetch),
		/24 hours/
	);
	await assert.rejects(
		apiHttpReport({ ...config, start: '2026-02-31T00:00:00Z' }, neverFetch),
		/UTC timestamps/
	);
});

test('rejects provider failures and incomplete or duplicate status groups', async () => {
	await assert.rejects(
		apiHttpReport(config, async () => Response.json({ secret: 'example' }, { status: 403 })),
		{ message: 'Workers Observability request failed (HTTP 403)' }
	);
	await assert.rejects(
		apiHttpReport(config, async () => Response.json({ success: true })),
		/did not return HTTP status counts/
	);
	await assert.rejects(
		apiHttpReport(config, async () => reportResponse([aggregate(200, 1), aggregate(200, 1)])),
		/invalid HTTP status count/
	);
	await assert.rejects(
		apiHttpReport(config, async () => reportResponse([aggregate(null, 1)])),
		/invalid HTTP status count/
	);
});
