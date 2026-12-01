import assert from 'node:assert/strict';
import { test } from 'node:test';
import { checkSignedInUsage } from '../tools/release/usage-smoke.mjs';

const settings = {
	CONSOLE_ORIGIN: 'https://console.example.com',
	CONSOLE_SMOKE_EMAIL: 'usage@example.com',
	CONSOLE_SMOKE_PASSWORD: 'example-password',
	CONSOLE_SMOKE_ACCESS_ID: 'example-id',
	CONSOLE_SMOKE_ACCESS_SECRET: 'example-secret'
};

function fixture(usageStatus, usageBody = '<p>Stored now</p>') {
	const paths = [];
	const cookie = '__Host-kofra_session=example-session';
	const fetch = async (url, request) => {
		assert.equal(url.origin, settings.CONSOLE_ORIGIN);
		assert.equal(request.redirect, 'manual');
		assert.equal(request.headers.get('CF-Access-Client-Id'), settings.CONSOLE_SMOKE_ACCESS_ID);
		assert.equal(
			request.headers.get('CF-Access-Client-Secret'),
			settings.CONSOLE_SMOKE_ACCESS_SECRET
		);
		paths.push(`${request.method} ${url.pathname}`);
		if (url.pathname === '/sign-in') {
			assert.equal(url.searchParams.get('next'), '/usage');
			assert.equal(request.body.get('email'), settings.CONSOLE_SMOKE_EMAIL);
			assert.equal(request.body.get('password'), settings.CONSOLE_SMOKE_PASSWORD);
			assert.equal(request.headers.get('Cookie'), null);
			return new Response(null, {
				status: 303,
				headers: [
					['Set-Cookie', 'CF_Authorization=example-edge-cookie'],
					['Set-Cookie', `${cookie}; Secure; HttpOnly; Path=/`],
					['Location', '/usage']
				]
			});
		}
		assert.equal(request.headers.get('Cookie'), cookie);
		if (url.pathname === '/usage') return new Response(usageBody, { status: usageStatus });
		if (request.method === 'GET') {
			return new Response('<input type="hidden" name="_csrf" value="example-token">');
		}
		assert.equal(request.body.get('_csrf'), 'example-token');
		return new Response(null, { status: 303 });
	};
	return { fetch, paths };
}

for (const status of [200, 303, 503]) {
	test(`the usage smoke checks HTTP ${status} and ends the session`, async () => {
		const { fetch, paths } = fixture(status);
		const check = checkSignedInUsage(settings, fetch);
		if (status === 200) await check;
		else await assert.rejects(check, new RegExp(`Signed-in /usage returned HTTP ${status}`));
		assert.deepEqual(paths, ['POST /sign-in', 'GET /usage', 'GET /sign-out', 'POST /sign-out']);
	});
}

test('a 200 response still needs workspace usage content', async () => {
	await assert.rejects(
		checkSignedInUsage(settings, fixture(200, '<h1>Sign in</h1>').fetch),
		/did not render workspace usage/
	);
});

test('the usage smoke refuses to send credentials to an invalid origin', async () => {
	await assert.rejects(
		checkSignedInUsage({ ...settings, CONSOLE_ORIGIN: 'http://console.example.com' }, () => {
			assert.fail('invalid origins must be refused before a request');
		}),
		/requires an HTTPS origin/
	);
});
