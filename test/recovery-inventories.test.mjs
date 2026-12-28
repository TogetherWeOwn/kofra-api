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

test('finds a version restored to another workspace or bucket', () => {
	for (const place of [{ workspace: 'ws_north_example' }, { bucket: 'photos-example' }]) {
		const result = compare((copy) => Object.assign(copy.versions[4], place));
		assert.deepEqual(found(result), [
			'wrong version_missing source.versions[4]',
			'wrong version_unaccounted restored.versions[4]'
		]);
	}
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

test('takes the latest version from the source flags when no later version exists', () => {
	const flags = (inventory, latest) => {
		inventory.versions[1].created_at = inventory.versions[0].created_at;
		for (const row of inventory.versions.slice(0, 2))
			row.is_latest = latest.includes(row.version_id);
	};
	const served = (inSource, inCopy) =>
		found(
			compare((copy, source) => {
				flags(source, inSource);
				flags(copy, inCopy);
			})
		);
	assert.deepEqual(served(['v1'], ['v1']), []);
	assert.deepEqual(served(['v1'], ['v2']), ['wrong latest_differs restored.versions[0]']);

	const unflagged = compare((copy, source) => (source.versions[1].is_latest = false));
	assert.deepEqual(found(unflagged), ['unknown latest_unclear source.versions[0]']);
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

test('checks which version is the latest when only some later versions came back', () => {
	const at = (minute) => ({ created_at: `2026-03-01T12:0${minute}:00Z`, is_latest: false });
	const partial = (latest) =>
		compare((copy, source) => {
			const [, second] = source.versions;
			const later = { ...second, ...at(1), version_id: 'v3' };
			source.versions.push(later, { ...second, ...at(4), version_id: 'v4', is_latest: true });
			source.totals.versions += 2;
			second.is_latest = false;
			copy.versions.push({ ...later });
			copy.totals.versions++;
			for (const row of copy.versions)
				if (row.key === 'a.jpg') row.is_latest = latest.includes(row.version_id);
		});
	assert.deepEqual(found(partial(['v3'])), []);
	assert.deepEqual(found(partial(['v2'])), []);
	assert.deepEqual(found(partial(['v1'])), ['wrong latest_differs restored.versions[1]']);
	for (const latest of [[], ['v2', 'v3']])
		assert.deepEqual(found(partial(latest)), ['unknown latest_unclear restored.versions[0]']);
});

test('finds a deleted object that is readable again', () => {
	const result = compare((copy, source) => {
		const marker = {
			...source.versions[3],
			version_id: 'v3',
			created_at: '2026-03-01T12:01:00Z',
			is_latest: false
		};
		const back = { ...source.versions[2], version_id: 'v4', is_latest: true };
		back.created_at = '2026-03-01T12:04:00Z';
		source.versions[3].is_latest = false;
		source.versions.push(marker, back);
		source.totals.versions += 2;
		copy.versions.push(marker);
		copy.totals.versions++;
		copy.versions[2].is_latest = true;
		copy.versions[3].is_latest = false;
	});
	assert.deepEqual(found(result), ['wrong latest_differs restored.versions[3]']);
});

test('checks the latest version of an object written only after the cutoff', () => {
	const partial = (latest) =>
		compare((copy, source) => {
			for (const minute of [1, 2, 3]) {
				const row = {
					...source.versions[0],
					key: 'new.jpg',
					version_id: `v${minute}`,
					created_at: `2026-03-01T12:0${minute}:00Z`
				};
				source.versions.push({ ...row, is_latest: minute === 3 });
				source.totals.versions++;
				if (minute === 3) continue;
				copy.versions.push({ ...row, is_latest: row.version_id === latest });
				copy.totals.versions++;
			}
		});
	assert.deepEqual(found(partial('v2')), []);
	assert.deepEqual(found(partial('v1')), ['wrong latest_differs restored.versions[6]']);
});

test('does not choose between later versions with equal times', () => {
	const partial = (held, latest, newest = 'v5', change = () => {}) =>
		found(
			compare((copy, source) => {
				source.versions[1].is_latest = copy.versions[1].is_latest = false;
				for (const [version_id, minute] of [
					['v3', 1],
					['v4', 1],
					['v5', 4]
				]) {
					if (version_id > newest) continue;
					const created_at = `2026-03-01T12:0${minute}:00Z`;
					const row = { ...source.versions[1], version_id, created_at };
					source.versions.push({ ...row, is_latest: version_id === newest });
					source.totals.versions++;
					if (!held.includes(version_id)) continue;
					copy.versions.push(row);
					copy.totals.versions++;
				}
				for (const row of copy.versions)
					if (row.key === 'a.jpg') row.is_latest = row.version_id === latest;
				change(source);
			})
		);
	assert.deepEqual(partial(['v3', 'v4'], 'v3'), ['unknown latest_unclear restored.versions[6]']);
	assert.deepEqual(partial(['v3', 'v4'], 'v4'), ['unknown latest_unclear restored.versions[7]']);
	const twoLatest = (source) => (source.versions[7].is_latest = true);
	assert.deepEqual(partial(['v3', 'v4'], 'v3', 'v5', twoLatest), [
		'unknown latest_unclear restored.versions[6]'
	]);
	// Nothing to choose: the latest at the cutoff, the only one that came back, or the source's latest.
	assert.deepEqual(partial(['v3', 'v4'], 'v2'), []);
	assert.deepEqual(partial(['v3'], 'v3'), []);
	assert.deepEqual(partial(['v3', 'v4'], 'v4', 'v4'), []);
});

test('counts what happened exactly at the cutoff', () => {
	const at = sample.cutoff;
	const written = compare((copy, source) => {
		for (const side of [copy, source]) side.versions[0].created_at = at;
		for (const side of [copy, source]) side.grants[0].created_at = side.grants[0].changed_at = at;
	});
	assert.equal(written.versions.expected, 6);
	assert.equal(written.grants.expected, 3);
	assert.equal(written.grants.matched, 3);
	const revoked = compare((copy, source) => (source.grants[0].revoked_at = at));
	assert.deepEqual(found(revoked), ['wrong grant_access_differs restored.grants[0]']);
	assert.equal(revoked.findings[0].expected, 'none');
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

test('does not trust a date later than the list that holds it', () => {
	const add = (inventory, kind, change) => {
		inventory[kind].push({ ...inventory[kind][0], ...change });
		inventory.totals[kind]++;
	};
	const version = (created_at) => ({ key: 'new.jpg', is_latest: true, created_at });
	const grant = (at) => ({ key_id: 'key_new', created_at: at, changed_at: at });
	const { taken_at } = sample.source;
	const after = '2026-03-01T12:05:00.001Z';

	for (const [kind, row, problem] of [
		['versions', version, 'unknown version_after_listing source.versions[7]'],
		['grants', grant, 'unknown grant_after_listing source.grants[4]']
	]) {
		assert.deepEqual(found(compare((copy, source) => add(source, kind, row(after)))), [problem]);
		assert.deepEqual(found(compare((copy, source) => add(source, kind, row(taken_at)))), []);
	}

	const revoked = compare((copy, source) => (source.grants[0].revoked_at = after));
	assert.deepEqual(found(revoked), ['unknown grant_after_listing source.grants[0]']);

	const restored = compare((copy, source) => {
		copy.taken_at = '2026-03-01T12:01:00Z';
		for (const side of [source, copy]) add(side, 'versions', version('2026-03-01T12:03:00Z'));
	});
	assert.deepEqual(found(restored), ['unknown version_after_listing restored.versions[6]']);

	const undated = compare((copy, source) => delete source.taken_at);
	assert.deepEqual(found(undated), [
		'unknown listing_before_cutoff source.versions',
		'unknown listing_before_cutoff source.grants'
	]);
});

test('does not accept a later grant that the source has revoked since', () => {
	const at = '2026-03-01T12:01:00Z';
	const result = compare((copy, source) => {
		for (const side of [source, copy]) {
			const row = { ...side.grants[0], key_id: 'key_new', created_at: at, changed_at: at };
			side.grants.push(row);
			side.totals.grants++;
		}
		source.grants.at(-1).revoked_at = '2026-03-01T12:04:00Z';
	});
	assert.deepEqual(found(result), ['unknown grant_differs restored.grants[4]']);
	assert.deepEqual(result.findings[0].fields, ['revoked_at']);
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
		[(copy) => delete copy.grants[0].revoked_at, 'unknown grant_unreadable'],
		[(copy) => (copy.grants[0].changed_at = '2026-03-01T07:59:59Z'), 'unknown grant_unreadable'],
		[(copy) => (copy.grants[0].revoked_at = '2026-03-01T07:59:59Z'), 'unknown grant_unreadable']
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
