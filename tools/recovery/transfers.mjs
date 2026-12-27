import { count, digest, versionIdentity } from './inventories.mjs';

const EXACT = ['restored_bytes', 'retry_attempts', 'retry_downloaded_bytes'];
const ROUNDED = [
	'duration_ms',
	'throughput_bytes_per_second',
	'first_byte_p50_ms',
	'first_byte_p95_ms',
	'retry_wait_ms'
];

const clock = (value) => Number.isFinite(value) && value >= 0;
const sum = (values) => values.reduce((total, value) => total + value, 0);

function readableAttempt(row) {
	const { started_ms, first_byte_ms, ended_ms, downloaded_bytes, completed, sha256 } = row;
	return (
		clock(started_ms) &&
		clock(ended_ms) &&
		ended_ms >= started_ms &&
		count(downloaded_bytes) &&
		(first_byte_ms === null
			? downloaded_bytes === 0
			: clock(first_byte_ms) && first_byte_ms >= started_ms && first_byte_ms <= ended_ms) &&
		typeof completed === 'boolean' &&
		(!completed || digest(sha256))
	);
}

const percentile = (sorted, share) => sorted[Math.ceil(sorted.length * share) - 1] ?? null;

function measure(restores) {
	const attempts = restores.flatMap((restore) => restore.attempts);
	const started = attempts.reduce((time, row) => Math.min(time, row.started_ms), Infinity);
	const ended = attempts.reduce((time, row) => Math.max(time, row.ended_ms), 0);
	const duration = ended - started;
	const downloaded = sum(attempts.map((attempt) => attempt.downloaded_bytes));
	const restored = sum(restores.map(({ final }) => final.downloaded_bytes));
	const figures = {
		restored_bytes: restored,
		duration_ms: duration,
		throughput_bytes_per_second: duration > 0 ? (restored * 1000) / duration : null,
		retry_attempts: attempts.length - restores.length,
		retry_downloaded_bytes: downloaded - restored,
		retry_wait_ms: sum(
			restores.map(({ attempts, final }) => final.started_ms - attempts[0].started_ms)
		)
	};
	const nonempty = restores.map(({ final }) => final).filter((row) => row.downloaded_bytes > 0);
	if (nonempty.every((row) => row.cached === false)) {
		const latencies = nonempty
			.map((row) => row.first_byte_ms - row.started_ms)
			.sort((a, b) => a - b);
		figures.first_byte_p50_ms = percentile(latencies, 0.5);
		figures.first_byte_p95_ms = percentile(latencies, 0.95);
	}
	return figures;
}

/**
 * Recompute restore results, timings and retry overhead from the recorded attempts.
 * `expected` holds the versions that the restore had to bring back, from a source other than the run.
 */
export function checkTransfers(expected, run) {
	const findings = [];
	const flag = (section, result, problem, detail) =>
		findings.push({ section, result, problem, ...detail });
	const objects = new Map(expected.map((version) => [versionIdentity(version), version]));
	if (objects.size === 0) flag('results', 'unknown', 'nothing_expected');

	const listed = Array.isArray(run?.attempts);
	if (!listed) flag('results', 'unknown', 'attempts_missing');
	const attempts = [];
	const byObject = new Map();
	let whole = listed;
	(listed ? run.attempts : []).forEach((row, index) => {
		const at = `transfers.attempts[${index}]`;
		const id = versionIdentity(row);
		if (id === null || !readableAttempt(row)) {
			flag('results', 'unknown', 'attempt_unreadable', { at });
			whole = false;
			return;
		}
		attempts.push(row);
		if (!objects.has(id)) flag('results', 'wrong', 'attempt_unaccounted', { at });
		else if (byObject.has(id)) byObject.get(id).push(row);
		else byObject.set(id, [row]);
	});

	const restores = [];
	const tally = { expected: objects.size, verified: 0 };
	const missing = { object_not_attempted: 0, object_not_restored: 0, latency_not_uncached: 0 };
	for (const [id, version] of objects) {
		const rows = byObject.get(id)?.sort((a, b) => a.started_ms - b.started_ms);
		if (!rows) {
			missing.object_not_attempted++;
			continue;
		}
		const matches = (row) => row.sha256 === version.sha256 && row.downloaded_bytes === version.size;
		// The destination holds what the last completed attempt wrote. When two ended together, either
		// one can be the last, so a mismatch decides.
		const completed = rows.filter((row) => row.completed);
		const ended = completed.reduce((time, row) => Math.max(time, row.ended_ms), 0);
		const last = completed.filter((row) => row.ended_ms === ended);
		const final = last.find((row) => !matches(row)) ?? last[0];
		const verified = final !== undefined && matches(final);
		restores.push({ attempts: rows, final, verified });
		if (verified) tally.verified++;
		if (!final) missing.object_not_restored++;
		else if (!verified)
			flag('results', 'wrong', 'content_differs', {
				at: `transfers.attempts[${run.attempts.indexOf(final)}]`
			});
		if (final?.downloaded_bytes > 0 && final.cached !== false) missing.latency_not_uncached++;
	}
	const report = (section, result, problem) => {
		if (missing[problem]) flag(section, result, problem, { count: missing[problem] });
	};
	report('results', 'unknown', 'object_not_attempted');
	report('results', whole ? 'wrong' : 'unknown', 'object_not_restored');
	report('timings', 'unknown', 'latency_not_uncached');

	const usage = whole
		? {
				requests: attempts.length,
				downloaded_bytes: sum(attempts.map((row) => row.downloaded_bytes))
			}
		: null;
	// A partial run says nothing about the speed of a whole one.
	const figures =
		whole && tally.verified > 0 && tally.verified === objects.size ? measure(restores) : {};
	const recomputed = {};
	for (const field of [...EXACT, ...ROUNDED]) {
		const actual = figures[field] ?? null;
		const reported = run?.reported?.[field];
		recomputed[field] = actual === null ? null : Math.round(actual);
		if (!clock(reported)) flag('timings', 'unknown', 'figure_missing', { field });
		else if (actual === null) flag('timings', 'unknown', 'figure_unsupported', { field, reported });
		else if (Math.abs(reported - actual) > (EXACT.includes(field) ? 0 : 1))
			flag('timings', 'wrong', 'figure_differs', {
				field,
				reported,
				recomputed: recomputed[field]
			});
	}
	return { objects: tally, figures: recomputed, usage, findings };
}

/** Check that restore usage matches the recorded attempts and stays apart from customer usage. */
export function checkUsage(usage, observed) {
	const findings = [];
	const flag = (result, problem, detail) =>
		findings.push({ section: 'usage', result, problem, ...detail });
	for (const field of ['requests', 'downloaded_bytes']) {
		const [restore, customer, total] = ['restore', 'customer', 'total'].map((part) => {
			const value = usage?.[part]?.[field];
			if (count(value)) return value;
			flag('unknown', 'usage_missing', { at: `usage.${part}.${field}` });
			return null;
		});
		if (restore !== null && customer !== null && total !== null && restore + customer !== total)
			flag('wrong', 'usage_total_differs', { field, expected: restore + customer, actual: total });
		if (!observed) flag('unknown', 'restore_usage_unverified', { field });
		else if (restore !== null && restore !== observed[field])
			flag('wrong', 'restore_usage_differs', { field, expected: observed[field], actual: restore });
	}
	return findings;
}
