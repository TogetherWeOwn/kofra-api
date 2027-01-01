import assert from 'node:assert/strict';
import { test } from 'node:test';
import { assertCheckoutRefusalRequestId } from '../workers/kofra-api/e2e/tests/checkout-guard.mjs';

function refusal(bodyId, headerId) {
	const headers = new Headers();
	if (headerId !== undefined) headers.set('kofra-request-id', headerId);
	return { headers, json: { request_id: bodyId } };
}

test('checkout refusals accept matching opaque IDs on the original attempt and retry', () => {
	assertCheckoutRefusalRequestId(refusal('first-attempt', 'first-attempt'));
	assertCheckoutRefusalRequestId(refusal('second-attempt', 'second-attempt'));
});

test('a checkout refusal rejects a mismatched body ID with the req_ prefix', () => {
	assert.throws(
		() => assertCheckoutRefusalRequestId(refusal('req_x', 'req_current')),
		/checkout refusal request_id matches Kofra-Request-Id/
	);
});

test('a checkout retry rejects the previous refusal ID under its own response header', () => {
	assertCheckoutRefusalRequestId(refusal('req_previous', 'req_previous'));
	assert.throws(
		() => assertCheckoutRefusalRequestId(refusal('req_previous', 'req_current')),
		/checkout refusal request_id matches Kofra-Request-Id/
	);
});

test('a checkout refusal requires both the header and the body ID', () => {
	for (const headerId of [undefined, '']) {
		assert.throws(
			() => assertCheckoutRefusalRequestId(refusal('req_current', headerId)),
			/checkout refusal has a Kofra-Request-Id header/
		);
	}
	assert.throws(
		() => assertCheckoutRefusalRequestId(refusal(undefined, 'req_current')),
		/checkout refusal request_id matches Kofra-Request-Id/
	);
});
