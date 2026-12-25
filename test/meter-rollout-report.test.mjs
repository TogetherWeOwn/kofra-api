import assert from 'node:assert/strict';
import { readFile } from 'node:fs/promises';
import test from 'node:test';
import { meterRolloutReport } from '../tools/observability/meter-rollout-report.mjs';

const options = {
	account: '0'.repeat(32),
	token: 'synthetic',
	worker: 'api-example',
	start: '2026-03-01T00:00:00Z',
	end: '2026-03-02T00:00:00Z'
};
const messageKey = '$metadata.message';
const delivery = 'cron: billing meter event delivery failed';
const abandoned = 'cron: billing usage left for reconciliation';

const row = (message, value, sampleInterval = 1) => ({
	value,
	sampleInterval,
	groups: [{ key: messageKey, value: message }]
});

const result = (aggregates, abr_level = 1) =>
	Response.json({
		success: true,
		result: { calculations: [{ calculation: 'count', aggregates }], statistics: { abr_level } }
	});

test('queries only fixed billing cron messages and returns weighted log counts', async () => {
	const report = await meterRolloutReport(options, async (url, request) => {
		assert.equal(
			new URL(url).pathname,
			`/client/v4/accounts/${options.account}/workers/observability/telemetry/query`
		);
		assert.equal(request.headers.Authorization, 'Bearer synthetic');
		assert.equal(request.redirect, 'error');
		const query = JSON.parse(request.body);
		assert.equal(query.dry, true);
		assert.equal(query.view, 'calculations');
		assert.equal(query.ignoreSeries, true);
		assert.deepEqual(query.timeframe, {
			from: Date.parse(options.start),
			to: Date.parse(options.end)
		});
		const [service, event, messages, ...other] = query.parameters.filters;
		assert.deepEqual(other, []);
		assert.deepEqual(service, {
			key: '$metadata.service',
			value: options.worker,
			type: 'string',
			operation: 'eq'
		});
		assert.deepEqual(event, {
			key: '$workers.eventType',
			value: 'scheduled',
			type: 'string',
			operation: 'eq'
		});
		assert.equal(messages.kind, 'group');
		assert.equal(messages.filterCombination, 'or');
		assert.equal(messages.filters.length, 6);
		const sources = await Promise.all(
			['billing/usage.rs', 'lib.rs'].map((file) =>
				readFile(new URL(`../workers/kofra-api/src/${file}`, import.meta.url), 'utf8')
			)
		);
		for (const filter of messages.filters) {
			assert.deepEqual(filter, {
				key: messageKey,
				value: filter.value,
				type: 'string',
				operation: 'eq'
			});
			assert.ok(sources.some((source) => source.includes(`console_error!("${filter.value}")`)));
		}
		assert.deepEqual(query.parameters.groupBys, [{ value: messageKey, type: 'string' }]);
		assert.deepEqual(query.parameters.calculations, [{ operator: 'count' }]);
		return result([row(delivery, 8, 2), row(abandoned, 1)]);
	});
	assert.deepEqual(report, {
		worker: options.worker,
		start: options.start,
		end: options.end,
		counts: {
			preparationFailures: 0,
			missingDailyUsage: 0,
			missingPeriods: 0,
			deliveryFailures: 8,
			leftForReconciliation: 1,
			billingJobFailures: 0
		},
		estimated: true
	});
});

test('marks empty results separately and reports query-time sampling independently', async () => {
	const empty = await meterRolloutReport(options, async () => result([]));
	assert.equal(empty.estimated, null);
	assert.deepEqual(Object.values(empty.counts), [0, 0, 0, 0, 0, 0]);
	const emptySampled = await meterRolloutReport(options, async () => result([], 4));
	assert.equal(emptySampled.estimated, true);
	assert.deepEqual(emptySampled.counts, empty.counts);
	const sampled = await meterRolloutReport(options, async () => result([row(delivery, 4)], 4));
	assert.equal(sampled.estimated, true);
});

test('rejects invalid windows before querying', async () => {
	for (const end of [
		options.start,
		'2026-03-03T00:00:00Z',
		'2026-02-31T00:00:00Z',
		'2026-03-02T00:00:00+00:00'
	]) {
		await assert.rejects(
			meterRolloutReport({ ...options, end }, () => assert.fail('Unexpected provider request')),
			/window|UTC timestamps/
		);
	}
});

test('fails on provider errors and unexpected aggregate groups', async () => {
	await assert.rejects(
		meterRolloutReport(options, async () => new Response('synthetic', { status: 403 })),
		/HTTP 403/
	);
	await assert.rejects(
		meterRolloutReport(options, async () => Response.json({ success: false })),
		/valid metering counts/
	);
	for (const rows of [
		[row(delivery, -1)],
		[row(delivery, 1, 0)],
		[row(delivery, 1), row(delivery, 1)],
		[row('unrelated', 1)],
		[null]
	]) {
		await assert.rejects(
			meterRolloutReport(options, async () => result(rows)),
			/invalid metering count/
		);
	}
});
