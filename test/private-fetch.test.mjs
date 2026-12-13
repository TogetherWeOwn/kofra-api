import assert from 'node:assert/strict';
import test from 'node:test';
import { runInNewContext } from 'node:vm';
import { privateFetch } from '../workers/kofra-api/private-fetch.mjs';

function loader(fetch, signals = AbortSignal) {
	return {
		get(id, configure) {
			assert.equal(id, 'kofra-api-outbound:fixture-version');
			const config = configure();
			return {
				getEntrypoint() {
					return {
						async send(request) {
							const { modules, mainModule, env } = await config;
							const source = modules[mainModule]
								.replace("import { WorkerEntrypoint } from 'cloudflare:workers';", '')
								.replace('export default class', '(class');
							const Worker = runInNewContext(`${source})`, {
								URL,
								AbortSignal: signals,
								fetch,
								WorkerEntrypoint: class {
									env = env;
								}
							});
							return new Worker().send(request);
						}
					};
				}
			};
		}
	};
}

test('private fetch preserves the body, authorization and response without following redirects', async () => {
	const request = new Request('https://api.stripe.com/v1/test', {
		method: 'POST',
		headers: { Authorization: 'Bearer fixture-token' },
		body: 'synthetic=form'
	});
	const response = await privateFetch(
		{
			API_VERSION: { id: 'fixture-version' },
			PRIVATE_FETCH: loader(async (outbound, init) => {
				assert.equal(outbound.method, 'POST');
				assert.equal(outbound.headers.get('Authorization'), 'Bearer fixture-token');
				assert.equal(await outbound.text(), 'synthetic=form');
				assert.equal(init.redirect, 'manual');
				return new Response('fixture response', { status: 302, headers: { 'Retry-After': '1' } });
			})
		},
		request
	);
	assert.equal(response.status, 302);
	assert.equal(response.headers.get('Retry-After'), '1');
	assert.equal(await response.text(), 'fixture response');
});

test('private fetch refuses unknown destinations and strips failure details', async (t) => {
	let calls = 0;
	const direct = t.mock.method(globalThis, 'fetch', async () => new Response('direct'));
	const env = {
		API_VERSION: { id: 'fixture-version' },
		PRIVATE_FETCH: loader(() => {
			calls++;
			throw new Error('fixture-token');
		})
	};
	const error = (rejection) => {
		assert.equal(rejection.message, 'Private outbound request failed');
		assert.equal(rejection.cause, undefined);
		assert.deepEqual(Object.keys(rejection), []);
		return true;
	};
	await assert.rejects(privateFetch(env, new Request('https://example.invalid/fixture')), error);
	assert.equal(calls, 0);
	await assert.rejects(privateFetch(env, new Request('https://api.stripe.com/v1/fixture')), error);
	assert.equal(calls, 1);
	await assert.rejects(
		privateFetch(
			{ KOFRA_ENV: 'production', PRIVATE_FETCH: env.PRIVATE_FETCH },
			new Request('https://api.stripe.com/v1/fixture')
		),
		error
	);
	assert.equal(calls, 1);
	await assert.rejects(
		privateFetch({ KOFRA_ENV: 'production' }, new Request('https://api.stripe.com/v1/fixture')),
		{ message: 'Private outbound binding unavailable' }
	);
	assert.equal(
		direct.mock.callCount(),
		0,
		'a failed isolation never falls back to a direct request'
	);
});

test('private Turnstile requests return redirect responses without following them', async () => {
	const response = await privateFetch(
		{
			API_VERSION: { id: 'fixture-version' },
			PRIVATE_FETCH: loader(async (outbound, init) => {
				assert.equal(init.redirect, 'manual');
				assert.equal(await outbound.text(), 'response=fixture');
				return Response.redirect('https://example.invalid/fixture', 307);
			})
		},
		new Request('https://challenges.cloudflare.com/turnstile/v0/siteverify', {
			method: 'POST',
			body: 'response=fixture'
		})
	);
	assert.equal(response.status, 307);
});

test('private storage requests return redirects without resending the credentials or body', async () => {
	const via = [];
	const STORAGE_MGMT = {
		async fetch(request, init) {
			assert.equal(request.headers.get('Authorization'), 'Bearer fixture-token');
			assert.equal(await request.text(), 'synthetic body');
			via.push(init.redirect);
			return Response.redirect('https://example.invalid/fixture', 307);
		}
	};
	for (const env of [
		{ API_VERSION: { id: 'fixture-version' }, PRIVATE_FETCH: loader(assert.fail), STORAGE_MGMT },
		{ KOFRA_ENV: 'local', STORAGE_MGMT }
	]) {
		const response = await privateFetch(
			env,
			new Request('https://storage-mgmt.internal/fixture', {
				method: 'POST',
				headers: { Authorization: 'Bearer fixture-token' },
				body: 'synthetic body'
			})
		);
		assert.equal(response.status, 307);
	}
	assert.deepEqual(via, ['manual', 'manual']);
});

test('private analytics requests are cut off after 15 seconds without a response', async () => {
	const timers = [];
	const env = {
		API_VERSION: { id: 'fixture-version' },
		PRIVATE_FETCH: loader(
			(request, { signal }) =>
				new Promise((_, reject) => signal.addEventListener('abort', () => reject(signal.reason))),
			{
				timeout(ms) {
					const timer = new AbortController();
					timers.push({ ms, timer });
					return timer.signal;
				}
			}
		)
	};
	for (const url of [
		'https://api.cloudflare.com/client/v4/graphql',
		`https://api.cloudflare.com/client/v4/accounts/${'a'.repeat(32)}/analytics_engine/sql`
	]) {
		const pending = privateFetch(env, new Request(url, { method: 'POST', body: 'synthetic' }));
		await new Promise(setImmediate);
		const { ms, timer } = timers.at(-1);
		assert.equal(ms, 15_000);
		timer.abort(new DOMException('synthetic timeout', 'TimeoutError'));
		await assert.rejects(pending, (error) => {
			assert.equal(error.message, 'Private outbound request failed');
			assert.equal(error.cause, undefined);
			return true;
		});
	}
	assert.equal(timers.length, 2);
});
