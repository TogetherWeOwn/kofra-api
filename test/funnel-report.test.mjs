import assert from 'node:assert/strict';
import test from 'node:test';
import { funnelReport } from '../tools/funnel-report.mjs';

const env = {
	CLOUDFLARE_ACCOUNT_ID: 'a'.repeat(32),
	CLOUDFLARE_ANALYTICS_TOKEN: 'synthetic-analytics-token'
};
const now = Date.parse('2026-03-03T18:00:00Z');
const from = '2026-02-28';
const to = '2026-03-03';
const sampled = {
	day: '2026-03-02',
	step: 'pricing_view',
	sampled_points: '3',
	estimated_events: 8
};

function read(fetcher, start = from, end = to) {
	return funnelReport('staging', start, end, env, fetcher, now);
}

function answer(data) {
	return Response.json({ data, rows: data.length });
}

test('one query reports sampled and weighted counts for each complete UTC day', async () => {
	let queries = 0;
	const report = await read(async (url, request) => {
		queries++;
		assert.equal(
			url,
			`https://api.cloudflare.com/client/v4/accounts/${env.CLOUDFLARE_ACCOUNT_ID}/analytics_engine/sql`
		);
		assert.equal(request.method, 'POST');
		assert.equal(request.redirect, 'manual');
		assert.match(request.body, /FROM kofra_funnel_staging/);
		assert.match(request.body, /timestamp >= toDateTime\('2026-02-28 00:00:00'\)/);
		assert.match(request.body, /timestamp < toDateTime\('2026-03-03 00:00:00'\)/);
		assert.match(request.body, /SUM\(_sample_interval\)/);
		return answer([
			sampled,
			{ ...sampled, day: from, sampled_points: '1', estimated_events: 1 },
			{ ...sampled, day: from, step: 'paid', sampled_points: '1', estimated_events: 2 }
		]);
	});

	assert.equal(queries, 1);
	assert.deepEqual(
		report.days.map((row) => row.day),
		[from, '2026-03-01', '2026-03-02']
	);
	assert.deepEqual(report.days[1].pricing_view, { sampled_points: 0, estimated_events: 0 });
	assert.deepEqual(report.totals, {
		pricing_view: { sampled_points: 4, estimated_events: 9 },
		checkout_start: { sampled_points: 0, estimated_events: 0 },
		paid: { sampled_points: 1, estimated_events: 2 },
		first_put: { sampled_points: 0, estimated_events: 0 }
	});
});

test('an empty query result reports zero observations for every step', async () => {
	const report = await read(async () => answer([]), '2026-03-02');
	assert.equal(report.days.length, 1);
	assert.deepEqual(report.totals.paid, { sampled_points: 0, estimated_events: 0 });
});

test('refuses invalid dates and ranges before sending a query', async () => {
	const unexpected = async () => assert.fail('Unexpected outbound query');
	for (const [start, end] of [
		['2026-02-30', to],
		['2026-01-30', to],
		[from, '2026-03-04'],
		[to, to]
	]) {
		await assert.rejects(read(unexpected, start, end), /complete UTC days/);
	}
	await assert.rejects(
		funnelReport('other', from, to, env, unexpected, now),
		/staging or production/
	);
});

test('failed or incomplete queries never become zero-event reports', async () => {
	await assert.rejects(
		read(async () => new Response('private response', { status: 403 })),
		/^Error: Analytics Engine returned HTTP 403$/
	);
	await assert.rejects(
		read(async () => Response.json({ data: [], rows: 1 })),
		/Invalid Analytics Engine row count/
	);
	for (const data of [
		[sampled, sampled],
		[{ ...sampled, day: to }],
		[{ ...sampled, step: 'unknown' }]
	]) {
		await assert.rejects(
			read(async () => answer(data)),
			/Unexpected or duplicate/
		);
	}
	await assert.rejects(
		read(async () => answer([{ ...sampled, estimated_events: 1 }])),
		/Invalid Analytics Engine sampling/
	);
});
