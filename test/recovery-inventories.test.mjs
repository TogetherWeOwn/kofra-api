import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import test from 'node:test';
import { compareInventories } from '../tools/recovery/inventories.mjs';

const sample = JSON.parse(
	readFileSync(new URL('./fixtures/recovery-report.json', import.meta.url), 'utf8')
);
const cutoff = Date.parse(sample.cutoff);

function compare(change = () => {}) {
	const { source, restored } = structuredClone(sample);
	change(restored, source);
	return compareInventories(source, restored, cutoff);
}

const found = (result) =>
	result.findings.map((finding) => `${finding.result} ${finding.problem} ${finding.at}`);

const bytes = (inventory) => inventory.versions.reduce((total, row) => total + row.size, 0);

test('accepts matching inventories and leaves writes after the cutoff out', () => {
	const result = compare();
	assert.deepEqual(result.findings, []);
	assert.deepEqual(result.versions, {
		expected: 6,
		matched: 6,
		after_cutoff: { source: 1, restored: 0 }
	});
	assert.deepEqual(result.grants, {
		expected: 3,
		matched: 3,
		after_cutoff: { source: 0, restored: 0 }
	});
});

test('finds a missing version that equal counts and bytes hide', () => {
	const restored = structuredClone(sample.restored);
	restored.versions[0].version_id = 'v9';
	assert.equal(restored.versions.length, sample.restored.versions.length);
	assert.equal(bytes(restored), bytes(sample.restored));

	const result = compare((copy) => (copy.versions[0].version_id = 'v9'));
	assert.deepEqual(found(result), [
		'wrong version_missing source.versions[0]',
		'wrong version_unaccounted restored.versions[0]'
	]);
	assert.equal(result.versions.matched, 5);
});

test('finds a version restored to another workspace', () => {
	const result = compare((copy) => (copy.versions[4].workspace = 'ws_north_example'));
	assert.deepEqual(found(result), [
		'wrong version_missing source.versions[4]',
		'wrong version_unaccounted restored.versions[4]'
	]);
});

test('finds changed content, dates and delete markers', () => {
	for (const [index, change] of [
		[0, { size: 3_999_999 }],
		[0, { sha256: '0'.repeat(64) }],
		[0, { created_at: '2026-03-01T09:00:00.001Z' }],
		[0, { created_at: '2026-03-01T13:00:00Z' }],
		[3, { delete_marker: false, size: 0, sha256: '0'.repeat(64) }]
	]) {
		const result = compare((copy) => Object.assign(copy.versions[index], change));
		assert.deepEqual(found(result), [`wrong version_differs restored.versions[${index}]`]);
		assert.deepEqual(result.findings[0].fields.toSorted(), Object.keys(change).toSorted());
		assert.equal(result.versions.matched, 5);
	}
});

test('finds an older version served as the latest', () => {
	const result = compare((copy) => {
		copy.versions[0].is_latest = true;
		copy.versions[1].is_latest = false;
	});
	assert.deepEqual(found(result), ['wrong latest_differs restored.versions[1]']);
});

test('does not guess the latest version when a later write hides it', () => {
	const older = (inventory, at) => {
		const { created_at } = inventory.versions[at];
		inventory.versions.push({ ...inventory.versions[at], version_id: 'v0', created_at });
		inventory.versions.at(-1).is_latest = false;
		inventory.totals.versions++;
	};
	const result = compare((copy, source) => {
		older(copy, 4);
		older(source, 4);
	});
	assert.deepEqual(found(result), ['unknown latest_unclear source.versions[4]']);
});

test('finds wrong permissions', () => {
	for (const [index, change, expected, actual] of [
		[1, { access: 'read_write' }, 'read', 'read_write'],
		[0, { access: 'read' }, 'read_write', 'read'],
		[3, { revoked_at: null }, 'none', 'read_write'],
		[0, { revoked_at: '2026-03-01T11:00:00Z' }, 'read_write', 'none']
	]) {
		const { findings } = compare((copy) => Object.assign(copy.grants[index], change));
		assert.deepEqual(findings, [
			{
				section: 'inventory',
				result: 'wrong',
				problem: 'grant_access_differs',
				at: `restored.grants[${index}]`,
				expected,
				actual
			}
		]);
	}
	const moved = compare((copy) => (copy.grants[1].bucket = 'logs-example'));
	assert.deepEqual(found(moved), [
		'wrong grant_missing source.grants[1]',
		'wrong grant_unaccounted restored.grants[1]'
	]);
});

test('reads permissions as they were at the cutoff', () => {
	const later = compare((copy, source) => {
		source.grants[0].revoked_at = '2026-03-01T12:03:00Z';
		source.grants.push({
			...source.grants[1],
			key_id: 'key_new',
			created_at: '2026-03-01T12:01:00Z',
			changed_at: '2026-03-01T12:01:00Z'
		});
		source.totals.grants++;
	});
	assert.deepEqual(later.findings, []);
	assert.equal(later.grants.after_cutoff.source, 1);

	const changed = compare((copy, source) => (source.grants[1].changed_at = '2026-03-01T12:01:00Z'));
	assert.deepEqual(found(changed), ['unknown grant_changed_after_cutoff source.grants[1]']);
});

test('compares later rows that both lists hold', () => {
	const at = '2026-03-01T12:01:00Z';
	const later = (kind, change) =>
		compare((copy, source) => {
			const row = { ...source[kind][0], key_id: 'key_new', created_at: at, changed_at: at };
			if (kind === 'versions') Object.assign(row, { key: 'new.jpg', is_latest: true });
			for (const side of [source, copy]) {
				side[kind].push({ ...row });
				side.totals[kind]++;
			}
			Object.assign(copy[kind].at(-1), change);
		});
	const same = later('versions', {});
	assert.deepEqual(same.findings, []);
	assert.equal(same.versions.matched, 6);
	assert.deepEqual(found(later('grants', {})), []);
	const altered = later('versions', { sha256: '0'.repeat(64) });
	assert.deepEqual(found(altered), ['wrong version_differs restored.versions[6]']);
	assert.equal(altered.versions.expected, 6);
	for (const change of [{ access: 'read' }, { revoked_at: '2026-03-01T12:02:00Z' }]) {
		const result = later('grants', change);
		assert.deepEqual(found(result), ['unknown grant_differs restored.grants[4]']);
		assert.deepEqual(result.findings[0].fields, Object.keys(change));
	}
});

test('finds an older version served as the latest after a later write', () => {
	const result = compare((copy, source) => {
		copy.versions.push({ ...source.versions[5], is_latest: false });
		copy.totals.versions++;
	});
	assert.deepEqual(found(result), ['wrong latest_differs restored.versions[4]']);
});

test('reports a revoked grant that the source never listed', () => {
	const result = compare((copy) => (copy.grants[3].key_id = 'key_other'));
	assert.deepEqual(found(result), ['wrong grant_unaccounted restored.grants[3]']);
});

test('reports a revoked grant that was given again after the cutoff', () => {
	const at = '2026-03-01T13:00:00Z';
	const result = compare((copy) =>
		Object.assign(copy.grants[3], { created_at: at, changed_at: at, revoked_at: null })
	);
	assert.deepEqual(found(result), ['unknown grant_differs restored.grants[3]']);
	assert.deepEqual(result.findings[0].fields, ['created_at', 'revoked_at']);
});

test('reports grant dates that the source contradicts although the access agrees', () => {
	for (const change of [
		{ created_at: '2026-03-01T07:00:00Z' },
		{ revoked_at: '2026-03-01T13:00:00Z' }
	]) {
		const result = compare((copy) => Object.assign(copy.grants[0], change));
		assert.deepEqual(found(result), ['unknown grant_differs restored.grants[0]']);
		assert.deepEqual(result.findings[0].fields, Object.keys(change));
		assert.equal(result.grants.matched, 2);
	}
});

test('reports records it cannot place instead of dropping them', () => {
	const cases = [
		[(copy) => delete copy.versions[0].created_at, 'unknown version_unreadable'],
		[
			(copy) => (copy.versions[0].created_at = '2026-02-31T09:00:00Z'),
			'unknown version_unreadable'
		],
		[(copy) => (copy.versions[0].size = null), 'unknown version_unreadable'],
		[(copy) => (copy.versions[0].sha256 = null), 'unknown version_unreadable'],
		[(copy) => (copy.grants[0].access = 'admin'), 'unknown grant_unreadable'],
		[(copy) => delete copy.grants[0].revoked_at, 'unknown grant_unreadable']
	];
	for (const [change, problem] of cases) {
		const result = compare(change);
		const list = problem.includes('grant') ? 'grants' : 'versions';
		assert.deepEqual(found(result), [`${problem} restored.${list}[0]`]);
		assert.equal(result[list].matched, result[list].expected - 1);
	}
	const repeated = compare((copy) => {
		copy.versions.push(copy.versions[0]);
		copy.totals.versions++;
	});
	assert.deepEqual(found(repeated), ['wrong version_repeated restored.versions[6]']);
});

test('does not call a version missing when the listing itself is incomplete', () => {
	const short = compare((copy) => copy.versions.splice(2, 1));
	assert.deepEqual(short.findings, [
		{
			section: 'inventory',
			result: 'wrong',
			problem: 'total_differs',
			at: 'restored.versions',
			expected: 6,
			actual: 5
		},
		{
			section: 'inventory',
			result: 'unknown',
			problem: 'version_missing',
			at: 'source.versions[2]'
		}
	]);
	const unnamed = compare((copy) => delete copy.versions[2].key);
	assert.deepEqual(found(unnamed), [
		'unknown version_unreadable restored.versions[2]',
		'unknown version_missing source.versions[2]'
	]);
	const shortSource = compare((copy, source) => source.versions.splice(2, 1));
	assert.deepEqual(found(shortSource), [
		'wrong total_differs source.versions',
		'unknown version_unaccounted restored.versions[2]'
	]);
	const early = compare((copy) => (copy.taken_at = '2026-03-01T11:59:59Z'));
	assert.deepEqual(found(early), [
		'unknown listing_before_cutoff restored.versions',
		'unknown listing_before_cutoff restored.grants'
	]);
	const uncounted = compare((copy) => delete copy.totals);
	assert.deepEqual(found(uncounted), [
		'unknown total_missing restored.versions',
		'unknown total_missing restored.grants'
	]);
});

test('does not pass when there is nothing to compare', () => {
	const empty = { taken_at: sample.cutoff, totals: { versions: 0, grants: 0 } };
	const nothing = { ...empty, versions: [], grants: [] };
	assert.deepEqual(found(compareInventories(nothing, nothing, cutoff)), [
		'unknown nothing_to_compare source.versions',
		'unknown nothing_to_compare source.grants'
	]);
	assert.equal(
		compareInventories(undefined, sample.restored, cutoff).findings.some(
			(finding) => finding.problem === 'listing_missing'
		),
		true
	);
});
