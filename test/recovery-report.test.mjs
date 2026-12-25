import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import { mkdtempSync, readFileSync, rmSync, symlinkSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import test from 'node:test';
import { fileURLToPath } from 'node:url';
import { checkReport } from '../tools/recovery/report.mjs';

const path = (relative) => fileURLToPath(new URL(relative, import.meta.url));
const input = readFileSync(path('./fixtures/recovery-report.json'), 'utf8');
const sample = JSON.parse(input);

function check(change = () => {}) {
	const report = structuredClone(sample);
	change(report);
	return checkReport(report);
}

const run = (stdin, ...args) =>
	spawnSync(process.execPath, [path('../tools/recovery/report.mjs'), ...args], {
		input: stdin,
		encoding: 'utf8'
	});

const verified = {
	inventory: 'verified',
	isolation: 'verified',
	results: 'verified',
	timings: 'verified',
	usage: 'verified'
};

test('verifies the complete sample report', () => {
	const result = check();
	assert.deepEqual(result.findings, []);
	assert.equal(result.status, 'verified');
	assert.deepEqual(result.sections, verified);
});

test('marks the section of every missing part as unknown', () => {
	for (const [change, sections] of [
		[(report) => delete report.isolation, ['isolation']],
		[(report) => delete report.usage, ['usage']],
		[(report) => delete report.transfers, ['results', 'timings', 'usage']],
		[(report) => delete report.transfers.reported, ['timings']],
		[(report) => delete report.transfers.attempts, ['results', 'timings', 'usage']],
		[(report) => delete report.restored, ['inventory']]
	]) {
		const result = check(change);
		assert.equal(result.status, 'unknown');
		assert.deepEqual(result.sections, {
			...verified,
			...Object.fromEntries(sections.map((section) => [section, 'unknown']))
		});
	}
	const bare = checkReport({ format: sample.format, cutoff: sample.cutoff });
	assert.deepEqual(new Set(Object.values(bare.sections)), new Set(['unknown']));
});

test('expects a transfer for every version in the source inventory', () => {
	const result = check((report) => {
		report.transfers.attempts = report.transfers.attempts.filter(
			(attempt) => attempt.version_id !== 'v2'
		);
	});
	assert.equal(result.sections.results, 'unknown');
	assert.deepEqual(result.objects, { expected: 5, verified: 4 });
});

test('requires a clean destination and refused reads in both directions', () => {
	const isolation = (change) =>
		check((report) => change(report.isolation, report)).findings.map(
			({ section, result, problem }) => `${section} ${result} ${problem}`
		);
	assert.deepEqual(
		isolation((part) => (part.destination_versions_before = 3)),
		['isolation wrong destination_not_empty']
	);
	assert.deepEqual(
		isolation((part) => (part.cross_workspace_reads[0].refused = false)),
		[
			'isolation wrong cross_workspace_read_allowed',
			'isolation unknown cross_workspace_read_untested'
		]
	);
	assert.deepEqual(
		isolation((part) => part.cross_workspace_reads.pop()),
		['isolation unknown cross_workspace_read_untested']
	);
	assert.deepEqual(
		isolation((part) => delete part.destination_versions_before),
		['isolation unknown starting_point_missing']
	);
	const single = check((report) => {
		for (const side of [report.source, report.restored])
			for (const kind of ['versions', 'grants'])
				side[kind] = side[kind].filter((row) => row.workspace === 'ws_north_example');
	});
	assert.ok(single.findings.some((finding) => finding.problem === 'needs_two_workspaces'));
});

const LATER = '2026-03-01T12:03:00Z';
const laterVersion = { ...sample.restored.versions[0], key: 'later.txt', created_at: LATER };
laterVersion.is_latest = true;
const laterGrant = {
	...sample.restored.grants[1],
	key_id: 'key_later',
	created_at: LATER,
	changed_at: LATER
};

function add(report, kind, row, sides = ['source', 'restored']) {
	for (const side of sides) {
		report[side][kind].push({ ...row });
		report[side].totals[kind]++;
	}
}

test('needs isolation reads for a workspace that has only grants', () => {
	const grant = { ...sample.source.grants[1], workspace: 'ws_east_example' };
	const result = check((report) => add(report, 'grants', grant));
	assert.deepEqual(result.sections, { ...verified, isolation: 'unknown' });
	assert.deepEqual(result.findings, [
		{
			section: 'isolation',
			result: 'unknown',
			problem: 'cross_workspace_read_untested',
			count: 4
		}
	]);
});

test('needs isolation reads for a workspace whose rows are all later or revoked', () => {
	for (const [kind, row] of [
		['versions', laterVersion],
		['grants', laterGrant],
		['grants', sample.source.grants[3]]
	]) {
		const result = check((report) => add(report, kind, { ...row, workspace: 'ws_east_example' }));
		assert.deepEqual(result.sections, { ...verified, isolation: 'unknown' });
	}
	const sourceOnly = check((report) =>
		add(report, 'versions', { ...laterVersion, workspace: 'ws_east_example' }, ['source'])
	);
	assert.equal(sourceOnly.status, 'verified');
});

test('reports a restored version after the cutoff that the source does not list', () => {
	const result = check((report) => add(report, 'versions', laterVersion, ['restored']));
	assert.equal(result.status, 'unknown');
	assert.deepEqual(result.findings, [
		{
			section: 'inventory',
			result: 'unknown',
			problem: 'version_unaccounted',
			at: 'restored.versions[6]'
		}
	]);
	assert.equal(result.versions.after_cutoff.restored, 1);
});

test('reports a restored grant after the cutoff that the source does not list', () => {
	const result = check((report) => add(report, 'grants', laterGrant, ['restored']));
	assert.equal(result.status, 'unknown');
	assert.deepEqual(result.findings, [
		{
			section: 'inventory',
			result: 'unknown',
			problem: 'grant_unaccounted',
			at: 'restored.grants[4]'
		}
	]);
	assert.equal(result.grants.after_cutoff.restored, 1);
});

test('accepts later rows that both lists hold and later rows that only the source holds', () => {
	for (const sides of [['source', 'restored'], ['source']]) {
		const result = check((report) => {
			add(report, 'versions', laterVersion, sides);
			add(report, 'grants', laterGrant, sides);
		});
		assert.deepEqual(result.findings, []);
		assert.equal(result.status, 'verified');
	}
});

test('does not verify a report that lacks a version dated after the source list', () => {
	const created_at = '2099-01-01T00:00:00Z';
	const result = check((report) =>
		add(report, 'versions', { ...laterVersion, created_at }, ['source'])
	);
	assert.equal(result.status, 'unknown');
	assert.deepEqual(result.sections, { ...verified, inventory: 'unknown' });
});

test('checks the download of a later version that both lists hold', () => {
	const { workspace, bucket, key, version_id, size, sha256 } = laterVersion;
	const downloaded = (sides, change) =>
		check((report) => {
			add(report, 'versions', laterVersion, sides);
			report.transfers.attempts.push({
				...{ workspace, bucket, key, version_id, sha256, completed: true, cached: false },
				...{ started_ms: 0, first_byte_ms: 150, ended_ms: 2600, downloaded_bytes: size },
				...change
			});
			const { reported } = report.transfers;
			reported.restored_bytes += size;
			reported.throughput_bytes_per_second = (reported.restored_bytes * 1000) / 2600;
			for (const part of ['restore', 'total']) {
				report.usage[part].requests++;
				report.usage[part].downloaded_bytes += size;
			}
		});
	const good = downloaded(['source', 'restored']);
	assert.deepEqual(good.findings, []);
	assert.deepEqual(good.objects, { expected: 6, verified: 6 });
	const altered = downloaded(['source', 'restored'], { sha256: '0'.repeat(64) });
	assert.equal(altered.sections.results, 'wrong');
	const absent = downloaded(['source']);
	assert.ok(absent.findings.some((finding) => finding.problem === 'attempt_unaccounted'));
});

test('does not skip an isolation read that names no pair of workspaces', () => {
	for (const pair of [{ to: 'ws_a' }, { from: 'ws_a' }, { from: 'ws_a', to: 'ws_a' }]) {
		const result = check((report) =>
			report.isolation.cross_workspace_reads.push({ ...pair, refused: true })
		);
		assert.deepEqual(result.findings, [
			{
				section: 'isolation',
				result: 'unknown',
				problem: 'cross_workspace_read_unclear',
				at: 'isolation.cross_workspace_reads[2]'
			}
		]);
	}
});

test('a wrong result outranks a missing one', () => {
	const result = check((report) => {
		delete report.usage;
		report.restored.grants[1].access = 'read_write';
	});
	assert.equal(result.status, 'wrong');
	assert.equal(result.sections.inventory, 'wrong');
	assert.equal(result.sections.usage, 'unknown');
});

test('exits 0 only for a verified report and prints no customer names', () => {
	const complete = run(input);
	assert.equal(complete.status, 0, complete.stderr);
	assert.equal(JSON.parse(complete.stdout).status, 'verified');

	const damaged = structuredClone(sample);
	damaged.restored.versions.shift();
	damaged.restored.grants[1].access = 'read_write';
	damaged.transfers.attempts[0].sha256 = '0'.repeat(64);
	delete damaged.usage.restore;
	const incomplete = run(JSON.stringify(damaged));
	assert.equal(incomplete.status, 2);
	assert.equal(incomplete.stderr, '');
	assert.equal(JSON.parse(incomplete.stdout).status, 'wrong');
	assert.doesNotMatch(incomplete.stdout, /ws_|key_(?:editor|viewer)|-example|a\.jpg/);

	const partial = structuredClone(sample);
	delete partial.usage;
	const unproven = run(JSON.stringify(partial));
	assert.equal(unproven.status, 2);
	assert.equal(JSON.parse(unproven.stdout).status, 'unknown');

	for (const invalid of [
		'{"private": secret',
		'null',
		'{}',
		JSON.stringify({ ...sample, cutoff: '2026-03-01' })
	]) {
		const refused = run(invalid);
		assert.equal(refused.status, 1);
		assert.equal(refused.stdout, '');
		assert.doesNotMatch(refused.stderr, /secret/);
	}
	assert.equal(run(input, 'extra').status, 1);
});

test('runs through a symbolic link', (t) => {
	const directory = mkdtempSync(join(tmpdir(), 'recovery-report-'));
	t.after(() => rmSync(directory, { recursive: true }));
	symlinkSync(path('../tools'), join(directory, 'tools'));
	const linked = spawnSync(process.execPath, [join(directory, 'tools/recovery/report.mjs')], {
		input: '{}',
		encoding: 'utf8'
	});
	assert.equal(linked.status, 1);
	assert.match(linked.stderr, /kofra-recovery-report/);
});
