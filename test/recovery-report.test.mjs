import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import { readFileSync } from 'node:fs';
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
			side.versions = side.versions.filter((row) => row.workspace === 'ws_north_example');
	});
	assert.ok(single.findings.some((finding) => finding.problem === 'needs_two_workspaces'));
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
