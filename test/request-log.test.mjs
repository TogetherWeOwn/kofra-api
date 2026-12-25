import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { registerHooks } from 'node:module';
import { test } from 'node:test';

import {
	BODY_BYTES_HEADER,
	INTERNAL_ERROR,
	OPERATION_HEADER,
	PROBLEM_HEADER,
	REQUEST_ID_HEADER,
	requestId,
	served
} from '../workers/kofra-api/request-log.mjs';

const ID = /^req_[0-9a-hjkmnp-tv-z]{26}$/;
const RAY = 'a634c5475fe2fe80';

function request(url = 'https://api.example.test/v1/buckets/member-photos?token=secret', headers) {
	return new Request(url, {
		headers: {
			'cf-ray': RAY,
			authorization: 'Bearer kfr_secret-token',
			cookie: 'session=secret',
			...headers
		}
	});
}

async function serve(req, handle, entry = 'public') {
	const lines = [];
	let clock = 1_000;
	const response = await served(req, entry, handle, {
		now: () => (clock += 7),
		log: (line) => lines.push(line)
	});
	assert.equal(lines.length, 1, 'one line per request');
	const text = JSON.stringify(lines[0]);
	for (const secret of ['secret', 'member-photos', 'Bearer'])
		assert.ok(!text.includes(secret), `the line holds no ${secret}: ${text}`);
	return { response, line: lines[0] };
}

function problem(code, status, id = 'req_01m8sm127aj2a4f4pehy6e45q5') {
	return new Response(JSON.stringify({ code, status, request_id: id }), {
		status,
		headers: {
			'Content-Type': 'application/problem+json',
			[REQUEST_ID_HEADER]: id,
			[OPERATION_HEADER]: 'buckets.get',
			[PROBLEM_HEADER]: code
		}
	});
}

test('request IDs have the Rust IDs’ shape and sort by time', () => {
	const a = requestId(1_763_546_400_000, new Uint8Array(10).fill(0xff));
	const b = requestId(1_763_546_400_001, new Uint8Array(10));
	assert.match(a, ID);
	assert.ok(a < b);
	assert.equal(requestId(0, new Uint8Array(10)), `req_${'0'.repeat(26)}`);
	assert.equal(requestId(1, new Uint8Array(10)), `req_${'0'.repeat(9)}1${'0'.repeat(16)}`);
});

test('a success is logged once with its ID, ray, operation and numbers', async () => {
	const id = 'req_01m8sm127aj2a4f4pehy6e45q5';
	const original = new Response('{"buckets":[]}', {
		status: 200,
		headers: {
			[REQUEST_ID_HEADER]: id,
			[OPERATION_HEADER]: 'buckets.list',
			[PROBLEM_HEADER]: 'internal_error',
			'content-length': '14'
		}
	});
	const { response, line } = await serve(
		request(undefined, { 'content-length': '0' }),
		async () => original
	);
	assert.equal(response, original);
	assert.equal(response.status, 200);
	assert.equal(response.headers.get(REQUEST_ID_HEADER), id);
	assert.equal(response.headers.get(OPERATION_HEADER), null, 'the operation header never leaves');
	assert.equal(response.headers.get(PROBLEM_HEADER), null, 'the problem header never leaves');
	assert.equal(await response.text(), '{"buckets":[]}');
	assert.deepEqual(line, {
		msg: 'request',
		requestId: id,
		cfRay: RAY,
		entry: 'public',
		method: 'GET',
		op: 'buckets.list',
		status: 200,
		durationMs: 7,
		bytesIn: 0,
		bytesOut: 14,
		errorClass: null
	});
});

test('an immutable redirect keeps its status and location and gets a request ID', async () => {
	const location = 'https://api.example.test/v1/buckets';
	const redirect = Response.redirect(location, 307);
	const { response, line } = await serve(request(), async () => redirect);
	assert.equal(response.status, 307);
	assert.equal(response.headers.get('Location'), location);
	assert.match(response.headers.get(REQUEST_ID_HEADER), ID);
	assert.equal(line.requestId, response.headers.get(REQUEST_ID_HEADER));
	assert.equal(redirect.headers.get(REQUEST_ID_HEADER), null);
});

test('a problem answer is logged under its problem code', async () => {
	const { response, line } = await serve(request(), async () => problem('unauthenticated', 401));
	assert.equal(response.status, 401);
	assert.equal(line.errorClass, 'unauthenticated');
	assert.equal(line.op, 'buckets.get');
	assert.equal(response.headers.get(PROBLEM_HEADER), null, 'the problem header never leaves');
	assert.equal(line.requestId, response.headers.get(REQUEST_ID_HEADER));
	assert.equal((await response.json()).code, 'unauthenticated', 'the body is still readable');
});

test('the serialized body byte count is logged and stripped from the response', async () => {
	const body = '{"name":"café"}';
	const byteLength = Buffer.byteLength(body);
	const { response, line } = await serve(
		request(),
		async () => new Response(body, { headers: { [BODY_BYTES_HEADER]: String(byteLength) } })
	);
	assert.equal(line.bytesOut, byteLength);
	assert.equal(response.headers.get(BODY_BYTES_HEADER), null);
	assert.equal(await response.text(), body);
});

test('HEAD and bodyless responses log zero bytes', async () => {
	const head = new Request('https://api.example.test/v1/buckets', { method: 'HEAD' });
	const { line: headLine } = await serve(
		head,
		async () => new Response('body', { headers: { [BODY_BYTES_HEADER]: '4' } })
	);
	const { line: emptyLine } = await serve(
		request(),
		async () => new Response(null, { status: 204 })
	);
	assert.equal(headLine.bytesOut, 0);
	assert.equal(emptyLine.bytesOut, 0);
});

test('an answer with a missing or empty ID gets one', async () => {
	for (const existingId of [null, '']) {
		const headers = new Headers({ 'Cache-Control': 'no-store' });
		if (existingId !== null) headers.set(REQUEST_ID_HEADER, existingId);
		const { response, line } = await serve(
			request(),
			async () => new Response(null, { status: 404, headers })
		);
		assert.equal(response.status, 404);
		assert.match(response.headers.get(REQUEST_ID_HEADER), ID);
		assert.equal(response.headers.get('cache-control'), 'no-store');
		assert.equal(line.requestId, response.headers.get(REQUEST_ID_HEADER));
		assert.equal(line.op, 'unrouted');
		assert.equal(line.errorClass, 'http_404');
	}
});

test('a throw is answered 500 internal_error with an ID, logging only the error class', async () => {
	const { response, line } = await serve(
		request(),
		async () => {
			throw new TypeError('bucket member-photos with token secret');
		},
		'console'
	);
	assert.equal(response.status, 500);
	assert.equal(response.headers.get('content-type'), 'application/problem+json');
	const id = response.headers.get(REQUEST_ID_HEADER);
	assert.match(id, ID);
	const body = await response.text();
	assert.deepEqual(JSON.parse(body), { ...INTERNAL_ERROR, request_id: id });
	assert.equal(line.bytesOut, Buffer.byteLength(body));
	assert.equal(response.headers.get(BODY_BYTES_HEADER), null);
	assert.equal(line.requestId, id);
	assert.equal(line.entry, 'console');
	assert.equal(line.errorClass, 'thrown');
	assert.equal(line.status, 500);
});

test('a ray ID is logged without its data center suffix', async () => {
	const { line } = await serve(request(undefined, { 'cf-ray': `${RAY}-CDG` }), async () =>
		problem('not_found', 404)
	);
	assert.equal(line.cfRay, RAY);
});

test('a throw is never read, even one with a hostile name', async () => {
	const { response, line } = await serve(request(), async () => {
		throw {
			get name() {
				throw new Error('read');
			},
			message: 'secret'
		};
	});
	assert.equal(response.status, 500);
	assert.equal(line.errorClass, 'thrown');
});

test('a problem body is passed on unread', async () => {
	let pulled = 0;
	const body = new ReadableStream({
		pull(controller) {
			pulled++;
			controller.enqueue(new TextEncoder().encode('{"code":"validation_failed"}'));
			controller.close();
		}
	});
	const { response, line } = await serve(
		request(),
		async () =>
			new Response(body, {
				status: 422,
				headers: {
					'Content-Type': 'application/problem+json',
					[PROBLEM_HEADER]: 'validation_failed'
				}
			})
	);
	assert.equal(line.errorClass, 'validation_failed');
	assert.equal(line.bytesOut, null);
	assert.ok(pulled <= 1, 'at most the first chunk is buffered by the stream itself');
	assert.equal(await response.text(), '{"code":"validation_failed"}');
});

test('values that are not what they claim to be are not logged', async () => {
	const { line } = await serve(
		request(undefined, { 'cf-ray': 'member@example.com', 'content-length': '12abc' }),
		async () =>
			new Response(null, {
				status: 204,
				headers: {
					[REQUEST_ID_HEADER]: 'req_x',
					[OPERATION_HEADER]: '/v1/buckets/member-photos',
					[PROBLEM_HEADER]: 'member photos'
				}
			})
	);
	assert.equal(line.cfRay, null);
	assert.equal(line.op, 'unrouted');
	assert.equal(line.bytesIn, null);
});

test('the internal error matches the catalogue', () => {
	const catalogue = JSON.parse(readFileSync(new URL('../generated/errors.json', import.meta.url)));
	const entry = (catalogue.errors ?? catalogue).find((e) => e.code === 'internal_error');
	for (const key of ['type', 'title', 'status', 'code', 'hint', 'docs_url', 'retryable'])
		assert.equal(INTERNAL_ERROR[key], entry[key], key);
	assert.equal(INTERNAL_ERROR.detail, `${entry.title}.`);
});

test('the release bundle ships every module entry.mjs imports', () => {
	const entry = readFileSync(new URL('../workers/kofra-api/entry.mjs', import.meta.url), 'utf8');
	const release = readFileSync(
		new URL('../.github/workflows/build-bundle.yml', import.meta.url),
		'utf8'
	);
	const shipped = release.match(/cp -a workers\/kofra-api\/\{([^}]+)\} release-bundle\/api\//);
	assert.ok(shipped, 'build-bundle.yml copies the API bundle');
	const files = shipped[1].split(',');
	for (const [, path] of entry.matchAll(/from '\.\/([^/']+)/g))
		assert.ok(files.includes(path), `${path} is shipped`);
});

test('HTTP entry points scrub roots and use fixed route labels', async () => {
	const entryUrl = new URL('../workers/kofra-api/entry.mjs', import.meta.url).href;
	const hooks = registerHooks({
		resolve(specifier, context, nextResolve) {
			if (context.parentURL === entryUrl) {
				if (specifier === 'cloudflare:workers')
					return nextResolve(
						'data:text/javascript,export class WorkerEntrypoint { constructor(ctx, env) { this.ctx = ctx; this.env = env } }',
						context
					);
				if (specifier === './build/index.js')
					return nextResolve(
						`data:text/javascript,${encodeURIComponent(`
							export default class Api {
								constructor(ctx, env) {
									globalThis.apiEnvs?.push(env);
								}
								fetch(req) {
									if (new URL(req.url).pathname === '/public/v1/plans') {
										return new Response('{}', { headers: { 'Kofra-Operation': 'plans' } });
									}
									throw new Error('wasm trap');
								}
							}
						`)}`,
						context
					);
			}
			return nextResolve(specifier, context);
		}
	});
	let entry;
	try {
		entry = await import(entryUrl);
	} finally {
		hooks.deregister();
	}
	const lines = [];
	const points = [];
	const roots = [];
	const calls = [];
	function context(env) {
		const attributes = {};
		roots.push(attributes);
		const exports = Object.fromEntries(
			['default', 'Console', 'CostTelemetry'].map((name) => [
				name,
				{
					handleHttp(request, started) {
						calls.push(name);
						return new entry[name]({}, env).handleHttp(request, started);
					}
				}
			])
		);
		return {
			exports,
			waitUntil() {},
			tracing: {
				getActiveSpan: () => ({
					setAttributes: (values) => Object.assign(attributes, values),
					setAttribute: (key, value) => (attributes[key] = value)
				})
			}
		};
	}
	const apiEnvs = (globalThis.apiEnvs = []);
	const { log: originalLog, warn: originalWarn } = console;
	const warnings = [];
	console.log = (line) => lines.push(line);
	console.warn = (line) => warnings.push(line);
	try {
		const env = {
			KOFRA_ENV: 'production',
			PUBLIC_API_HOST: 'api.example.test',
			WORKER_ERRORS: { writeDataPoint: (point) => points.push(point) }
		};
		const publicPlans = await new entry.default(context(env), env).fetch(
			request('https://api.example.test/public/v1/plans?token=secret')
		);
		assert.equal(publicPlans.status, 200);
		const consolePlans = await new entry.Console(context(env), env).fetch(
			request('https://console.example.test/public/v1/plans?token=secret')
		);
		assert.equal(consolePlans.status, 200);
		const closed = await new entry.default(context(env), env).fetch(
			request('https://other.example.test/v1')
		);
		assert.equal(closed.status, 404);
		assert.match(closed.headers.get(REQUEST_ID_HEADER), ID);
		const trapped = await new entry.default(context(env), env).fetch(request());
		assert.equal(trapped.status, 500);
		const consoleTrap = await new entry.Console(context(env), env).fetch(request());
		assert.equal(consoleTrap.status, 500);
		const report = await new entry.CostTelemetry(context(env), env).fetch(request());
		assert.equal(report.status, 404);
		const disconnected = context(env);
		disconnected.exports.default.handleHttp = async () => {
			throw new Error('RPC disconnected with private request data');
		};
		const failed = await new entry.default(disconnected, env).fetch(request());
		assert.equal(failed.status, 500);
		assert.equal(failed.headers.get(BODY_BYTES_HEADER), null);
		const problem = await failed.json();
		assert.equal(problem.code, 'internal_error');
		assert.equal(problem.request_id, failed.headers.get(REQUEST_ID_HEADER));
		const unavailable = {
			WORKER_ERRORS: {
				writeDataPoint() {
					throw new Error('analytics unavailable');
				}
			}
		};
		assert.equal((await new entry.default(disconnected, unavailable).fetch(request())).status, 500);
		const invalidStart = await new entry.default({}, env).handleHttp(request(), 'invalid');
		assert.match(invalidStart.response.headers.get(REQUEST_ID_HEADER), ID);
	} finally {
		console.log = originalLog;
		console.warn = originalWarn;
		delete globalThis.apiEnvs;
	}
	assert.deepEqual(
		apiEnvs.map((view) => typeof view.KOFRA_CONSOLE_INGRESS),
		['undefined', 'function', 'undefined', 'function', 'undefined'],
		'only the Console entry point gets the console mark'
	);
	assert.deepEqual(
		apiEnvs.map((view) => 'KOFRA_CONSOLE_INGRESS' in view),
		[false, true, false, true, false]
	);
	assert.ok(apiEnvs.every((view) => typeof view.KOFRA_PRIVATE_FETCH === 'function'));
	for (const view of apiEnvs) {
		assert.equal(view.KOFRA_ENV, 'production');
		assert.equal(view.PUBLIC_API_HOST, 'api.example.test');
	}
	assert.deepEqual(warnings, []);
	assert.deepEqual(calls, ['default', 'Console', 'default', 'default', 'Console', 'CostTelemetry']);
	assert.deepEqual(
		lines.map((l) => [l.entry, l.status, l.errorClass]),
		[
			['public', 200, null],
			['console', 200, null],
			['public', 404, 'http_404'],
			['public', 500, 'thrown'],
			['console', 500, 'thrown'],
			['cost_report', 404, 'http_404'],
			['public', 500, 'thrown']
		]
	);
	assert.deepEqual(points, [
		{ blobs: ['public', 'unrouted', 'http_404'], doubles: [404] },
		{ blobs: ['public', 'unrouted', 'thrown'], doubles: [500] },
		{ blobs: ['console', 'unrouted', 'thrown'], doubles: [500] },
		{ blobs: ['cost_report', 'cost_report', 'http_404'], doubles: [404] },
		{ blobs: ['public', 'unrouted', 'rpc_failed'], doubles: [500] },
		{ blobs: ['public', 'unrouted', 'thrown'], doubles: [500] }
	]);
	assert.deepEqual(
		roots.map((root) => root['http.route']),
		['plans', 'plans', 'unrouted', 'unrouted', 'unrouted', 'cost_report', 'unrouted']
	);
	for (const root of roots) {
		assert.equal(root['url.full'], 'https://redacted.example.invalid/redacted');
		assert.equal(root['url.path'], '/redacted');
		assert.equal(root['url.query'], '');
		assert.equal(root['http.request.header.accept'], '');
		assert.equal(root['http.request.header.accept-language'], '');
		assert.equal(root['user_agent.original'], '');
	}
});
