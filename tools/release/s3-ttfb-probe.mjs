import { createHash, randomBytes } from 'node:crypto';
import { appendFile } from 'node:fs/promises';
import { setTimeout as delay } from 'node:timers/promises';
import { pathToFileURL } from 'node:url';
import { AwsClient } from 'aws4fetch';

const OBJECT = 'lanes/s3ttfbprobe/sample';
const SAMPLE_BYTES = 32;
const REQUEST_TIMEOUT_MS = 10_000;
const EMPTY_HASH = createHash('sha256').digest('hex');

class ProbeError extends Error {}

function settings(env) {
	const target = env.S3_TTFB_PROBE_TARGET;
	const bucket = env.S3_TTFB_PROBE_BUCKET;
	const { S3_TTFB_PROBE_KEY_ID: keyId, S3_TTFB_PROBE_KEY_SECRET: keySecret } = env;
	const origin = URL.parse(env.S3_ENDPOINT ?? '');
	if (
		!['staging', 'production'].includes(target) ||
		!new RegExp(`^kofra-s3-probe-${target}-[a-z0-9]{8,24}$`).test(bucket ?? '') ||
		!origin ||
		origin.protocol !== 'https:' ||
		origin.username ||
		origin.password ||
		origin.pathname !== '/' ||
		origin.search ||
		origin.hash ||
		!keyId ||
		!keySecret
	) {
		throw new ProbeError('S3 probe settings are missing or invalid');
	}
	return {
		target,
		bucketUrl: new URL(`/${bucket}`, origin),
		signer: new AwsClient({
			accessKeyId: keyId,
			secretAccessKey: keySecret,
			service: 's3',
			region: 'auto'
		})
	};
}

async function exchange(signer, fetch, method, url, expected, body, read) {
	const headers = {
		'x-amz-content-sha256': body ? createHash('sha256').update(body).digest('hex') : EMPTY_HASH
	};
	if (body) headers['content-type'] = 'application/octet-stream';
	const stage = method === 'HEAD' && expected === 200 ? 'HEAD bucket' : method;
	let response;
	try {
		const request = await signer.sign(url, {
			method,
			headers,
			body,
			aws: { allHeaders: true },
			redirect: 'manual',
			signal: AbortSignal.timeout(REQUEST_TIMEOUT_MS)
		});
		const started = performance.now();
		response = await fetch(request);
		const headersMs = performance.now() - started;
		if (response.status !== expected) {
			throw new ProbeError(`${stage} returned HTTP ${response.status} (expected ${expected})`);
		}
		return read ? await read(response, started, headersMs) : headersMs;
	} catch (error) {
		if (error instanceof ProbeError) throw error;
		throw new ProbeError(`${stage} failed or timed out`);
	} finally {
		// Avoid reading S3 diagnostics, which can include a signed request or object path.
		await response?.body?.cancel().catch(() => {});
	}
}

async function readSample(response, expected, started, headersMs) {
	if (response.headers.get('content-length') !== String(expected.length) || !response.body) {
		throw new ProbeError('GET returned an unexpected sample length');
	}
	let firstByteMs;
	let offset = 0;
	for await (const chunk of response.body) {
		if (chunk.length === 0) continue;
		firstByteMs ??= performance.now() - started;
		if (!expected.subarray(offset, offset + chunk.length).equals(chunk)) {
			throw new ProbeError('GET returned unexpected sample bytes');
		}
		offset += chunk.length;
	}
	if (offset !== expected.length) throw new ProbeError('GET ended before all sample bytes arrived');
	return { headersMs, firstByteMs };
}

export async function runS3Probe(env, mode, fetch = globalThis.fetch) {
	if (mode !== '--run' && mode !== '--cleanup') throw new ProbeError('Invalid S3 probe mode');
	const { target, bucketUrl, signer } = settings(env);
	const objectUrl = new URL(`${bucketUrl.pathname}/${OBJECT}`, bucketUrl);
	const send = (method, url, expected, body, read) =>
		exchange(signer, fetch, method, url, expected, body, read);
	const removeSample = async () => {
		for (let attempt = 1; ; attempt++) {
			try {
				await send('DELETE', objectUrl, 204);
				await send('HEAD', objectUrl, 404);
				return;
			} catch (error) {
				if (attempt === 3) throw new ProbeError(`S3 sample cleanup unconfirmed. ${error.message}`);
				await delay(500 * attempt);
			}
		}
	};

	await send('HEAD', bucketUrl, 200);
	// Recover an interrupted run before reusing the one reserved key.
	await removeSample();
	if (mode === '--cleanup') return { target, cleanup: 'verified' };

	const sample = randomBytes(SAMPLE_BYTES);
	let putMs, get;
	try {
		putMs = await send('PUT', objectUrl, 200, sample);
		get = await send('GET', objectUrl, 200, undefined, (response, started, headersMs) =>
			readSample(response, sample, started, headersMs)
		);
	} finally {
		// PUT can commit even when the response is lost.
		await removeSample();
	}
	return {
		target,
		sample_bytes: SAMPLE_BYTES,
		put_headers_ms: Math.round(putMs),
		get_headers_ms: Math.round(get.headersMs),
		get_first_body_byte_ms: Math.round(get.firstByteMs),
		cleanup: 'verified'
	};
}

async function main() {
	const result = await runS3Probe(process.env, process.argv[2]);
	const line = JSON.stringify({ event: 's3_ttfb_probe', ...result });
	console.log(line);
	if (process.env.GITHUB_STEP_SUMMARY) {
		await appendFile(
			process.env.GITHUB_STEP_SUMMARY,
			`### S3 first-byte probe\n\n\`\`\`json\n${line}\n\`\`\`\n`
		);
	}
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
	main().catch((error) => {
		console.error(error instanceof ProbeError ? error.message : 'S3 probe failed');
		process.exitCode = 1;
	});
}
