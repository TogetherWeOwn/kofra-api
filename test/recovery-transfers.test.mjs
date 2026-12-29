import assert from 'node:assert/strict';
import { createHash } from 'node:crypto';
import { once } from 'node:events';
import { readFileSync } from 'node:fs';
import { createServer } from 'node:http';
import test from 'node:test';
import { setTimeout as delay } from 'node:timers/promises';
import { checkReport } from '../tools/recovery/report.mjs';
import { checkTransfers, checkUsage } from '../tools/recovery/transfers.mjs';

const sample = JSON.parse(
	readFileSync(new URL('./fixtures/recovery-report.json', import.meta.url), 'utf8')
);
const expected = sample.restored.versions.filter((version) => !version.delete_marker);
const sha256 = (bytes) => createHash('sha256').update(bytes).digest('hex');

function check(change = () => {}) {
	const run = structuredClone(sample.transfers);
	change(run);
	return checkTransfers(expected, run);
}

const found = (result) =>
	result.findings.map(({ section, result, problem }) => `${section} ${result} ${problem}`);

test('recomputes throughput, uncached latency and retry overhead from the attempts', () => {
	const result = check();
	assert.deepEqual(result, {
		objects: { expected: 5, verified: 5 },
		figures: {
			restored_bytes: 13_000_000,
			retry_attempts: 2,
			retry_downloaded_bytes: 2_000_000,
			duration_ms: 2600,
			throughput_bytes_per_second: 5_000_000,
			first_byte_p50_ms: 150,
			first_byte_p95_ms: 180,
			retry_wait_ms: 1450
		},
		usage: { requests: 7, downloaded_bytes: 15_000_000 },
		findings: []
	});
});

test('finds each reported figure that the attempts do not support', () => {
	for (const field of Object.keys(sample.transfers.reported)) {
		const wrong = check((run) => (run.reported[field] += 2));
		assert.deepEqual(wrong.findings, [
			{
				section: 'timings',
				result: 'wrong',
				problem: 'figure_differs',
				field,
				reported: sample.transfers.reported[field] + 2,
				recomputed: sample.transfers.reported[field]
			}
		]);
		const missing = check((run) => delete run.reported[field]);
		assert.deepEqual(found(missing), ['timings unknown figure_missing']);
	}
	assert.deepEqual(found(check((run) => run.reported.retry_downloaded_bytes++)), [
		'timings wrong figure_differs'
	]);
});

test('finds content that differs, also when an earlier attempt was good', () => {
	const altered = check((run) => (run.attempts[0].sha256 = '0'.repeat(64)));
	assert.equal(altered.objects.verified, 4);
	assert.ok(found(altered).includes('results wrong content_differs'));

	const short = check((run) => (run.attempts[0].downloaded_bytes -= 1));
	assert.ok(found(short).includes('results wrong content_differs'));

	const overwritten = check((run) =>
		run.attempts.push({
			...run.attempts[0],
			started_ms: 2600,
			first_byte_ms: 2700,
			ended_ms: 2800,
			sha256: '0'.repeat(64)
		})
	);
	assert.ok(found(overwritten).includes('results wrong content_differs'));
});

test('does not trust a good attempt that ended together with a bad one', () => {
	const bad = { ...sample.transfers.attempts[0], sha256: '0'.repeat(64) };
	for (const place of [0, 1]) {
		const result = check((run) => run.attempts.splice(place, 0, bad));
		assert.ok(found(result).includes('results wrong content_differs'));
	}
});

test('takes percentiles by nearest rank', () => {
	const versions = Array.from({ length: 20 }, (_, index) => ({
		...expected[0],
		version_id: `v${index + 1}`
	}));
	const attempts = versions.map(({ size, ...version }, index) => ({
		...version,
		started_ms: 0,
		first_byte_ms: (index + 1) * 10,
		ended_ms: 1000,
		downloaded_bytes: size,
		completed: true,
		cached: false
	}));
	const { figures } = checkTransfers(versions, { attempts });
	assert.equal(figures.first_byte_p50_ms, 100);
	assert.equal(figures.first_byte_p95_ms, 190);
});

test('gives no figures for a partial run but keeps its usage', () => {
	const unsupported = Array(8).fill('timings unknown figure_unsupported');
	for (const [change, problem, usage] of [
		[
			(run) => run.attempts.splice(0, 1),
			'results unknown object_not_attempted',
			{ requests: 6, downloaded_bytes: 11_000_000 }
		],
		[
			(run) => (run.attempts[0].completed = false),
			'results wrong object_not_restored',
			{ requests: 7, downloaded_bytes: 15_000_000 }
		]
	]) {
		const result = check(change);
		assert.deepEqual(new Set(Object.values(result.figures)), new Set([null]));
		assert.deepEqual(result.usage, usage);
		assert.deepEqual(found(result), [problem, ...unsupported]);
	}
});

test('does not count an unreadable attempt as zero', () => {
	for (const change of [
		{ downloaded_bytes: null },
		{ first_byte_ms: null },
		{ first_byte_ms: 701 },
		{ started_ms: 101 },
		{ ended_ms: 1 },
		{ started_ms: undefined },
		{ version_id: '' }
	]) {
		const result = check((run) => Object.assign(run.attempts[1], change));
		assert.ok(found(result).includes('results unknown attempt_unreadable'));
		assert.equal(result.usage, null);
		assert.equal(result.figures.retry_downloaded_bytes, null);
	}
	const reversed = check((run) => (run.attempts[4].ended_ms = 1899));
	assert.equal(sample.transfers.attempts[4].first_byte_ms, null);
	assert.ok(found(reversed).includes('results unknown attempt_unreadable'));
	assert.equal(reversed.usage, null);
	const absent = checkTransfers(expected, undefined);
	assert.equal(absent.usage, null);
	assert.ok(found(absent).includes('results unknown attempts_missing'));
	assert.ok(
		found(checkTransfers([], sample.transfers)).includes('results unknown nothing_expected')
	);
});

test('takes latency only from attempts known to be uncached', () => {
	for (const cached of [true, null, undefined]) {
		const result = check((run) => (run.attempts[0].cached = cached));
		assert.deepEqual(found(result), [
			'timings unknown latency_not_uncached',
			'timings unknown figure_unsupported',
			'timings unknown figure_unsupported'
		]);
		assert.equal(result.figures.first_byte_p50_ms, null);
		assert.equal(result.figures.duration_ms, 2600);
	}
});

test('reports an attempt for an object that was not expected and keeps its usage', () => {
	const result = check((run) => run.attempts.push({ ...run.attempts[0], key: 'other' }));
	assert.deepEqual(result.findings, [
		{
			section: 'results',
			result: 'wrong',
			problem: 'attempt_unaccounted',
			at: 'transfers.attempts[7]'
		}
	]);
	assert.deepEqual(result.usage, { requests: 8, downloaded_bytes: 19_000_000 });
});

test('keeps restore usage apart from customer usage', () => {
	const observed = { requests: 7, downloaded_bytes: 15_000_000 };
	const usage = (change) => {
		const copy = structuredClone(sample.usage);
		change(copy);
		return checkUsage(copy, observed).map(
			({ result, problem, field, at }) => `${result} ${problem} ${field ?? at}`
		);
	};
	assert.deepEqual(
		usage(() => {}),
		[]
	);
	assert.deepEqual(
		usage((copy) => {
			copy.restore.downloaded_bytes -= 2_000_000;
			copy.customer.downloaded_bytes += 2_000_000;
		}),
		['wrong restore_usage_differs downloaded_bytes']
	);
	assert.deepEqual(
		usage((copy) => (copy.total.requests = 40)),
		['wrong usage_total_differs requests']
	);
	assert.deepEqual(
		usage((copy) => delete copy.restore.requests),
		['unknown usage_missing usage.restore.requests']
	);
	assert.equal(checkUsage(sample.usage, null).length, 2);
});

test('matches the server counts of a workload with injected failures', async (t) => {
	const contents = new Map(
		[200_000, 300_000, 400_000, 0].map((size, index) => [
			`object-${index}`,
			Buffer.alloc(size, index + 1)
		])
	);
	const faults = { 'object-1': ['cut'], 'object-2': ['refuse', 'alter'] };
	const waitMs = 40;
	const usage = {
		restore: { requests: 0, downloaded_bytes: 0 },
		customer: { requests: 0, downloaded_bytes: 0 },
		total: { requests: 0, downloaded_bytes: 0 }
	};
	const server = createServer(async (request, response) => {
		const [, kind, key] = request.url.split('/');
		const served = usage[kind];
		usage.total.requests++;
		response.setHeader('Cache-Control', 'no-store');
		const body = Buffer.from(contents.get(key));
		const fault = faults[key]?.shift();
		served.requests++;
		await delay(waitMs);
		if (fault === 'refuse') return response.writeHead(503).end();
		if (fault === 'alter') body[0] ^= 1;
		response.writeHead(200, { 'content-length': body.length });
		const sent = fault === 'cut' ? body.subarray(0, body.length / 2) : body;
		served.downloaded_bytes += sent.length;
		usage.total.downloaded_bytes += sent.length;
		if (fault === 'cut') response.write(sent, () => request.socket.end());
		else response.end(sent);
	});
	server.listen(0, '127.0.0.1');
	await once(server, 'listening');
	t.after(() => server.close());
	const origin = `http://127.0.0.1:${server.address().port}`;

	const writers = sample.source.grants.filter(
		(grant) => grant.access === 'read_write' && grant.revoked_at === null
	);
	const versions = Array.from(contents, ([key, body], i) => {
		const { workspace, bucket } = writers[i % writers.length];
		return {
			workspace,
			bucket,
			key,
			version_id: 'v1',
			created_at: sample.cutoff,
			delete_marker: false,
			is_latest: true,
			size: body.length,
			sha256: sha256(body)
		};
	});
	const attempts = [];
	const restore = async ({ size, sha256: wanted, ...object }) => {
		let start;
		for (let attempt = 1; attempt <= 3; attempt++) {
			const row = { ...object, started_ms: performance.now(), first_byte_ms: null };
			start ??= row.started_ms;
			const chunks = [];
			let completed = false;
			try {
				const response = await fetch(`${origin}/restore/${object.key}`, { cache: 'no-store' });
				row.cached = response.headers.get('Cache-Control') !== 'no-store';
				for await (const chunk of response.body) {
					row.first_byte_ms ??= performance.now();
					chunks.push(chunk);
				}
				completed = response.ok;
			} catch (error) {
				assert.match(error.message, /terminated/);
			}
			const body = Buffer.concat(chunks);
			row.ended_ms = performance.now();
			row.downloaded_bytes = body.length;
			row.completed = completed;
			row.sha256 = completed ? sha256(body) : null;
			attempts.push(row);
			if (row.sha256 === wanted && body.length === size)
				return {
					version: { ...object, size: body.length, sha256: row.sha256 },
					start,
					latency: size ? row.first_byte_ms - row.started_ms : null,
					retryMs: row.started_ms - start
				};
		}
		assert.fail('restore exhausted its retry budget');
	};
	const [customer, restored] = await Promise.all([
		fetch(`${origin}/customer/object-0`).then((response) => response.bytes()),
		Promise.all(versions.map(restore))
	]);
	assert.deepEqual(customer, new Uint8Array(contents.get('object-0')));

	const latency = restored
		.map((r) => r.latency)
		.filter((ms) => ms !== null)
		.sort((a, b) => a - b);
	const duration = attempts.at(-1).ended_ms - restored[0].start;
	const reported = {
		restored_bytes: 900_000,
		retry_attempts: 3,
		retry_downloaded_bytes: 550_000,
		duration_ms: Math.round(duration),
		throughput_bytes_per_second: Math.round((900_000 * 1000) / duration),
		first_byte_p50_ms: Math.round(latency[1]),
		first_byte_p95_ms: Math.round(latency[2]),
		retry_wait_ms: Math.round(restored[1].retryMs + restored[2].retryMs)
	};
	const inventory = (snapshot, rows) => ({
		...snapshot,
		versions: rows,
		totals: { ...snapshot.totals, versions: rows.length }
	});
	const result = checkReport({
		format: sample.format,
		cutoff: sample.cutoff,
		source: inventory(sample.source, versions),
		restored: inventory(
			sample.restored,
			restored.map((r) => r.version)
		),
		isolation: sample.isolation,
		transfers: { attempts, reported },
		usage
	});
	assert.deepEqual(result.findings, []);
	assert.equal(result.status, 'verified');
	assert.equal(result.grants.matched, 3);
	assert.deepEqual(result.objects, { expected: 4, verified: 4 });
	assert.deepEqual(result.figures, reported);
	assert.deepEqual(result.restore_usage, usage.restore);
	assert.deepEqual(result.restore_usage, { requests: 7, downloaded_bytes: 1_450_000 });
	assert.deepEqual(usage.customer, { requests: 1, downloaded_bytes: 200_000 });
	// Node can fire a timer up to a millisecond early.
	assert.ok(result.figures.first_byte_p50_ms >= waitMs - 1);
	assert.ok(result.figures.retry_wait_ms >= 3 * (waitMs - 1));
	assert.ok(result.figures.duration_ms >= 3 * (waitMs - 1));
	const missing = checkTransfers(versions, { attempts });
	assert.deepEqual(new Set(found(missing)), new Set(['timings unknown figure_missing']));
	t.diagnostic(JSON.stringify({ figures: result.figures, restore_usage: result.restore_usage }));

	await t.test('three refusals exhaust the retry budget before a fourth request', async () => {
		const before = usage.restore.requests;
		faults['object-0'] = ['refuse', 'refuse', 'refuse'];
		await assert.rejects(restore(versions[0]), /restore exhausted its retry budget/);
		assert.equal(usage.restore.requests - before, 3);
		assert.equal(usage.restore.downloaded_bytes, 1_450_000);
	});
});
