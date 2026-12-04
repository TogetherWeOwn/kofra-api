// The operator's invite script calls the API's operator interface: the token
// travels in the Authorization header from the environment, never argv; the
// link lands only in a new owner-only file; a refusal leaves no file.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { execFile } from 'node:child_process';
import { randomBytes } from 'node:crypto';
import {
	chmodSync,
	existsSync,
	mkdtempSync,
	readFileSync,
	rmSync,
	statSync,
	writeFileSync
} from 'node:fs';
import { createServer } from 'node:http';
import { tmpdir } from 'node:os';
import path from 'node:path';

const script = path.resolve('workers/kofra-api/tools/invite.mjs');
const TOKEN = randomBytes(32).toString('base64url');
const LINK = `https://console.example.com/signup?invite=${'a'.repeat(43)}`;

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

test('a smoke invite is minted through the operator interface into an owner-only file', async () => {
	const dir = mkdtempSync(path.join(tmpdir(), 'kofra-invite-'));
	try {
		const out = path.join(dir, 'link');
		const fixture = `smoke-0123456789abcdef${'@'}fixtures.kofra.invalid`;
		await withApi(
			(req) =>
				req.headers.authorization === `Bearer ${TOKEN}`
					? [
							201,
							{
								id: 'inv_smoke_0000000000000000000000000a',
								email: fixture,
								smoke: true,
								url: LINK,
								expires_at_ms: Date.now() + 3_600_000
							}
						]
					: [401, { code: 'unauthenticated' }],
			async (api, seen) => {
				const r = await run(['--api', api, '--smoke', '--ttl-minutes', '30', '--out', out], {
					KOFRA_OPERATOR_TOKEN: TOKEN
				});
				assert.equal(r.code, 0, r.stderr);
				assert.equal(seen.length, 1);
				assert.equal(seen[0].method, 'POST');
				assert.equal(seen[0].url, '/operator/v1/invites');
				assert.deepEqual(JSON.parse(seen[0].body), { smoke: true, ttl_minutes: 30 });
				assert.equal(readFileSync(out, 'utf8'), `${LINK}\n`);
				assert.equal(statSync(out).mode & 0o777, 0o600);
				assert.ok(!r.stdout.includes(LINK), 'the link is not printed');
				assert.ok(!r.stdout.includes(TOKEN) && !r.stderr.includes(TOKEN));
				assert.match(r.stdout, /fixture smoke-0123456789abcdef/);
				// A link to another console than the one expected is not used.
				const elsewhere = path.join(dir, 'elsewhere');
				const other = await run(
					['--api', api, '--smoke', '--console', 'https://console.example.org', '--out', elsewhere],
					{ KOFRA_OPERATOR_TOKEN: TOKEN }
				);
				assert.equal(other.code, 1);
				assert.equal(existsSync(elsewhere), false);
			}
		);
	} finally {
		rmSync(dir, { recursive: true });
	}
});

test('a named fixture is minted, and malformed answers write no file', async () => {
	const dir = mkdtempSync(path.join(tmpdir(), 'kofra-invite-'));
	try {
		const named = `release_qa${'@'}fixtures.kofra.invalid`;
		const good = {
			id: 'inv_smoke_0000000000000000000000000b',
			email: named,
			smoke: true,
			url: LINK,
			expires_at_ms: Date.now() + 3_600_000
		};
		for (const [label, answer, extra, code] of [
			['named fixture', good, ['--email', named], 0],
			['another address than asked', good, ['--email', `other${'@'}fixtures.kofra.invalid`], 1],
			['no host', { ...good, url: `https://:/signup?invite=${'a'.repeat(43)}` }, [], 1],
			['far expiry', { ...good, expires_at_ms: Number.MAX_SAFE_INTEGER }, [], 1],
			['past expiry', { ...good, expires_at_ms: 1 }, [], 1],
			['id not a string', { ...good, id: 7 }, [], 1],
			[
				'link in the address',
				{ ...good, email: `${'a'.repeat(43)}${'@'}fixtures.kofra.invalid` },
				[],
				1
			],
			[
				'remote plain HTTP link',
				{ ...good, url: `http://console.example.com/signup?invite=${'a'.repeat(43)}` },
				[],
				1
			],
			['extra query', { ...good, url: `${LINK}&next=x` }, [], 1]
		]) {
			const out = path.join(dir, label.replaceAll(' ', '-'));
			await withApi(
				() => [201, answer],
				async (api) => {
					const r = await run(['--api', api, '--smoke', ...extra, '--out', out], {
						KOFRA_OPERATOR_TOKEN: TOKEN
					});
					assert.equal(r.code, code, `${label}: ${r.stderr}`);
					assert.equal(existsSync(out), code === 0, label);
				}
			);
		}
		// A bare or invalid --console is refused before any request.
		for (const extra of [
			['--console'],
			['--console', 'console.example.com'],
			['--console', 'https://console.example.com:bad']
		]) {
			const out = path.join(dir, 'console');
			const r = await run(['--api', 'http://127.0.0.1:9', '--smoke', '--out', out, ...extra], {
				KOFRA_OPERATOR_TOKEN: TOKEN
			});
			assert.equal(r.code, 2, extra.join(' '));
			assert.equal(existsSync(out), false);
		}
	} finally {
		rmSync(dir, { recursive: true });
	}
});

test("a person's invite is minted with the token from an owner-only file", async () => {
	const dir = mkdtempSync(path.join(tmpdir(), 'kofra-invite-'));
	try {
		const out = path.join(dir, 'link');
		const tokenFile = path.join(dir, 'token');
		writeFileSync(tokenFile, `${TOKEN}\n`, { mode: 0o600 });
		const person = `Ada${'@'}Example.com`;
		await withApi(
			(req) =>
				req.headers.authorization === `Bearer ${TOKEN}`
					? [
							201,
							{
								id: 'inv_conf_0000000000000000000000000c',
								email: person.toLowerCase(),
								smoke: false,
								url: LINK,
								expires_at_ms: Date.now() + 7 * 86_400_000
							}
						]
					: [401, { code: 'unauthenticated' }],
			async (api, seen) => {
				const r = await run([
					'--api',
					api,
					'--email',
					person,
					'--console',
					'https://console.example.com',
					'--token-file',
					tokenFile,
					'--out',
					out
				]);
				assert.equal(r.code, 0, r.stderr);
				assert.deepEqual(JSON.parse(seen[0].body), { smoke: false, email: person });
				assert.equal(readFileSync(out, 'utf8'), `${LINK}\n`);
				// A person's address is not printed.
				assert.ok(!r.stdout.toLowerCase().includes(person.toLowerCase()));
				assert.match(r.stdout, /^invite inv_conf_0000000000000000000000000c written/);
				// A token file others can read is refused before any request.
				chmodSync(tokenFile, 0o640);
				const shared = path.join(dir, 'shared');
				const refused = await run([
					'--api',
					api,
					'--smoke',
					'--token-file',
					tokenFile,
					'--out',
					shared
				]);
				assert.equal(refused.code, 2);
				assert.match(refused.stderr, /owner only/);
				assert.equal(seen.length, 1);
				assert.equal(existsSync(shared), false);
			}
		);
	} finally {
		rmSync(dir, { recursive: true });
	}
});

test('a malformed success answer is not used or echoed', async () => {
	const dir = mkdtempSync(path.join(tmpdir(), 'kofra-invite-'));
	try {
		const out = path.join(dir, 'link');
		await withApi(
			() => [
				201,
				{
					id: LINK,
					email: TOKEN,
					smoke: true,
					url: LINK,
					expires_at_ms: Date.now() + 3_600_000
				}
			],
			async (api) => {
				const r = await run(['--api', api, '--smoke', '--out', out], {
					KOFRA_OPERATOR_TOKEN: TOKEN
				});
				assert.equal(r.code, 1);
				assert.match(r.stderr, /not a well-formed invite/);
				for (const output of [r.stdout, r.stderr]) {
					assert.ok(!output.includes(TOKEN) && !output.includes(LINK));
				}
				assert.equal(existsSync(out), false);
			}
		);
	} finally {
		rmSync(dir, { recursive: true });
	}
});

test('a refused mint leaves no file, and the token never comes from argv', async () => {
	const dir = mkdtempSync(path.join(tmpdir(), 'kofra-invite-'));
	try {
		const out = path.join(dir, 'link');
		await withApi(
			() => [401, { code: 'unauthenticated' }],
			async (api) => {
				const r = await run(['--api', api, '--email', `ada${'@'}example.com`, '--out', out], {
					KOFRA_OPERATOR_TOKEN: 'wrong'
				});
				assert.equal(r.code, 1);
				assert.match(r.stderr, /HTTP 401 unauthenticated/);
				assert.equal(existsSync(out), false);
				const none = await run(['--api', api, '--smoke', '--out', out]);
				assert.equal(none.code, 2);
				assert.equal(existsSync(out), false);
			}
		);
		// A malformed token is refused before any request and never echoed.
		const secretish = `${TOKEN}\nInjected: header`;
		const malformed = await run(['--api', 'http://127.0.0.1:9', '--smoke', '--out', out], {
			KOFRA_OPERATOR_TOKEN: secretish
		});
		assert.equal(malformed.code, 2);
		assert.ok(!malformed.stderr.includes(TOKEN) && !malformed.stdout.includes(TOKEN));
		assert.equal(existsSync(out), false);
		// An unreachable API gives a fixed message.
		const down = await run(['--api', 'http://127.0.0.1:9', '--smoke', '--out', out], {
			KOFRA_OPERATOR_TOKEN: TOKEN
		});
		assert.equal(down.code, 1);
		assert.match(down.stderr, /could not be reached/);
		assert.ok(!down.stderr.includes(TOKEN));
		assert.equal(existsSync(out), false);
		const remote = await run(['--api', 'http://api.example.com', '--smoke', '--out', out], {
			KOFRA_OPERATOR_TOKEN: TOKEN
		});
		assert.equal(remote.code, 2, 'plain HTTP only to this machine');
	} finally {
		rmSync(dir, { recursive: true });
	}
});

test('an invite from an API before confirming invites is kept, with a note that mail follows', async () => {
	const dir = mkdtempSync(path.join(tmpdir(), 'kofra-invite-'));
	try {
		const out = path.join(dir, 'link');
		const tokenFile = path.join(dir, 'token');
		writeFileSync(tokenFile, `${TOKEN}\n`, { mode: 0o600 });
		const person = `ada${'@'}example.com`;
		await withApi(
			() => [
				201,
				{
					id: 'inv_0000000000000000000000000d',
					email: person,
					smoke: false,
					url: LINK,
					expires_at_ms: Date.now() + 7 * 86_400_000
				}
			],
			async (api) => {
				const r = await run([
					'--api',
					api,
					'--email',
					person,
					'--token-file',
					tokenFile,
					'--out',
					out
				]);
				assert.equal(r.code, 0, r.stderr);
				assert.equal(readFileSync(out, 'utf8'), `${LINK}\n`);
				assert.match(r.stdout, /^invite inv_0000000000000000000000000d written/);
				assert.match(r.stdout, /still mails a confirmation link/);
			}
		);
	} finally {
		rmSync(dir, { recursive: true });
	}
});
