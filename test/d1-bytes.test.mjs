import assert from 'node:assert/strict';
import test from 'node:test';
import { decodeBytes } from '../workers/kofra-api/src/d1-bytes.mjs';

test('D1 byte arrays preserve every byte value and empty BLOBs', () => {
	const values = Array.from({ length: 256 }, (_, i) => i);
	assert.deepEqual(decodeBytes(values), Uint8Array.from(values));
	assert.deepEqual(decodeBytes([]), new Uint8Array());
	assert.deepEqual(decodeBytes([-0]), Uint8Array.of(0));
});

test('D1 byte arrays refuse values that a typed array would coerce', () => {
	for (const value of [-1, 256, 1.5, NaN, Infinity, '1', true, null, undefined, 1n, {}, [1]]) {
		assert.equal(decodeBytes([0, value, 255]), undefined);
	}
	assert.equal(decodeBytes(new Array(1)), undefined);
});
