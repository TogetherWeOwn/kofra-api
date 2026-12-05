import assert from 'node:assert/strict';
import { randomBytes } from 'node:crypto';
import { mkdtemp, readFile, rm } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { dirname, join } from 'node:path';
import test from 'node:test';
import { signUpWithInvite } from '../tools/release/fixture-smoke.mjs';
import {
	eraseAll,
	percentile,
	probeAddress,
	report,
	runOnboardProbe
} from '../tools/release/onboard-probe.mjs';

const api = 'https://api-staging.kofra.app';
const consoleOrigin = 'https://console-test.kofra.app';
const operator = randomBytes(32).toString('base64url');
const token = randomBytes(32).toString('base64url');
const csrf = '<input name="_csrf" value="synthetic-csrf">';
const redirect = (location, headers = {}) =>
	new Response(null, { status: 303, headers: { location, ...headers } });
const session = { 'set-cookie': '__Host-kofra_session=synthetic-session; Secure' };
const response = (data, status = 200) => Response.json(data, { status });

async function environment(t, samples) {
	const dir = await mkdtemp(join(tmpdir(), 'kofra-onboard-probe-'));
	t.after(() => rm(dir, { recursive: true }));
	return {
		PUBLIC_API_HOST: new URL(api).hostname,
		CONSOLE_ORIGIN: consoleOrigin,
		CONSOLE_SMOKE_ACCESS_ID: 'synthetic-access-id',
		CONSOLE_SMOKE_ACCESS_SECRET: 'synthetic-access-secret',
		CONSOLE_SMOKE_OPERATOR_TOKEN: operator,
		GITHUB_RUN_ID: '123',
		GITHUB_RUN_ATTEMPT: '1',
		GITHUB_STEP_SUMMARY: join(dir, 'summary.md'),
		ONBOARD_PROBE_SAMPLES: String(samples)
	};
}

test('percentiles are nearest-rank', () => {
	assert.equal(percentile([5], 95), 5);
	assert.equal(percentile([3, 1, 2], 50), 2);
	assert.equal(percentile([1, 2, 3, 4, 5, 6, 7, 8, 9, 10], 95), 10);
	assert.equal(percentile([1, 2, 3, 4, 5, 6, 7, 8, 9, 10], 90), 9);
	const r = report(
		[
			{
				signed_up: 1,
				signed_in: 15,
				workspace_ready: 16,
				token_created: 17,
				first_api_call: 18,
				first_api_byte: 19
			},
			{
				signed_up: 10,
				signed_in: 12,
				workspace_ready: 13,
				token_created: 14,
				first_api_call: 20,
				first_api_byte: 70_000
			}
		],
		60_000
	);
	assert.equal(r.p95_ms, 70_000);
	assert.equal(r.ok, false);
	assert.deepEqual(r.phases[1], { phase: 'Sign in', p50: 2, p95: 14, max: 14 });
});

test('probe addresses are fixture addresses that a later run can derive again', () => {
	const a = probeAddress('123:1', 0);
	assert.match(a, /^probe-[a-f0-9]{24}@fixtures\.kofra\.invalid$/);
	assert.equal(probeAddress('123:1', 0), a);
	assert.notEqual(probeAddress('123:1', 1), a);
	assert.notEqual(probeAddress('124:1', 0), a);
	assert.throws(() => probeAddress('nope', 0));
});

test('cleanup retries each address, goes on past failures and reports them at the end', async () => {
	const settings = { api, token: operator };
	const tries = new Map();
	const fetch = async (input, init) => {
		const { email } = JSON.parse(init.body);
		tries.set(email, (tries.get(email) ?? 0) + 1);
		if (email === 'down@fixtures.kofra.invalid') return new Response('busy', { status: 503 });
		if (email === 'flaky@fixtures.kofra.invalid' && tries.get(email) === 1)
			return new Response('busy', { status: 503 });
		return response({ error: 'fixture_not_found' }, 404);
	};
	await assert.rejects(
		eraseAll(
			settings,
			[
				'down@fixtures.kofra.invalid',
				'flaky@fixtures.kofra.invalid',
				'gone@fixtures.kofra.invalid'
			],
			fetch,
			{ pause: async () => {} }
		),
		/1 probe fixture\(s\) could not be erased/
	);
	assert.deepEqual(Object.fromEntries(tries), {
		'down@fixtures.kofra.invalid': 3,
		'flaky@fixtures.kofra.invalid': 2,
		'gone@fixtures.kofra.invalid': 1
	});
});

test('a mistyped recovery run still erases this run, then fails; a run refuses it before minting', async (t) => {
	const env = {
		...(await environment(t, 1)),
		GITHUB_RUN_ATTEMPT: '2',
		ONBOARD_PROBE_RECOVER_RUN: 'oops'
	};
	const asked = [];
	const fetch = async (input, init) => {
		assert.equal(new URL(input).pathname, '/operator/v1/fixtures/erase');
		asked.push(JSON.parse(init.body).email);
		return response({ error: 'fixture_not_found' }, 404);
	};
	await assert.rejects(runOnboardProbe(env, '--erase', fetch), /Invalid earlier probe run/);
	// Both attempts of this run, every sample slot.
	assert.equal(asked.length, 16);
	assert.ok(asked.includes(probeAddress('123:1', 0)) && asked.includes(probeAddress('123:2', 7)));
	await assert.rejects(
		runOnboardProbe(env, '--run', async () =>
			assert.fail('no request before the input is checked')
		),
		/Invalid earlier probe run/
	);
});

async function probeFixture(t) {
	const env = await environment(t, 2);
	const invite = `/signup?invite=${'x'.repeat(43)}`;
	const erased = [];
	let canceled = 0;
	let email;
	const sampleCalls = () => [
		[
			'POST',
			api,
			'/operator/v1/invites',
			(init) => {
				assert.equal(init.headers.authorization, `Bearer ${operator}`);
				const body = JSON.parse(init.body);
				assert.equal(body.smoke, true);
				({ email } = body);
				return response({ email, smoke: true, url: `${consoleOrigin}${invite}` }, 201);
			}
		],
		[
			'GET',
			consoleOrigin,
			invite,
			() => new Response('<input name="legal_version" value="2026-01-01">')
		],
		[
			'POST',
			consoleOrigin,
			invite,
			(init) => {
				assert.equal(init.body.get('email'), email);
				assert.equal(init.body.get('legal_version'), '2026-01-01');
				// A console that signs an invited account in at once.
				return redirect('/', session);
			}
		],
		['GET', consoleOrigin, '/welcome', () => new Response(csrf)],
		['POST', consoleOrigin, '/welcome', () => redirect('/welcome')],
		['GET', consoleOrigin, '/', () => new Response('Your workspace is being set up.')],
		['GET', consoleOrigin, '/', () => new Response('<span>Stored</span>')],
		['GET', consoleOrigin, '/tokens/new', () => new Response(csrf)],
		['GET', consoleOrigin, '/tokens/new', () => new Response(csrf)],
		[
			'POST',
			consoleOrigin,
			'/tokens/new',
			(init) => {
				assert.deepEqual(init.body.getAll('scopes'), ['buckets:read']);
				return new Response(`<code id="api-token">${token}</code>`);
			}
		],
		[
			'GET',
			api,
			'/v1/buckets?limit=1',
			() =>
				new Response(
					new ReadableStream({
						start(stream) {
							stream.enqueue(new Uint8Array());
							stream.enqueue(new TextEncoder().encode('{"data":[]}'));
						},
						cancel() {
							canceled++;
						}
					})
				)
		]
	];
	const calls = [...sampleCalls(), ...sampleCalls()];
	const fetch = async (input, init) => {
		const url = new URL(input);
		assert.equal(init.redirect, 'manual');
		if (url.pathname === '/operator/v1/fixtures/erase') {
			const { email: gone } = JSON.parse(init.body);
			if (erased.includes(gone)) return response({ error: 'fixture_not_found' }, 404);
			erased.push(gone);
			return response({
				complete: true,
				tables: [{ table: 'api_workspaces', before: 1, after: 0 }],
				storage: {
					buckets: 0,
					keys_left: 0,
					tenants_retained: 0,
					smoke_tenants: { before: 1, after: 0 }
				}
			});
		}
		const [method, origin, path, send] = calls.shift();
		assert.deepEqual([init.method, url.origin, url.pathname + url.search], [method, origin, path]);
		const headers = new Headers(init.headers);
		if (origin === consoleOrigin) {
			assert.equal(headers.get('cf-access-client-id'), env.CONSOLE_SMOKE_ACCESS_ID);
		} else if (method === 'GET') {
			assert.equal(headers.get('authorization'), `Bearer ${token}`);
		}
		return send(init);
	};
	t.mock.method(console, 'log', () => {});
	return { env, fetch, calls, erased, canceled: () => canceled };
}

test('the probe reads the first signed response byte, then erases each sample', async (t) => {
	const { env, fetch, calls, erased, canceled } = await probeFixture(t);
	await runOnboardProbe(env, '--run', fetch);
	assert.equal(calls.length, 0);
	assert.equal(canceled(), 2);
	assert.deepEqual(erased, [probeAddress('123:1', 0), probeAddress('123:1', 1)]);
	const summary = await readFile(env.GITHUB_STEP_SUMMARY, 'utf8');
	assert.match(summary, /2 of 2 requested samples completed and erased\./);
	assert.match(summary, /p95 \d+\.\d s, budget 60\.0 s: within\./);
	assert.match(summary, /\| first_api_call \|/);
	assert.match(summary, /\| first_api_byte \|/);
	assert.match(summary, /\| Read first bucket-list response byte \| \d+ \| \d+ \| \d+ \|/);
	assert.doesNotMatch(summary, /fixtures\.kofra\.invalid|synthetic/);
	// The erase mode finds nothing left of this run.
	await runOnboardProbe(env, '--erase', fetch);
});

test('an elapsed start budget reports only completed samples and fails the run', async (t) => {
	const { env, fetch, erased, canceled } = await probeFixture(t);
	const now = Date.now();
	// Expire the start budget after the first sample, past its workspace readiness checks.
	t.mock.method(Date, 'now', () => now + (erased.length > 0 ? 600_000 : 0));
	await assert.rejects(runOnboardProbe(env, '--run', fetch), /completed 1 of 2 samples/);
	assert.equal(canceled(), 1);
	assert.deepEqual(erased, [probeAddress('123:1', 0)]);
	const summary = await readFile(env.GITHUB_STEP_SUMMARY, 'utf8');
	assert.match(summary, /1 of 2 requested samples completed and erased\./);
	assert.match(summary, /The time limit for starting another sample elapsed\./);
	assert.match(summary, /Completed samples reached p95/);
	assert.doesNotMatch(summary, /within/);
});

test('a failed journey erases its fixture and reports its last safe milestone', async (t) => {
	const { env, fetch, erased } = await probeFixture(t);
	const probe = (input, init) =>
		new URL(input).pathname === '/tokens/new'
			? Promise.reject(new Error('synthetic private response data'))
			: fetch(input, init);
	await assert.rejects(runOnboardProbe(env, '--run', probe), /synthetic private response data/);
	const summary = await readFile(env.GITHUB_STEP_SUMMARY, 'utf8');
	assert.match(summary, /0 of 2 requested samples completed and erased\./);
	assert.match(
		summary,
		/Sample 1 stopped during journey\. Last completed milestone was workspace_ready\./
	);
	assert.match(summary, /No timing results\./);
	assert.doesNotMatch(summary, /private response data|fixtures\.kofra\.invalid|\| p95/);
	assert.deepEqual(erased, [probeAddress('123:1', 0)]);
});

test('the journey deadline aborts a stalled response body and leaves cleanup its own signal', async (t) => {
	const { env, fetch, erased } = await probeFixture(t);
	const deadline = new AbortController();
	const requestSignal = new AbortController().signal;
	t.mock.method(AbortSignal, 'timeout', (ms) => (ms === 180_000 ? deadline.signal : requestSignal));
	let bodyAborted = false;
	const probe = (input, init) => {
		const { pathname } = new URL(input);
		assert.ok(!init.signal.aborted);
		if (pathname !== '/v1/buckets') return fetch(input, init);
		return new Response(
			new ReadableStream({
				start(stream) {
					init.signal.addEventListener(
						'abort',
						() => {
							bodyAborted = true;
							stream.error(init.signal.reason);
						},
						{ once: true }
					);
					setImmediate(() => {
						deadline.abort();
						if (!bodyAborted) stream.close();
					});
				}
			})
		);
	};
	await assert.rejects(runOnboardProbe(env, '--run', probe), /exceeded its three-minute deadline/);
	assert.ok(bodyAborted);
	assert.deepEqual(erased, [probeAddress('123:1', 0)]);
	const summary = await readFile(env.GITHUB_STEP_SUMMARY, 'utf8');
	assert.match(summary, /Last completed milestone was first_api_call\./);
	assert.match(summary, /0 of 2 requested samples completed and erased\./);
});

test('a failed immediate erase is reported alongside the original journey failure', async (t) => {
	const env = await environment(t, 1);
	t.mock.method(console, 'log', () => {});
	t.mock.method(console, 'error', () => {});
	const fetch = async (input) =>
		new URL(input).pathname === '/operator/v1/fixtures/erase'
			? response({ error: 'fixture_erase_incomplete' }, 409)
			: response({}, 503);
	await assert.rejects(runOnboardProbe(env, '--run', fetch), /Mint probe invite returned HTTP 503/);
	const summary = await readFile(env.GITHUB_STEP_SUMMARY, 'utf8');
	assert.match(summary, /Last completed milestone was none\./);
	assert.match(summary, /Immediate fixture erasure failed\. Check the separate erase job\./);
});

test('a repeated erase drain is bounded and reported even after a successful journey', async (t) => {
	const { env, fetch } = await probeFixture(t);
	const deadline = new AbortController();
	const timeout = AbortSignal.timeout;
	t.mock.method(AbortSignal, 'timeout', (ms) => (ms === 300_000 ? deadline.signal : timeout(ms)));
	let eraseRequests = 0;
	const probe = (input, init) => {
		if (new URL(input).pathname !== '/operator/v1/fixtures/erase') return fetch(input, init);
		assert.ok(!init.signal.aborted);
		eraseRequests++;
		setImmediate(() => deadline.abort());
		return response({ retry_after: 120 }, 202);
	};
	await assert.rejects(
		runOnboardProbe(env, '--run', probe),
		/erasure exceeded its five-minute deadline/
	);
	assert.equal(eraseRequests, 1);
	const summary = await readFile(env.GITHUB_STEP_SUMMARY, 'utf8');
	assert.match(
		summary,
		/Sample 1 stopped during cleanup\. Last completed milestone was first_api_byte/
	);
	assert.match(summary, /Immediate fixture erasure failed\. Check the separate erase job\./);
});

test('a summary write failure preserves the original journey error', async (t) => {
	const env = await environment(t, 1);
	env.GITHUB_STEP_SUMMARY = dirname(env.GITHUB_STEP_SUMMARY);
	t.mock.method(console, 'log', () => {});
	const diagnostic = t.mock.method(console, 'error', () => {});
	const fetch = async (input) =>
		new URL(input).pathname === '/operator/v1/fixtures/erase'
			? response({ error: 'fixture_not_found' }, 404)
			: response({}, 503);
	await assert.rejects(runOnboardProbe(env, '--run', fetch), /Mint probe invite returned HTTP 503/);
	assert.deepEqual(
		diagnostic.mock.calls.map(({ arguments: args }) => args),
		[['Onboarding probe summary could not be written']]
	);
});

test('a sign-up that lands on /start already has its workspace', async () => {
	const seen = [];
	const client = async (path, form) => {
		seen.push(path);
		assert.equal(form?.email ?? 'x@example.com', 'x@example.com');
		return redirect('/start', session);
	};
	const marks = [];
	await signUpWithInvite(
		client,
		{ origin: consoleOrigin },
		'/signup?invite=abc',
		{ email: 'x@example.com', password: 'p', name: 'n' },
		(step) => marks.push(step)
	);
	assert.deepEqual(seen, ['/signup?invite=abc']);
	assert.deepEqual(marks, ['signed_up', 'signed_in']);
});

test('an erase the API reports incomplete is not retried into a false success', async () => {
	const settings = { api, token: operator };
	let calls = 0;
	const fetch = async () => {
		calls++;
		// First answer: rows gone but a storage tenant retained; a retry would find nothing.
		if (calls === 1)
			return response({
				complete: true,
				tables: [{ table: 'api_workspaces', before: 1, after: 0 }],
				storage: { buckets: 0, keys_left: 0, tenants_retained: 1 }
			});
		return response({ error: 'fixture_not_found' }, 404);
	};
	await assert.rejects(
		eraseAll(settings, ['kept@fixtures.kofra.invalid'], fetch, { pause: async () => {} }),
		/1 probe fixture\(s\) could not be erased/
	);
	assert.equal(calls, 1);
});

test("the Worker's incomplete-erase answers are final, never retried into a 404", async () => {
	for (const [status, error] of [
		[409, 'fixture_erase_incomplete'],
		[503, 'fixture_erased_recount_unavailable']
	]) {
		let calls = 0;
		const fetch = async () => {
			calls++;
			return calls === 1
				? response({ error }, status)
				: response({ error: 'fixture_not_found' }, 404);
		};
		await assert.rejects(
			eraseAll({ api, token: operator }, ['kept@fixtures.kofra.invalid'], fetch, {
				pause: async () => {}
			}),
			/1 probe fixture\(s\) could not be erased/
		);
		assert.equal(calls, 1, error);
	}
});
