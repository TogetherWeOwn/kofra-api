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

test('the fixture smoke signs in, checks pages, reads with limited scopes, revokes and verifies erase', async (t) => {
	const env = await environment(t);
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
	await runFixtureSmoke(env, '--check-config', fetch);
	await runFixtureSmoke(env, '--run', fetch);
	assert.equal(calls.length, 0);
	await runFixtureSmoke(env, '--erase', fetch);
	assert.equal(erased, true);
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
