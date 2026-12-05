import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import { test } from 'node:test';
import { fileURLToPath } from 'node:url';
import { checkSignedInUsage } from '../tools/release/usage-smoke.mjs';

const settings = {
	CONSOLE_ORIGIN: 'https://console.example.com',
	CONSOLE_SMOKE_EMAIL: 'usage@example.com',
	CONSOLE_SMOKE_PASSWORD: 'example-password',
	CONSOLE_SMOKE_ACCESS_ID: 'example-id',
	CONSOLE_SMOKE_ACCESS_SECRET: 'example-secret'
};

function fixture(usageStatus, usageBody = '<p>Stored now</p>', signOutStatus = 303, extra = {}) {
	const paths = [];
	const cookie = '__Host-kofra_session=example-session';
	const fetch = async (url, request) => {
		assert.equal(url.origin, settings.CONSOLE_ORIGIN);
		assert.equal(request.redirect, 'manual');
		assert.equal(request.headers.get('Accept'), 'text/html');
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
		if (Object.hasOwn(extra, url.pathname)) {
			assert.equal(request.method, 'GET');
			return new Response(extra[url.pathname]);
		}
		assert.equal(url.pathname, '/sign-out');
		if (request.method === 'GET') {
			return new Response('<input type="hidden" name="_csrf" value="example-token">');
		}
		assert.equal(request.body.get('_csrf'), 'example-token');
		return new Response(null, { status: signOutStatus });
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

test('a sign-out failure preserves the original 503', async () => {
	await assert.rejects(
		checkSignedInUsage(settings, fixture(503, 'Unavailable', 503).fetch),
		/Signed-in \/usage returned HTTP 503/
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

test('one session reports timings for each verified page and then signs out', async (t) => {
	const times = [1, 21, 22, 53, 61, 62, 94, 103, 105, 138, 150];
	t.mock.method(performance, 'now', () => times.shift());
	const log = t.mock.method(console, 'log', () => {});
	const { fetch, paths } = fixture(200, '<p>Stored now</p>', 303, {
		'/': '<p>Stored</p>',
		'/buckets': '<h2>All buckets</h2>'
	});
	assert.deepEqual(
		await checkSignedInUsage(settings, fetch, [
			{ path: '/', marker: '>Stored<' },
			{ path: '/buckets', marker: '>All buckets<' }
		]),
		['/usage', '/', '/buckets']
	);
	assert.deepEqual(
		log.mock.calls.map(({ arguments: args }) => args),
		[
			['Console smoke sign-in headers_ms=20'],
			['Console smoke page=/usage headers_ms=31 body_complete_ms=39'],
			['Console smoke page=/ headers_ms=32 body_complete_ms=41'],
			['Console smoke page=/buckets headers_ms=33 body_complete_ms=45']
		]
	);
	assert.deepEqual(paths, [
		'POST /sign-in',
		'GET /usage',
		'GET /',
		'GET /buckets',
		'GET /sign-out',
		'POST /sign-out'
	]);
});

test('a failed page omits its timing and the smoke still signs out', async (t) => {
	const log = t.mock.method(console, 'log', () => {});
	const { fetch, paths } = fixture(200, '<p>Stored now</p>', 303, {
		'/buckets': '<h1>Sign in</h1>'
	});
	await assert.rejects(
		checkSignedInUsage(settings, fetch, [{ path: '/buckets', marker: '>All buckets<' }]),
		/Signed-in \/buckets did not render the expected page content/
	);
	assert.equal(log.mock.calls.length, 2);
	assert.match(log.mock.calls[1].arguments[0], /^Console smoke page=\/usage /);
	assert.deepEqual(paths.slice(-2), ['GET /sign-out', 'POST /sign-out']);
});

test('the page manifest cannot override usage or send credentials to another origin', async () => {
	for (const path of ['/usage', '//other.example.com', '/\\other.example.com']) {
		await assert.rejects(
			checkSignedInUsage(settings, () => assert.fail('manifest must be validated first'), [
				{ path, marker: 'anything' }
			]),
			/page list is invalid/
		);
	}
});

test('the CLI announces an absent fixture and fails a partially configured one', () => {
	const script = fileURLToPath(new URL('../tools/release/usage-smoke.mjs', import.meta.url));
	const absent = spawnSync(process.execPath, [script], { env: {}, encoding: 'utf8' });
	assert.equal(absent.status, 0);
	assert.match(absent.stderr, /::warning::Signed-in \/usage smoke skipped/);
	const partial = spawnSync(process.execPath, [script], {
		env: { CONSOLE_SMOKE_EMAIL: settings.CONSOLE_SMOKE_EMAIL },
		encoding: 'utf8'
	});
	assert.equal(partial.status, 1);
	assert.match(partial.stderr, /only partially configured/);
});

test('the release preflight refuses a missing required fixture', () => {
	const script = fileURLToPath(new URL('../tools/release/usage-smoke.mjs', import.meta.url));
	const result = spawnSync(process.execPath, [script, '--check-config'], {
		env: { CONSOLE_SMOKE_REQUIRED: 'true' },
		encoding: 'utf8'
	});
	assert.equal(result.status, 1);
	assert.match(result.stderr, /required console smoke fixture is not configured/);
});
