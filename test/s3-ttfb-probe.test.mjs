import assert from 'node:assert/strict';
import { createHash } from 'node:crypto';
import test from 'node:test';
import { setTimeout as delay } from 'node:timers/promises';
import { runS3Probe } from '../tools/release/s3-ttfb-probe.mjs';

const config = {
	S3_ENDPOINT: 'https://storage.example.com',
	S3_TTFB_PROBE_TARGET: 'staging',
	S3_TTFB_PROBE_BUCKET: 'kofra-s3-probe-staging-example1',
	S3_TTFB_PROBE_KEY_ID: 'EXAMPLEKEY',
	S3_TTFB_PROBE_KEY_SECRET: 'example-secret'
};
const bucketPath = `/${config.S3_TTFB_PROBE_BUCKET}`;
const objectPath = `${bucketPath}/lanes/s3ttfbprobe/sample`;

function fixture({ losePutResponse = false, corruptGet = false, refuseBucket = false } = {}) {
	const calls = [];
	let sample = Buffer.from('left by a previous run');
	const fetch = async (request) => {
		const { pathname, search } = new URL(request.url);
		calls.push(`${request.method} ${pathname}`);
		assert.equal(search, '');
		assert.equal(request.redirect, 'manual');
		assert.equal(request.signal.aborted, false);
		assert.match(request.headers.get('authorization'), /Credential=EXAMPLEKEY\/\d+\/auto\/s3\//);
		if (pathname === bucketPath) {
			assert.equal(request.method, 'HEAD');
			return new Response(null, { status: refuseBucket ? 404 : 200 });
		}
		assert.equal(pathname, objectPath);
		switch (request.method) {
			case 'PUT':
				sample = Buffer.from(await request.arrayBuffer());
				assert.equal(sample.length, 32);
				assert.match(request.headers.get('authorization'), /SignedHeaders=content-type;/);
				assert.equal(
					request.headers.get('x-amz-content-sha256'),
					createHash('sha256').update(sample).digest('hex')
				);
				if (losePutResponse) throw new Error('untrusted diagnostic');
				return new Response(null);
			case 'GET': {
				const bytes = Buffer.from(sample);
				if (corruptGet) bytes[0] ^= 1;
				return new Response(
					new ReadableStream({
						async start(controller) {
							await delay(30);
							controller.enqueue(bytes.subarray(0, 1));
							controller.enqueue(bytes.subarray(1));
							controller.close();
						}
					}),
					{ headers: { 'content-length': String(bytes.length) } }
				);
			}
			case 'DELETE':
				sample = undefined;
				return new Response(null, { status: 204 });
			case 'HEAD':
				return new Response(null, { status: sample ? 200 : 404 });
			default:
				assert.fail('Unexpected S3 method');
		}
	};
	return { fetch, calls, empty: () => sample === undefined };
}

test('reads the first byte after the headers and verifies removal of the only object', async () => {
	const store = fixture();
	const result = await runS3Probe(config, '--run', store.fetch);
	assert.deepEqual(store.calls, [
		`HEAD ${bucketPath}`,
		`DELETE ${objectPath}`,
		`HEAD ${objectPath}`,
		`PUT ${objectPath}`,
		`GET ${objectPath}`,
		`DELETE ${objectPath}`,
		`HEAD ${objectPath}`
	]);
	assert.equal(result.sample_bytes, 32);
	assert.ok(result.get_first_body_byte_ms - result.get_headers_ms >= 15);
	assert.equal(result.cleanup, 'verified');
	assert.equal(store.empty(), true);
});

test('cleans up a committed PUT whose response was lost', async () => {
	const store = fixture({ losePutResponse: true });
	await assert.rejects(
		runS3Probe(config, '--run', store.fetch),
		/^Error: PUT failed or timed out$/
	);
	assert.deepEqual(store.calls.slice(-2), [`DELETE ${objectPath}`, `HEAD ${objectPath}`]);
	assert.equal(store.empty(), true);
});

test('rejects a corrupt GET and still cleans up', async () => {
	const store = fixture({ corruptGet: true });
	await assert.rejects(runS3Probe(config, '--run', store.fetch), /unexpected sample bytes/);
	assert.equal(store.empty(), true);
});

test('cleans up a previous run without uploading in cleanup mode', async () => {
	const store = fixture();
	assert.deepEqual(await runS3Probe(config, '--cleanup', store.fetch), {
		target: 'staging',
		cleanup: 'verified'
	});
	assert.deepEqual(store.calls, [
		`HEAD ${bucketPath}`,
		`DELETE ${objectPath}`,
		`HEAD ${objectPath}`
	]);
	assert.equal(store.empty(), true);
});

test('an unconfirmed bucket or wrong environment prevents all object operations', async () => {
	const store = fixture({ refuseBucket: true });
	await assert.rejects(runS3Probe(config, '--run', store.fetch), /HEAD bucket returned HTTP 404/);
	await assert.rejects(
		runS3Probe({ ...config, S3_TTFB_PROBE_TARGET: 'production' }, '--run', store.fetch),
		/S3 probe settings are missing or invalid/
	);
	assert.deepEqual(store.calls, [`HEAD ${bucketPath}`]);
});
