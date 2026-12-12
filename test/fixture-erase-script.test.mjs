import { test } from 'node:test';
import assert from 'node:assert/strict';
import { execFile } from 'node:child_process';
import { randomBytes } from 'node:crypto';
import { chmodSync, mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { createServer } from 'node:http';
import { tmpdir } from 'node:os';
import path from 'node:path';

const script = path.resolve('workers/kofra-api/tools/fixture-erase.mjs');
const TOKEN = randomBytes(32).toString('base64url');
const FIXTURE = `smoke-1${'@'}fixtures.kofra.invalid`;

async function withApi(answer, work) {
	const seen = [];
	const server = createServer((req, res) => {
		let body = '';
		req.on('data', (c) => (body += c));
		req.on('end', () => {
			seen.push({ method: req.method, url: req.url, auth: req.headers.authorization, body });
			const [status, json] = answer(req);
			res.writeHead(status, { 'Content-Type': 'application/json' });
			res.end(JSON.stringify(json));
		});
	});
	await new Promise((r) => server.listen(0, '127.0.0.1', r));
	try {
		return await work(`http://127.0.0.1:${server.address().port}`, seen);
	} finally {
		server.close();
	}
}

function run(args, env = {}) {
	return new Promise((resolve) => {
		execFile(
			process.execPath,
			[script, ...args],
			{ env: { PATH: process.env.PATH, ...env }, timeout: 30_000 },
			(error, stdout, stderr) => resolve({ code: error ? error.code : 0, stdout, stderr })
		);
	});
}

const erased = (after) => ({
	user_id: 'usr_0000000000000000000000000a',
	workspaces: ['ws_0000000000000000000000000a'],
	storage: { keys_revoked: 0, keys_left: 0, buckets: 0, tenants_retained: 1 },
	tables: [
		{ table: 'account_users', before: 1, after },
		{ table: 'api_workspaces', before: 1, after: 0 }
	],
	complete: after === 0
});

test('a fixture is erased through the operator interface and its counts printed', async () => {
	await withApi(
		(req) =>
			req.headers.authorization === `Bearer ${TOKEN}` ? [200, erased(0)] : [401, { code: 'x' }],
		async (api, seen) => {
			const r = await run(['--api', api, '--email', FIXTURE], { KOFRA_OPERATOR_TOKEN: TOKEN });
			assert.equal(r.code, 0, r.stderr);
			assert.match(r.stdout, /account_users\s+before\s+1\s+after 0/);
			assert.match(r.stdout, /HTTP 200, complete true/);
			assert.equal(seen.length, 1);
			assert.equal(seen[0].method, 'POST');
			assert.equal(seen[0].url, '/operator/v1/fixtures/erase');
			assert.deepEqual(JSON.parse(seen[0].body), { email: FIXTURE });
			assert.ok(!r.stdout.includes(TOKEN) && !r.stderr.includes(TOKEN));
		}
	);
});

test('the token can come from an owner-only file only', async () => {
	const dir = mkdtempSync(path.join(tmpdir(), 'kofra-erase-'));
	try {
		const file = path.join(dir, 'token');
		writeFileSync(file, `${TOKEN}\n`, { mode: 0o600 });
		await withApi(
			(req) =>
				req.headers.authorization === `Bearer ${TOKEN}` ? [200, erased(0)] : [401, { code: 'x' }],
			async (api, seen) => {
				assert.equal((await run(['--api', api, '--email', FIXTURE, '--token-file', file])).code, 0);
				chmodSync(file, 0o644);
				const open = await run(['--api', api, '--email', FIXTURE, '--token-file', file]);
				assert.equal(open.code, 2);
				assert.equal(seen.length, 1, 'nothing sent with a readable token file');
				const argv = await run(['--api', api, '--email', FIXTURE, '--token', TOKEN]);
				assert.equal(argv.code, 2);
				assert.equal(seen.length, 1, 'a token on the command line is not used');
			}
		);
	} finally {
		rmSync(dir, { recursive: true });
	}
});

test('a person address is never sent, and a leftover row fails the run', async () => {
	await withApi(
		() => [409, { ...erased(1), error: 'fixture_erase_incomplete' }],
		async (api, seen) => {
			const person = await run(['--api', api, '--email', `person${'@'}example.com`], {
				KOFRA_OPERATOR_TOKEN: TOKEN
			});
			assert.equal(person.code, 2);
			assert.equal(seen.length, 0);
			const left = await run(['--api', api, '--email', FIXTURE], { KOFRA_OPERATOR_TOKEN: TOKEN });
			assert.equal(left.code, 1);
			assert.match(left.stdout, /complete false/);
		}
	);
});

test('a refusal fails the run with its code', async () => {
	await withApi(
		() => [404, { error: 'fixture_not_found' }],
		async (api) => {
			const r = await run(['--api', api, '--email', FIXTURE], { KOFRA_OPERATOR_TOKEN: TOKEN });
			assert.equal(r.code, 1);
			assert.match(r.stderr, /HTTP 404 fixture_not_found/);
		}
	);
});

test('a malformed token or an unreachable API never prints the token', async () => {
	const bad = await run(['--api', 'http://127.0.0.1:9', '--email', FIXTURE], {
		KOFRA_OPERATOR_TOKEN: `${TOKEN}\nX-Injected: 1`
	});
	assert.equal(bad.code, 2);
	assert.ok(!bad.stdout.includes(TOKEN) && !bad.stderr.includes(TOKEN));
	const down = await run(['--api', 'http://127.0.0.1:9', '--email', FIXTURE], {
		KOFRA_OPERATOR_TOKEN: TOKEN
	});
	assert.equal(down.code, 1);
	assert.match(down.stderr, /could not be reached/);
	assert.ok(!down.stdout.includes(TOKEN) && !down.stderr.includes(TOKEN));
});

test('a stopped fixture is erased after the drain the API asks for', async () => {
	let calls = 0;
	await withApi(
		() =>
			++calls === 1
				? [
						202,
						{
							status: 'draining',
							retry_after: 1,
							tables: [{ table: 'account_sessions', before: 1 }]
						}
					]
				: [200, erased(0)],
		async (api, seen) => {
			const r = await run(['--api', api, '--email', FIXTURE], { KOFRA_OPERATOR_TOKEN: TOKEN });
			assert.equal(r.code, 0, r.stderr);
			assert.match(r.stdout, /account_sessions\s+at stop\s+1/);
			assert.match(r.stdout, /draining .*next request in 1 s/);
			assert.equal(seen.length, 2);
		}
	);
});

test('a fixture still waiting after the bounded attempts fails the run', async () => {
	await withApi(
		() => [202, { status: 'draining', retry_after: 0, tables: [] }],
		async (api, seen) => {
			const r = await run(['--api', api, '--email', FIXTURE], { KOFRA_OPERATOR_TOKEN: TOKEN });
			assert.equal(r.code, 1);
			assert.equal(seen.length, 40);
		}
	);
});

test('only a 200 with every count zero passes the run', async () => {
	const storage = { keys_revoked: 0, keys_left: 0, buckets: 0, tenants_retained: 1 };
	const answers = [
		[200, { ...erased(1), complete: true }],
		[200, { ...erased(0), complete: false }],
		[200, { ...erased(0), storage: { ...storage, keys_left: 1 } }],
		[200, { ...erased(0), storage: { ...storage, buckets: 1 } }],
		[409, erased(0)]
	];
	for (const answer of answers)
		await withApi(
			() => answer,
			async (api) => {
				const r = await run(['--api', api, '--email', FIXTURE], { KOFRA_OPERATOR_TOKEN: TOKEN });
				assert.equal(r.code, 1, r.stdout);
				assert.match(r.stdout, /clean false/);
			}
		);
});

test('a long revocation queue is followed to the end', async () => {
	let calls = 0;
	await withApi(
		() =>
			++calls === 1
				? [202, { status: 'draining', retry_after: 0, tables: [] }]
				: calls <= 17
					? [202, { status: 'revoking', retry_after: 0, tables: [] }]
					: [200, erased(0)],
		async (api, seen) => {
			const r = await run(['--api', api, '--email', FIXTURE], { KOFRA_OPERATOR_TOKEN: TOKEN });
			assert.equal(r.code, 0, r.stderr);
			assert.equal(seen.length, 18);
		}
	);
});
