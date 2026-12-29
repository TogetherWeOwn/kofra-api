import assert from 'node:assert/strict';

const TB = 1_000_000_000_000;
const operations = [
	['2027-02-28T00:59:59+01:00', 'GetObject', 3 * TB],
	['2027-02-27T08:00:00Z', 'PutObject', TB],
	['2027-02-28T00:00:00Z', 'GetObject', 5 * TB],
	['2027-02-27T20:00:00Z', 'GetObject', 2 * TB],
	['2027-02-28T01:00:00Z', 'HeadObject', 0],
	['2027-02-01T10:00:00Z', 'GetObject', 4 * TB]
];

const bill = {
	'2027-02-01 GetObject': { requests: 1, bytes: 4 * TB },
	'2027-02-27 GetObject': { requests: 2, bytes: 5 * TB },
	'2027-02-27 PutObject': { requests: 1, bytes: TB },
	'2027-02-28 GetObject': { requests: 1, bytes: 5 * TB },
	'2027-02-28 HeadObject': { requests: 1, bytes: 0 }
};

function group(events) {
	const lines = {};
	for (const [at, operation, bytes] of events) {
		const day = new Date(at).toISOString().slice(0, 10);
		const line = (lines[`${day} ${operation}`] ??= { requests: 0, bytes: 0 });
		line.requests++;
		line.bytes += bytes;
	}
	return lines;
}

function unmatched(lines) {
	const differences = [];
	for (const key of new Set([...Object.keys(bill), ...Object.keys(lines)])) {
		const expected = bill[key] ?? null;
		const actual = lines[key] ?? null;
		if (expected?.requests !== actual?.requests || expected?.bytes !== actual?.bytes)
			differences.push({ key, expected, actual });
	}
	return differences;
}

const lines = group(operations);

export function operationUsage(at) {
	const day = new Date(at * 1000).toISOString().slice(0, 10);
	return {
		stored_bytes: 2 * TB,
		downloaded_bytes: lines[`${day} GetObject`]?.bytes ?? 0,
		uploaded_bytes: lines[`${day} PutObject`]?.bytes ?? 0,
		requests_approx: Object.entries(lines)
			.filter(([key]) => key.startsWith(day))
			.reduce((total, [, line]) => total + line.requests, 0)
	};
}

export function checkOperations() {
	assert.deepEqual(unmatched(lines), []);
	for (const [day, downloads, uploads, requests] of [
		[1, 4 * TB, 0, 1],
		[27, 5 * TB, TB, 3],
		[28, 5 * TB, 0, 2]
	]) {
		assert.deepEqual(operationUsage(Date.UTC(2027, 1, day) / 1000), {
			stored_bytes: 2 * TB,
			downloaded_bytes: downloads,
			uploaded_bytes: uploads,
			requests_approx: requests
		});
	}

	const changed = structuredClone(operations);
	changed[0][2] -= TB;
	changed[4][1] = 'ListObjects';
	changed.push(['2027-02-27T11:00:00Z', 'PutObject', 0]);
	assert.deepEqual(unmatched(group(changed)), [
		{
			key: '2027-02-27 GetObject',
			expected: { requests: 2, bytes: 5 * TB },
			actual: { requests: 2, bytes: 4 * TB }
		},
		{
			key: '2027-02-27 PutObject',
			expected: { requests: 1, bytes: TB },
			actual: { requests: 2, bytes: TB }
		},
		{
			key: '2027-02-28 HeadObject',
			expected: { requests: 1, bytes: 0 },
			actual: null
		},
		{
			key: '2027-02-28 ListObjects',
			expected: null,
			actual: { requests: 1, bytes: 0 }
		}
	]);
}
