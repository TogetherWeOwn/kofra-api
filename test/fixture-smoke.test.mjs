import assert from 'node:assert/strict';
import { createHash, randomBytes } from 'node:crypto';
import { mkdtemp, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import test from 'node:test';
import { runFixtureSmoke } from '../tools/release/fixture-smoke.mjs';

const api = 'https://api-staging.kofra.app';
const consoleOrigin = 'https://console-test.kofra.app';
const operator = randomBytes(32).toString('base64url');
const token = randomBytes(32).toString('base64url');
const tokenId = `tok_${'0'.repeat(26)}`;
const csrf = '<input name="_csrf" value="synthetic-csrf">';
const redirect = (location, headers = {}) =>
	new Response(null, { status: 303, headers: { location, ...headers } });

async function environment(t) {
	const homeDir = await mkdtemp(join(tmpdir(), 'kofra-fixture-smoke-'));
	t.after(() => rm(homeDir, { recursive: true }));
	const manifest = join(homeDir, 'pages.json');
	await writeFile(manifest, JSON.stringify([{ path: '/', marker: '>Stored<' }]));
	return {
		PUBLIC_API_HOST: new URL(api).hostname,
		CONSOLE_ORIGIN: consoleOrigin,
		CONSOLE_SMOKE_ACCESS_ID: 'synthetic-access-id',
		CONSOLE_SMOKE_ACCESS_SECRET: 'synthetic-access-secret',
		CONSOLE_SMOKE_OPERATOR_TOKEN: operator,
		OPERATOR_TOKEN_SHA256: createHash('sha256').update(operator).digest('hex'),
		STORAGE_SERVICE: 'test-storage-service',
		CONSOLE_SMOKE_PAGES_FILE: manifest,
		GITHUB_RUN_ID: '123',
		GITHUB_RUN_ATTEMPT: '1'
	};
}

const usageDay = (day, status) => ({
	day,
	status,
	peak_stored_bytes: 0,
	peak_stored_bytes_measured: false,
	uploaded_bytes: 0,
	uploaded_bytes_measured: false,
	downloaded_bytes: 0,
	requests_approx: 0
});

async function journey(t, days) {
	const env = await environment(t);
	const lines = [];
	t.mock.method(console, 'log', (line) => lines.push(line));
	const invite = `/signup?invite=${'x'.repeat(43)}`;
	const session = { 'set-cookie': '__Host-kofra_session=synthetic-session; Secure' };
	const response = (data, status = 200) => Response.json(data, { status });
	let email;
	let erased = false;
	const calls = [
		[
			'POST',
			api,
			'/operator/v1/invites',
			(init) => {
				assert.equal(init.headers.authorization, `Bearer ${operator}`);
				({ email } = JSON.parse(init.body));
				assert.match(email, /^smoke-[a-f0-9]{24}@fixtures\.kofra\.invalid$/);
				return response({ email, smoke: true, url: `${consoleOrigin}${invite}` }, 201);
			}
		],
		['GET', consoleOrigin, invite, () => new Response('')],
		[
			'POST',
			consoleOrigin,
			invite,
			(init) => {
				assert.equal(init.body.get('email'), email);
				return redirect('/verify');
			}
		],
		['POST', consoleOrigin, '/sign-in?next=%2Fwelcome', () => redirect('/welcome', session)],
		['GET', consoleOrigin, '/welcome', () => new Response(csrf)],
		['POST', consoleOrigin, '/welcome', () => redirect('/welcome')],
		['POST', consoleOrigin, '/sign-in?next=%2Fusage', () => redirect('/usage', session)],
		['GET', consoleOrigin, '/usage', () => new Response('<span>Stored now</span>')],
		['GET', consoleOrigin, '/', () => new Response('<span>Stored</span>')],
		['GET', consoleOrigin, '/sign-out', () => new Response(csrf)],
		['POST', consoleOrigin, '/sign-out', () => redirect('/sign-in')],
		['GET', consoleOrigin, '/tokens/new', () => redirect('/confirm-identity?next=%2Ftokens%2Fnew')],
		['GET', consoleOrigin, '/confirm-identity?next=%2Ftokens%2Fnew', () => new Response(csrf)],
		[
			'POST',
			consoleOrigin,
			'/confirm-identity?next=%2Ftokens%2Fnew',
			() => redirect('/tokens/new')
		],
		['GET', consoleOrigin, '/tokens/new', () => new Response(csrf)],
		[
			'POST',
			consoleOrigin,
			'/tokens/new',
			(init) => {
				assert.deepEqual(init.body.getAll('scopes'), ['buckets:read', 'usage:read']);
				return new Response(`<code id="api-token">${token}</code>`);
			}
		],
		[
			'GET',
			api,
			'/v1/tokens/verify',
			() => response({ id: tokenId, scopes: ['buckets:read', 'usage:read'] })
		],
		['GET', api, '/v1/buckets?limit=1', () => response({ data: [] })],
		['GET', api, '/v1/usage', () => response({ stored_bytes: 0, object_count: 0 })],
		['GET', api, '/v1/usage/days', () => response({ data: days, next_cursor: null })],
		['GET', api, '/v1/keys', () => response({ code: 'insufficient_scope' }, 403)],
		['GET', consoleOrigin, `/tokens/${tokenId}/revoke`, () => new Response(csrf)],
		['POST', consoleOrigin, `/tokens/${tokenId}/revoke`, () => redirect('/tokens')],
		['GET', api, '/v1/buckets?limit=1', () => response({ code: 'unauthenticated' }, 401)]
	];
	const fetch = async (input, init) => {
		const url = new URL(input);
		assert.equal(init.redirect, 'manual');
		if (url.pathname === '/operator/v1/fixtures/erase') {
			assert.equal(url.origin, api);
			assert.equal(init.headers.authorization, `Bearer ${operator}`);
			assert.equal(JSON.parse(init.body).email, email);
			if (erased) return response({ error: 'fixture_not_found' }, 404);
			erased = true;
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
			assert.equal(headers.get('authorization'), null);
		} else if (method === 'GET') {
			assert.equal(headers.get('authorization'), `Bearer ${token}`);
			assert.equal(headers.get('cf-access-client-id'), null);
		}
		return send(init);
	};
	return { env, calls, fetch, lines, erased: () => erased };
}

test('the fixture smoke signs in, checks pages, reads with limited scopes, revokes and verifies erase', async (t) => {
	const days = [usageDay('2026-11-20', 'final'), usageDay('2026-11-21', 'provisional')];
	const { env, calls, fetch, lines, erased } = await journey(t, days);
	await runFixtureSmoke(env, '--check-config', fetch);
	await runFixtureSmoke(env, '--run', fetch);
	assert.equal(calls.length, 0);
	assert.deepEqual(
		lines.filter((line) => line.startsWith('Daily')),
		['Daily usage checked: 2 days, 1 final; storage measured on 0, uploads on 0.']
	);
	await runFixtureSmoke(env, '--erase', fetch);
	assert.equal(erased(), true);
});

test('a usage day without a measured flag fails the fixture smoke after the token is revoked', async (t) => {
	for (const flag of ['peak_stored_bytes_measured', 'uploaded_bytes_measured']) {
		const day = usageDay('2026-11-21', 'provisional');
		delete day[flag];
		const { env, calls, fetch } = await journey(t, [usageDay('2026-11-20', 'final'), day]);
		calls.splice(
			calls.findIndex(([, , path]) => path === '/v1/keys'),
			1
		);
		await assert.rejects(runFixtureSmoke(env, '--run', fetch), {
			message: 'A usage day did not say whether its storage and uploads were measured'
		});
		assert.deepEqual(
			calls.map(([, , path]) => path),
			['/v1/buckets?limit=1']
		);
	}
});

test('a re-run also erases the fixtures of its earlier attempts', async (t) => {
	const env = await environment(t);
	const erasedAt = async (attempt) => {
		const asked = [];
		const fetch = async (_, init) => {
			asked.push(JSON.parse(init.body).email);
			return Response.json({ error: 'fixture_not_found' }, { status: 404 });
		};
		await runFixtureSmoke({ ...env, GITHUB_RUN_ATTEMPT: attempt }, '--erase', fetch);
		return asked;
	};
	const first = await erasedAt('1');
	const second = await erasedAt('2');
	const third = await erasedAt('3');
	assert.deepEqual([first.length, second.length, new Set(third).size], [1, 2, 3]);
	assert.deepEqual(second.slice(1), first);
	assert.deepEqual(third.slice(1), second);
});

test('an erase that fails for one attempt still reaches the earlier ones, then fails', async (t) => {
	const env = { ...(await environment(t)), GITHUB_RUN_ATTEMPT: '2' };
	const lines = [];
	t.mock.method(console, 'error', (line) => lines.push(line));
	const asked = [];
	const fetch = async (_, init) => {
		asked.push(JSON.parse(init.body).email);
		return asked.length === 1
			? Response.json({ error: 'fixture_erase_incomplete' }, { status: 409 })
			: Response.json({ error: 'fixture_not_found' }, { status: 404 });
	};
	await assert.rejects(runFixtureSmoke(env, '--erase', fetch), /fixture_erase_incomplete/);
	assert.equal(new Set(asked).size, 2);
	assert.deepEqual(lines, ['The erase of run 123:2 is not confirmed']);
});

test('the shutdown check rejects an erased account that retained a storage tenant', async (t) => {
	const env = await environment(t);
	await assert.rejects(
		runFixtureSmoke(env, '--erase', async () =>
			Response.json({
				complete: true,
				tables: [{ table: 'api_workspaces', before: 1, after: 0 }],
				storage: { tenants_retained: 1, buckets: 0, keys_left: 0 }
			})
		),
		/did not confirm zero account and storage counts/
	);
});
