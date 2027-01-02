import { test, before, after } from 'node:test';
import assert from 'node:assert/strict';
import { createHash, createHmac, randomBytes, randomUUID } from 'node:crypto';
import { cpSync, writeFileSync } from 'node:fs';
import path from 'node:path';
import { setTimeout as delay } from 'node:timers/promises';
import { fileURLToPath } from 'node:url';
import { scanLine } from '../../../tools/f7/check.mjs';
import { workerRefusal } from '../../../tools/release/worker-settings.mjs';
import { createLocalWorkerLifecycle, withTempDir } from './lifecycle.mjs';
import { cardMissingUsage } from './tests/card-missing-usage.mjs';
import { checkoutGuard } from './tests/checkout-guard.mjs';
import { checkoutRetries } from './tests/checkout-retries.mjs';
import { clientRestores } from './tests/client-restores.mjs';
import { customerRetries } from './tests/customer-retries.mjs';
import { dailyBill } from './tests/daily-bill.mjs';
import { legacyPaymentSource } from './tests/legacy-payment-source.mjs';
import { externalMode } from './tests/external-mode.mjs';
import { cancelAgain } from './tests/cancel-again.mjs';
import { journeyTeardown } from './tests/journey-teardown.mjs';
import { lateUsage } from './tests/late-usage.mjs';
import { usageReplay } from './tests/usage-replay.mjs';
import { storageBindingVariables } from './tests/storage-tokens.mjs';
import { pendingActions } from './tests/pending.mjs';
import { returningCustomer } from './tests/returning-customer.mjs';

const here = path.dirname(fileURLToPath(import.meta.url));
const root = path.resolve(here, '..');
const PORT = Number(process.env.KOFRA_E2E_PORT ?? 18799);
const EXTERNAL = process.env.KOFRA_E2E_URL;
const BASE = EXTERNAL ?? `http://127.0.0.1:${PORT}`;
const RUN = randomBytes(4).toString('hex');
const PW = `e2e ${randomBytes(12).toString('base64url')} password`;
const recordedCleanup = {
	emails: new Set(),
	userIds: new Set(),
	workspaceIds: new Set(),
	inviteIds: new Set()
};
const recordEmail = (address) => {
	recordedCleanup.emails.add(address.trim().toLowerCase());
	return address;
};
const at = (local) => recordEmail(`${local}+${RUN}${'@'}example.com`);
const wrangler = path.join(root, 'node_modules', '.bin', 'wrangler');

const fixtureAt = (local) => recordEmail(`${local}-${RUN}${'@'}fixtures.kofra.invalid`);
const CLEANUP_TOKEN = EXTERNAL
	? process.env.KOFRA_E2E_CLEANUP_TOKEN
	: randomBytes(32).toString('base64url');
if (CLEANUP_TOKEN !== undefined && !/^[A-Za-z0-9._~+/=-]{1,512}$/.test(CLEANUP_TOKEN)) {
	throw new Error('KOFRA_E2E_CLEANUP_TOKEN is malformed');
}
const OPERATOR_TOKEN = EXTERNAL
	? process.env.KOFRA_E2E_OPERATOR_TOKEN
	: randomBytes(32).toString('base64url');
// Checked before it goes into a header, whose error messages quote it.
if (OPERATOR_TOKEN !== undefined && !/^[A-Za-z0-9._~+/=-]{1,512}$/.test(OPERATOR_TOKEN)) {
	throw new Error('KOFRA_E2E_OPERATOR_TOKEN is malformed');
}
const OPERATOR_ON = !EXTERNAL || process.env.KOFRA_E2E_OPERATOR !== 'off';
const OPERATOR_BASE = EXTERNAL ? process.env.KOFRA_E2E_API : `${BASE}/public`;
const STAGING_API = 'https://api-staging.kofra.app';
if (EXTERNAL && (OPERATOR_TOKEN || OPERATOR_BASE) && OPERATOR_BASE !== STAGING_API) {
	throw new Error(`KOFRA_E2E_API must be ${STAGING_API}`);
}
const keys = {
	ACCOUNT_SECRET_KEY: randomBytes(32).toString('hex'),
	ASSERTION_KEY: process.env.KOFRA_E2E_ASSERTION_KEY ?? randomBytes(32).toString('hex'),
	CURSOR_KEY: randomBytes(32).toString('hex'),
	...(OPERATOR_TOKEN && {
		OPERATOR_TOKEN_SHA256: createHash('sha256').update(OPERATOR_TOKEN).digest('hex')
	})
};
const localWorker = createLocalWorkerLifecycle({
	external: EXTERNAL,
	base: BASE,
	port: PORT,
	runId: RUN,
	root,
	wrangler,
	cleanupToken: CLEANUP_TOKEN,
	cleanupTargets: () => ({
		emails: [...recordedCleanup.emails],
		user_ids: [...recordedCleanup.userIds],
		workspace_ids: [...recordedCleanup.workspaceIds],
		invite_ids: [...recordedCleanup.inviteIds]
	}),
	envVars: { ...keys, ...storageBindingVariables }
});

before(() => localWorker.start());

after(() => localWorker.stop());

const timeId = (prefix) => new RegExp(`^${prefix}_[0-7][0-9a-hjkmnp-tv-z]{25}$`);
const ID = {
	aud: timeId('aud'),
	invite: timeId('inv_smoke'),
	req: timeId('req'),
	ses: timeId('ses'),
	tok: timeId('tok'),
	usr: timeId('usr'),
	// Random throughout: a workspace ID holds no time.
	ws: /^ws_[0-9a-hjkmnp-tv-z]{26}$/
};
const SECRET = /^[A-Za-z0-9_-]{43}$/;
const RECOVERY_CODES = {
	recovery_codes: [/^[0-9a-hjkmnp-tv-z]{5}-[0-9a-hjkmnp-tv-z]{5}$/]
};
const ISSUED = { session: { token: SECRET } };
const LISTED_TOKEN = { created_by: ID.usr, id: ID.tok };
const CREATED_TOKEN = {
	...LISTED_TOKEN,
	token: /^kofra_tok_[0-7][0-9a-hjkmnp-tv-z]{25}_[A-Za-z0-9]{46}$/
};
const ERASED = { user_id: ID.usr, workspaces: [ID.ws] };
// Where each successful answer holds generated values, and their exact shape.
// A roll has a token ID in its path, so neutralResponse matches it on its own.
const GENERATED = {
	'201 /operator/v1/invites': {
		id: ID.invite,
		url: /(?<=^https?:\/\/[^/?#]+\/signup\?invite=)[A-Za-z0-9_-]{43}$/
	},
	'200 /operator/v1/fixtures/erase': ERASED,
	'202 /operator/v1/fixtures/erase': ERASED,
	'200 /account/v1/login/password': ISSUED,
	'200 /account/v1/login/totp': ISSUED,
	'200 /account/v1/login/recovery': ISSUED,
	'200 /account/v1/session/resolve': {
		csrf: SECRET,
		session: { id: ID.ses },
		user: { id: ID.usr },
		workspaces: [{ id: ID.ws }]
	},
	'200 /account/v1/sessions': { data: [{ id: ID.ses }] },
	'201 /account/v1/workspaces': { id: ID.ws },
	'200 /account/v1/totp/begin': {
		secret: /^[A-Z2-7]{32}$/,
		uri: /(?<=^otpauth:\/\/totp\/[^?#]+\?secret=)[A-Z2-7]{32}(?=&issuer=Kofra&algorithm=SHA1&digits=6&period=30$)/
	},
	'200 /account/v1/totp/confirm': RECOVERY_CODES,
	'200 /account/v1/recovery-codes': RECOVERY_CODES,
	'200 /v1/account': { id: ID.ws },
	'201 /v1/tokens': CREATED_TOKEN,
	'200 /v1/tokens': { data: [LISTED_TOKEN] },
	'200 /public/v1/tokens/verify': { id: ID.tok, workspace_id: ID.ws },
	'200 /v1/audit': {
		data: [
			{
				actor_id: ID.usr,
				credential_id: ID.tok,
				id: ID.aud,
				request_id: ID.req,
				target: ID.tok
			}
		]
	}
};

// Drops only the text a pattern matches, so everything around it still counts.
function withoutGenerated(value, fields) {
	if (fields instanceof RegExp)
		return typeof value === 'string' ? value.replace(fields, '') : value;
	if (Array.isArray(fields))
		return Array.isArray(value) ? value.map((v) => withoutGenerated(v, fields[0])) : value;
	if (value === null || typeof value !== 'object' || Array.isArray(value)) return value;
	return Object.fromEntries(
		Object.entries(value).map(([k, v]) => [
			k,
			Object.hasOwn(fields, k) ? withoutGenerated(v, fields[k]) : v
		])
	);
}

// A digit followed by letters inside a generated value starts a new word for
// the short-prefix rule. Keep strict matches everywhere, including in values.
function neutralResponse(text, response, path) {
	const hits = text.split('\n').flatMap((line) => scanLine(line));
	if (!hits.length) return true;
	if (hits.some((hit) => hit.cls !== 'short')) return false;
	let body;
	try {
		body = JSON.parse(text);
	} catch {
		return false;
	}
	// Only edit canonical Worker JSON. Never lose duplicate keys or raw text
	// through parsing and re-serialization.
	if (JSON.stringify(body) !== text) return false;
	if (
		response.headers.get('Content-Type') === 'application/problem+json' &&
		typeof body?.request_id === 'string' &&
		ID.req.test(body.request_id) &&
		body.request_id === response.headers.get('Kofra-Request-Id')
	) {
		body.request_id = 'req';
	} else {
		const rolled = /^\/public\/v1\/tokens\/([^/]+)\/roll$/.exec(path)?.[1];
		const fields =
			response.status === 201 && ID.tok.test(rolled)
				? CREATED_TOKEN
				: GENERATED[`${response.status} ${path}`];
		if (!fields) return false;
		body = withoutGenerated(body, fields);
	}
	return scanLine(JSON.stringify(body)).length === 0;
}

async function neutralText(response, path) {
	const text = await response.text();
	assert.ok(neutralResponse(text, response, path), 'response text is neutral');
	return text;
}

test('short prefixes in generated IDs do not exempt other response text', () => {
	const alphabet = '0123456789abcdefghjkmnpqrstvwxyz';
	const bytes = createHash('sha256').update('synthetic-6286').digest().subarray(0, 16);
	const suffix = '01kx012345' + Array.from(bytes, (b) => alphabet[b % 32]).join('');
	const request_id = 'req_' + suffix;
	const id = 'ses_' + suffix;
	for (const value of [request_id, id])
		assert.deepEqual(
			scanLine(value).map((h) => h.cls),
			['short']
		);
	const problem = new Response(null, {
		status: 401,
		headers: { 'Content-Type': 'application/problem+json', 'Kofra-Request-Id': request_id }
	});
	assert.ok(neutralResponse(JSON.stringify({ request_id }), problem));
	assert.ok(!neutralResponse(JSON.stringify({ request_id, detail: request_id }), problem));
	problem.headers.set('Kofra-Request-Id', 'req_' + '0'.repeat(26));
	assert.ok(!neutralResponse(JSON.stringify({ request_id }), problem));
	const sessions = '/account/v1/sessions';
	const listing = JSON.stringify({ data: [{ id }] });
	assert.ok(neutralResponse(listing, new Response(), sessions));
	assert.ok(!neutralResponse(listing, new Response(), '/other'));
	assert.ok(!neutralResponse(listing, new Response(null, { status: 401 }), sessions));
	assert.ok(!neutralResponse(`{"data":[{"id":"${id}","id":"other"}]}`, new Response(), sessions));
	assert.ok(
		!neutralResponse(JSON.stringify({ data: [{ id, user_agent: id }] }), new Response(), sessions)
	);
	assert.ok(
		!neutralResponse(JSON.stringify({ data: [{ id: id + '0' }] }), new Response(), sessions)
	);
});

test('short prefixes in generated values do not exempt other response text', () => {
	const spell = (seed, alphabet, length) =>
		Array.from(
			createHash('sha512').update(`synthetic-${seed}`).digest().subarray(0, length),
			(b) => alphabet[b % alphabet.length]
		).join('');
	const digits = '0123456789';
	const lower = 'abcdefghijklmnopqrstuvwxyz';
	const upper = lower.toUpperCase();
	const crockford = '0123456789abcdefghjkmnpqrstvwxyz';
	const timed = '0' + spell(78, crockford, 25);
	const [usr, tok, aud, req, ses] = ['usr', 'tok', 'aud', 'req', 'ses'].map((p) => `${p}_${timed}`);
	const inv = `inv_smoke_${timed}`;
	const ws = `ws_${spell(78, crockford, 26)}`;
	const secret = spell(921, `${upper}${lower}${digits}-_`, 43);
	const token = `kofra_${tok}_${spell(4461, digits + upper + lower, 46)}`;
	const totp = spell(5197, `${upper}234567`, 32);
	const code = spell(13049, crockford, 10).replace(/^.{5}/, '$&-');
	const classes = (value) => scanLine(value).map((h) => h.cls);
	for (const value of [usr, tok, aud, req, ses, inv, ws, secret, token, totp, code])
		assert.deepEqual(classes(value), ['short']);
	assert.match(ws, /^ws_[^0-7]/, 'a workspace ID has no time in front');

	const neutral = (body, status, path) =>
		neutralResponse(JSON.stringify(body), new Response(null, { status }), path);
	const issued = { session: { token: secret }, state: 'signed_in' };
	const created = { created_by: usr, id: tok, name: 'ci', token };
	const erased = { user_id: usr, workspaces: [ws] };
	const roll = `/public/v1/tokens/${tok}/roll`;
	const cases = [
		[
			201,
			'/operator/v1/invites',
			{ id: inv, url: `http://localhost:4176/signup?invite=${secret}` }
		],
		[200, '/operator/v1/fixtures/erase', erased],
		[202, '/operator/v1/fixtures/erase', erased],
		[200, '/account/v1/login/password', issued],
		[200, '/account/v1/login/totp', issued],
		[200, '/account/v1/login/recovery', issued],
		[
			200,
			'/account/v1/session/resolve',
			{ csrf: secret, session: { id: ses }, user: { id: usr }, workspaces: [{ id: ws }] }
		],
		[200, '/account/v1/sessions', { data: [{ id: ses, user_agent: 'e2e' }] }],
		[201, '/account/v1/workspaces', { id: ws, name: 'Owner' }],
		[
			200,
			'/account/v1/totp/begin',
			{
				secret: totp,
				uri: `otpauth://totp/Kofra%3Aowner?secret=${totp}&issuer=Kofra&algorithm=SHA1&digits=6&period=30`
			}
		],
		[200, '/account/v1/totp/confirm', { recovery_codes: [code, code] }],
		[200, '/account/v1/recovery-codes', { recovery_codes: [code, code] }],
		[200, '/v1/account', { id: ws, state: 'active' }],
		[201, '/v1/tokens', created],
		[200, '/v1/tokens', { data: [{ created_by: usr, id: tok, name: 'ci' }] }],
		[201, roll, created],
		[200, '/public/v1/tokens/verify', { id: tok, workspace_id: ws }],
		[
			200,
			'/v1/audit',
			{ data: [{ actor_id: usr, credential_id: tok, id: aud, request_id: req, target: tok }] }
		]
	];
	const strings = (value, at = []) =>
		typeof value === 'string'
			? [[at, value]]
			: Object.entries(value).flatMap(([key, v]) => strings(v, [...at, key]));
	for (const [status, path, body] of cases) {
		const name = `${status} ${path}`;
		assert.ok(neutral(body, status, path), name);
		assert.ok(!neutral(body, 400, path), `${name}: another status`);
		assert.ok(!neutral(body, status, '/other'), `${name}: another route`);
		assert.ok(!neutral({ nested: body }, status, path), `${name}: another place`);
		assert.ok(
			!neutralResponse(`${JSON.stringify(body)} `, new Response(null, { status }), path),
			`${name}: raw text`
		);
		for (const [at, value] of strings(body)) {
			if (!classes(value).length) continue;
			const field = `${name} ${at.join('.')}`;
			assert.ok(!neutral({ ...body, detail: value }, status, path), `${field}: repeated in text`);
			for (const malformed of [`x${value}`, `${value}0`, [value], { value }]) {
				const changed = structuredClone(body);
				at.slice(0, -1).reduce((o, key) => o[key], changed)[at.at(-1)] = malformed;
				assert.ok(!neutral(changed, status, path), `${field}: malformed`);
			}
		}
	}
	for (const [status, path, body] of [
		[201, '/v1/tokens', { ...created, created_by: tok }],
		[201, '/v1/tokens', { ...created, name: tok }],
		[201, '/v1/tokens', { data: [created] }],
		[201, '/public/v1/tokens/other/roll', created],
		[200, '/v1/tokens', { data: { 0: { id: tok } } }],
		[200, '/account/v1/login/password', { session: [{ token: secret }] }],
		[200, '/operator/v1/fixtures/erase', { user_id: usr, workspaces: ws }]
	])
		assert.ok(!neutral(body, status, path), `${status} ${path}: misplaced`);

	const rolled = (id) => neutral(created, 201, `/public/v1/tokens/${id}/roll`);
	for (const id of [tok, `tok_0${'0'.repeat(25)}`, `tok_7${'z'.repeat(25)}`])
		assert.ok(rolled(id), `${id}: a token ID`);
	const body = tok.slice(4);
	for (const id of [
		...['i', 'l', 'o', 'u'].flatMap((c) => [
			`tok_${c.repeat(26)}`,
			`tok_${body.slice(0, 12)}${c}${body.slice(13)}`,
			`tok_${body.slice(0, -1)}${c}`
		]),
		`tok_8${body.slice(1)}`,
		`tok_z${body.slice(1)}`,
		`tok_${body.slice(1)}`,
		`tok_${body}0`,
		`tok_${body.toUpperCase()}`,
		`${tok}\n`,
		`${tok}/${tok}`,
		`x${tok}`,
		usr,
		body,
		'',
		'{id}',
		':id',
		'undefined'
	])
		assert.ok(!rolled(id), `${JSON.stringify(id)}: not a token ID`);
	for (const path of [`/v1/tokens/${tok}/roll`, `${roll}/`, `${roll}?a=1`, `/x${roll}`])
		assert.ok(!neutral(created, 201, path), `${path}: not the roll route`);

	const strict = spell(1114525, `${upper}${lower}${digits}-_`, 43);
	assert.ok(classes(strict).includes('strict'));
	const login = { session: { token: strict }, state: 'signed_in' };
	assert.ok(!neutral(login, 200, '/account/v1/login/password'), 'a strict match always counts');
});

async function operatorCall(method, { body, token, path = '/operator/v1/invites' } = {}) {
	let answer;
	try {
		answer = await call(method, path, { body, token, base: OPERATOR_BASE });
	} catch (e) {
		if (e instanceof assert.AssertionError) throw e;
	}
	// A fixed message, without the original error: it can quote the headers.
	if (!answer) throw new Error('operator request failed');
	return answer;
}

/** Checks that `email` was told `what` and that no notice of theirs is left to mail. */
async function assertNoticed(email, what) {
	if (EXTERNAL) return;
	const to = encodeURIComponent(email);
	let seen;
	for (let tries = 0; tries < 30; tries++) {
		const mail = await fetch(`${BASE}/__test/outbox?to=${to}`);
		const notices = await fetch(`${BASE}/__test/notices?to=${to}`);
		const { text } = mail.ok ? await mail.json() : { text: '' };
		seen = { text, ...(await notices.json()) };
		if (text.includes(what) && seen.pending === 0) return;
		await delay(100);
	}
	assert.fail(`not mailed and cleared: ${what}: ${JSON.stringify(seen)}`);
}

async function call(method, p, { session, body, token, key, base = BASE } = {}) {
	const headers = { 'Kofra-Client-IP': '203.0.113.9', 'Kofra-User-Agent': 'e2e' };
	if (session) headers['Kofra-Session'] = session;
	if (token) headers.Authorization = `Bearer ${token}`;
	if (key) headers['Idempotency-Key'] = key;
	if (body !== undefined) headers['Content-Type'] = 'application/json';
	const r = await fetch(`${base}${p}`, {
		redirect: 'error',
		method,
		headers,
		body: body === undefined ? undefined : JSON.stringify(body)
	});
	const text = await neutralText(r, p);
	let json = null;
	try {
		json = JSON.parse(text);
	} catch {
		// empty or not JSON
	}
	if (json && typeof json === 'object') {
		if (typeof json.id === 'string') {
			if (json.id.startsWith('usr_')) recordedCleanup.userIds.add(json.id);
			else if (json.id.startsWith('ws_')) recordedCleanup.workspaceIds.add(json.id);
			else if (json.id.startsWith('inv_')) recordedCleanup.inviteIds.add(json.id);
		}
		if (typeof json.user?.id === 'string' && json.user.id.startsWith('usr_'))
			recordedCleanup.userIds.add(json.user.id);
		if (Array.isArray(json.workspaces)) {
			for (const ws of json.workspaces)
				if (typeof ws?.id === 'string' && ws.id.startsWith('ws_'))
					recordedCleanup.workspaceIds.add(ws.id);
		}
	}
	return { status: r.status, json, headers: r.headers };
}

function b32decode(s) {
	const alphabet = 'ABCDEFGHIJKLMNOPQRSTUVWXYZ234567';
	let bits = '';
	for (const c of s.replace(/=+$/, '').toUpperCase())
		bits += alphabet.indexOf(c).toString(2).padStart(5, '0');
	const out = [];
	for (let i = 0; i + 8 <= bits.length; i += 8) out.push(parseInt(bits.slice(i, i + 8), 2));
	return Buffer.from(out);
}

function totp(secret, step) {
	const msg = Buffer.alloc(8);
	msg.writeBigUInt64BE(BigInt(step));
	const h = createHmac('sha1', b32decode(secret)).update(msg).digest();
	const o = h[h.length - 1] & 0xf;
	const n = ((h[o] & 0x7f) << 24) | (h[o + 1] << 16) | (h[o + 2] << 8) | h[o + 3];
	return String(n % 1_000_000).padStart(6, '0');
}

const b64url = (b) => Buffer.from(b).toString('base64url');

function assertion(workspace, user, session) {
	const exp = Math.floor(Date.now() / 1000) + 50;
	const payload = b64url(`v1|${workspace}|${user}|${session}|${exp}`);
	const tag = createHmac('sha256', Buffer.from(keys.ASSERTION_KEY, 'hex'))
		.update(`kofra-console-assertion-v1\n${payload}`)
		.digest();
	return `kofra_cs_${payload}.${b64url(tag)}`;
}

test(
	'HTTP entry points log only from RPC and keep synthetic paths out of their log metadata',
	{ skip: !!EXTERNAL },
	async () => {
		const bucket = `obs-bucket-${RUN}`;
		const key = `obs-key-${RUN}`;
		const objects = `/v1/buckets/${bucket}/objects`;
		for (const [path, entry, status] of [
			[`${objects}?prefix=${key}`, 'console', 401],
			[`/public${objects}?prefix=${key}`, 'public', 401],
			[`/public${objects}/${key}`, 'public', 404],
			[`/__test/cost-report/${bucket}/${key}`, 'cost_report', 404]
		]) {
			const response = await fetch(`${BASE}${path}`);
			assert.equal(response.status, status);
			if (entry !== 'cost_report') {
				assert.equal(response.headers.get('Content-Type'), 'application/problem+json');
			}
			assert.equal(response.headers.has('Kofra-Body-Bytes'), false);
			const id = response.headers.get('Kofra-Request-Id');
			assert.ok(id);
			const bytes = (await response.arrayBuffer()).byteLength;
			assert.ok(bytes > 0);
			let rows = [];
			// The runtime delivers console logs to the local observer asynchronously.
			// Wrangler prefixes the log arguments with the service name.
			for (let attempt = 0; attempt < 50 && rows.length === 0; attempt++) {
				const logs = await fetch(`${BASE}/cdn-cgi/local/explorer/api/local/observability/query`, {
					method: 'POST',
					headers: { 'Content-Type': 'application/json' },
					body: JSON.stringify({
						sql: `SELECT json_extract(logs.message, '$[1].bytesOut'),
					             json_extract(logs.message, '$[1].entry'),
						             json_extract(spans.attributes, '$."jsrpc.method"'),
						             logs.message, json(spans.attributes)
					      FROM logs JOIN spans USING (trace_id, span_id)
					      WHERE json_extract(logs.message, '$[1].requestId') = ? LIMIT 2`,
						params: [id]
					})
				});
				assert.equal(logs.status, 200);
				({
					result: { rows }
				} = await logs.json());
				if (rows.length === 0) await delay(100);
			}
			assert.equal(rows.length, 1);
			const [loggedBytes, loggedEntry, rpcMethod, message, metadata] = rows[0];
			assert.deepEqual([loggedEntry, rpcMethod], [entry, 'handleHttp']);
			assert.equal(loggedBytes, entry === 'cost_report' ? null : bytes);
			for (const marker of [bucket, key]) {
				assert.equal(message.includes(marker), false);
				assert.equal(metadata.includes(marker), false);
			}
		}
	}
);

test(
	'the cost report is absent on every ingress with the flag unset',
	{ skip: !!EXTERNAL },
	async () => {
		for (const path of [
			'/internal/cost/v1/report',
			'/public/internal/cost/v1/report',
			'/__test/cost-report'
		]) {
			const response = await fetch(`${BASE}${path}`);
			assert.equal(response.status, 404, path);
			assert.equal(response.headers.get('Cache-Control'), 'no-store');
		}
	}
);

test('a release learns which host the built Worker refuses', { skip: !!EXTERNAL }, async () => {
	await withTempDir('kofra-api-bundle-', async (bundle) => {
		for (const part of [
			'entry.mjs',
			'private-fetch.mjs',
			'request-log.mjs',
			'build',
			'cost-telemetry'
		])
			cpSync(path.join(root, part), path.join(bundle, part), { recursive: true });
		const config = path.join(bundle, 'wrangler.json');
		const hosts = {
			CONSOLE_ORIGIN: 'https://xn--bcher-kva.example',
			S3_ENDPOINT: 'https://xn--4dbcd'
		};
		const ask = (host) => {
			const vars = {
				KOFRA_ENV: 'local',
				SIGNUP_MODE: 'invite',
				MAIL_MODE: 'outbox',
				MAIL_FROM: 'noreply@example.com',
				...hosts,
				...host
			};
			writeFileSync(
				config,
				JSON.stringify({ main: 'entry.mjs', compatibility_date: '2026-11-19', vars })
			);
			return workerRefusal(config, keys);
		};
		assert.equal(await ask({}), null);
		for (const name of Object.keys(hosts))
			for (const host of ['xn--a.example', 'xn--q-ueb39q.example', 'console.xn--a-ccb52s'])
				assert.equal(await ask({ [name]: `https://${host}` }), `Invalid setting ${name}`, host);
	});
});

test('billing flag off leaves both entry points dark with the base schema', async () => {
	for (const prefix of ['', '/public']) {
		const hook = await call('POST', `${prefix}/webhooks/stripe`);
		assert.equal(hook.status, 404);
		assert.equal(hook.json.code, 'not_found');
		for (const [method, endpoint] of [
			['GET', 'state'],
			['POST', 'checkout'],
			['POST', 'portal'],
			['POST', 'cancel'],
			['POST', 'withdraw'],
			['POST', 'webhook'],
			['POST', 'first-put']
		]) {
			const { status, json } = await call(method, `${prefix}/billing/v1/${endpoint}`);
			assert.equal(status, 404);
			assert.equal(json.code, 'not_found');
		}
		const plans = await call('GET', `${prefix}/public/v1/plans`);
		assert.equal(plans.status, 404);
		assert.equal(plans.json.code, 'not_found');
	}
});

pendingActions({ skip: !!EXTERNAL });
returningCustomer({ skip: !!EXTERNAL });
checkoutGuard({ skip: !!EXTERNAL });
checkoutRetries({ skip: !!EXTERNAL });
clientRestores({ skip: !!EXTERNAL });
customerRetries({ skip: !!EXTERNAL });
dailyBill({ skip: !!EXTERNAL });
legacyPaymentSource({ skip: !!EXTERNAL });
journeyTeardown({ skip: !!EXTERNAL });
lateUsage({ skip: !!EXTERNAL });
cardMissingUsage({ skip: !!EXTERNAL });
usageReplay({ skip: !!EXTERNAL });

cancelAgain({ skip: !!EXTERNAL });

test('the account interface does not exist on the public entry point', async () => {
	for (const m of ['GET', 'POST']) {
		const r = await call(m, '/public/account/v1/session/resolve', {
			body: m === 'POST' ? {} : undefined
		});
		assert.equal(r.status, 404);
	}
	const r = await call('GET', '/public/v1/account');
	assert.equal(r.status, 401);
	const propfind = await call('PROPFIND', '/v1/buckets');
	assert.equal(propfind.status, 405);
	const forged = await call('GET', '/public/v1/account', {
		token: assertion('ws_x', 'usr_x', 'ses_x')
	});
	assert.equal(forged.status, 401);
});

test(
	'the operator interface needs its token and exists only on the public entry point',
	{ skip: !OPERATOR_BASE },
	async () => {
		const refused = OPERATOR_ON ? 401 : 404;
		const none = await operatorCall('POST', { body: { smoke: true } });
		assert.equal(none.status, refused);
		assert.equal(none.headers.get('Cache-Control'), 'no-store');
		const wrong = await operatorCall('POST', {
			token: randomBytes(32).toString('base64url'),
			body: { smoke: true }
		});
		assert.equal(wrong.status, refused);
		const forged = await operatorCall('POST', {
			token: assertion('ws_x', 'usr_x', 'ses_x'),
			body: { smoke: true }
		});
		assert.equal(forged.status, refused);
		if (OPERATOR_ON) assert.equal(none.json.code, 'unauthenticated');
		const console = await call('POST', '/operator/v1/invites', {
			token: randomBytes(32).toString('base64url'),
			body: { smoke: true }
		});
		assert.equal(console.status, 404);
	}
);

test(
	'an operator smoke invite signs up one verified, mail-less, read-only fixture',
	{ skip: !OPERATOR_ON || !OPERATOR_TOKEN },
	async (t) => {
		const email = fixtureAt('smoke');
		let invite;
		let session;
		let me;

		await t.test('the operator mints a single-use, short-lived, audited invite', async () => {
			const get = await operatorCall('GET', { token: OPERATOR_TOKEN });
			assert.equal(get.status, 405);
			const real = await operatorCall('POST', {
				token: OPERATOR_TOKEN,
				body: { smoke: true, email: at('person') }
			});
			assert.equal(real.status, 400);
			assert.equal(real.json.code, 'validation_failed');
			const before = Date.now();
			const r = await operatorCall('POST', {
				token: OPERATOR_TOKEN,
				body: { smoke: true, email, ttl_minutes: 30 }
			});
			assert.equal(r.status, 201, r.json?.code);
			assert.equal(r.headers.get('Cache-Control'), 'no-store');
			assert.equal(r.json.email, email);
			assert.equal(r.json.smoke, true);
			assert.match(r.json.id, /^inv_smoke_[0-9a-hjkmnp-tv-z]{26}$/);
			assert.ok(r.json.expires_at_ms > before + 29 * 60_000);
			assert.ok(r.json.expires_at_ms <= Date.now() + 30 * 60_000);
			const m = /\/signup\?invite=([A-Za-z0-9_-]{43})$/.exec(r.json.url);
			assert.ok(m, 'a console sign-up link');
			invite = m[1];
			const audit = await fetch(`${BASE}/__test/audit?target=${r.json.id}`);
			assert.equal(audit.status, 200);
			assert.deepEqual(await audit.json(), {
				workspace_id: '_operator',
				actor_type: 'token',
				actor_id: null,
				credential_id: 'operator',
				operation: 'operator.invites.create',
				outcome: 'succeeded',
				status: 201,
				request_id: r.headers.get('Kofra-Request-Id'),
				ip: null,
				user_agent: null
			});
		});

		await t.test('sign-up needs that invite once and is verified at once', async () => {
			const body = { email, name: 'Release smoke', password: PW };
			const none = await call('POST', '/account/v1/signup', { body });
			assert.equal(none.json.code, 'invite_invalid');
			const ok = await call('POST', '/account/v1/signup', { body: { ...body, invite } });
			assert.equal(ok.status, 202);
			const again = await call('POST', '/account/v1/signup', { body: { ...body, invite } });
			assert.equal(again.json.code, 'invite_invalid', 'an invite works once');
			const r = await call('POST', '/account/v1/login/password', {
				body: { email, password: PW }
			});
			assert.equal(r.status, 200);
			session = r.json.session.token;
			me = (await call('POST', '/account/v1/session/resolve', { session })).json;
			assert.equal(me.needs, 'workspace', 'verified: no address check is asked for');
			if (EXTERNAL) return;
			const ws = await call('POST', '/account/v1/workspaces', {
				session,
				body: { name: 'Release smoke' }
			});
			assert.equal(ws.status, 201);
			me = (await call('POST', '/account/v1/session/resolve', { session })).json;
			assert.equal(me.workspaces.length, 1);
		});

		await t.test('the fixture gets no mail and no upload keys', async () => {
			const forgot = await call('POST', '/account/v1/password/forgot', { body: { email } });
			assert.equal(forgot.status, 202);
			await new Promise((r) => setTimeout(r, 500));
			const outbox = await fetch(`${BASE}/__test/outbox?to=${encodeURIComponent(email)}`);
			assert.equal(outbox.status, 404, 'nothing kept for the fixture');
			if (EXTERNAL) return;
			const cs = assertion(me.workspaces[0].id, me.user.id, me.session.id);
			const upload = await call('POST', '/v1/keys', {
				token: cs,
				body: { name: 'smoke-write', grants: [{ bucket: 'photos', access: 'read_write' }] }
			});
			assert.equal(upload.status, 403);
			assert.equal(upload.json.code, 'account_read_only');
		});
	}
);

test(
	'a journey fixture issues no upload key while billing is off',
	{ skip: !OPERATOR_ON || !OPERATOR_TOKEN || EXTERNAL },
	async () => {
		const email = fixtureAt('journey');
		const r = await operatorCall('POST', { token: OPERATOR_TOKEN, body: { smoke: true, email } });
		assert.equal(r.status, 201, r.json?.code);
		const invite = /\/signup\?invite=([A-Za-z0-9_-]{43})$/.exec(r.json.url)[1];
		const body = { email, name: 'Journey', password: PW, invite };
		assert.equal((await call('POST', '/account/v1/signup', { body })).status, 202);
		const login = await call('POST', '/account/v1/login/password', {
			body: { email, password: PW }
		});
		assert.equal(login.status, 200);
		const session = login.json.session.token;
		const ws = await call('POST', '/account/v1/workspaces', { session, body: { name: 'Journey' } });
		assert.equal(ws.status, 201);
		const me = (await call('POST', '/account/v1/session/resolve', { session })).json;
		const cs = assertion(me.workspaces[0].id, me.user.id, me.session.id);
		const upload = await call('POST', '/v1/keys', {
			token: cs,
			body: { name: 'journey-write', grants: [{ bucket: 'photos', access: 'read_write' }] }
		});
		assert.equal(upload.status, 403);
		assert.equal(upload.json.code, 'account_read_only');
		const teardown = await operatorCall('POST', {
			path: '/operator/v1/fixtures/journey-teardown',
			token: OPERATOR_TOKEN,
			body: { email }
		});
		assert.equal(teardown.status, 404);
		const erase = await operatorCall('POST', {
			path: '/operator/v1/fixtures/erase',
			token: OPERATOR_TOKEN,
			body: { email }
		});
		assert.ok([200, 202].includes(erase.status), String(erase.status));
	}
);

test(
	'the operator erases a smoke fixture and nothing that names it is left',
	{ skip: !OPERATOR_TOKEN, timeout: 120_000 },
	async (t) => {
		const email = fixtureAt('erase');
		const path = '/operator/v1/fixtures/erase';
		const erase = (method, opts = {}) => operatorCall(method, { path, ...opts });
		let me;

		await t.test(
			'a fixture with a session and, locally, a workspace and an API token',
			async () => {
				const r = await operatorCall('POST', {
					token: OPERATOR_TOKEN,
					body: { smoke: true, email }
				});
				assert.equal(r.status, 201, r.json?.code);
				const invite = /invite=([A-Za-z0-9_-]{43})$/.exec(r.json.url)[1];
				const body = { email, name: 'Release smoke', password: PW, invite };
				assert.equal((await call('POST', '/account/v1/signup', { body })).status, 202);
				const login = await call('POST', '/account/v1/login/password', {
					body: { email, password: PW }
				});
				const session = login.json.session.token;
				me = (await call('POST', '/account/v1/session/resolve', { session })).json;
				if (EXTERNAL) return;
				const ws = await call('POST', '/account/v1/workspaces', {
					session,
					body: { name: 'Release smoke' }
				});
				assert.equal(ws.status, 201);
				me = (await call('POST', '/account/v1/session/resolve', { session })).json;
				const cs = assertion(me.workspaces[0].id, me.user.id, me.session.id);
				const tok = await call('POST', '/v1/tokens', {
					token: cs,
					body: { name: 'smoke', scopes: ['buckets:read'], expires_in_days: 1 }
				});
				assert.equal(tok.status, 201, tok.json?.code);
			}
		);

		await t.test('only the operator can erase, and only a fixture', async () => {
			const none = await erase('POST', { body: { email } });
			assert.equal(none.status, 401);
			const wrong = await erase('POST', { token: 'not-the-operator', body: { email } });
			assert.equal(wrong.status, 401);
			const cs = assertion(me.workspaces[0]?.id ?? 'ws_x', me.user.id, me.session.id);
			const session = await erase('POST', { token: cs, body: { email } });
			assert.equal(session.status, 401, 'a console assertion is not the operator');
			const console = await call('POST', '/operator/v1/fixtures/erase', {
				token: OPERATOR_TOKEN,
				body: { email }
			});
			assert.equal(console.status, 404, 'no operator interface on the console binding');
			const get = await erase('GET', { token: OPERATOR_TOKEN });
			assert.equal(get.status, 405);
			const person = await erase('POST', {
				token: OPERATOR_TOKEN,
				body: { email: at('owner') }
			});
			assert.equal(person.status, 403);
			assert.equal(person.json.error, 'fixture_required');
		});

		await t.test(
			'the first request stops the fixture, the second after the drain erases',
			async () => {
				const first = await erase('POST', { token: OPERATOR_TOKEN, body: { email } });
				assert.equal(first.status, 202, first.json?.error);
				assert.equal(first.json.status, 'draining');
				assert.ok(first.json.retry_after >= 30, 'longer than a request can run');
				const stopped = Object.fromEntries(first.json.tables.map((x) => [x.table, x.before]));
				assert.ok(stopped.account_sessions >= 1);
				const cs = assertion(me.workspaces[0]?.id ?? 'ws_x', me.user.id, me.session.id);
				assert.equal((await call('GET', '/v1/account', { token: cs })).status, 401);
				const early = await erase('POST', { token: OPERATOR_TOKEN, body: { email } });
				assert.equal(early.status, 202, 'nothing is erased during the drain');
				await new Promise((r) => setTimeout(r, first.json.retry_after * 1000 + 500));
				const r = await erase('POST', { token: OPERATOR_TOKEN, body: { email } });
				assert.equal(r.status, 200, r.json?.error);
				assert.equal(r.headers.get('Cache-Control'), 'no-store');
				assert.equal(r.json.complete, true);
				assert.equal(r.json.user_id, me.user.id);
				assert.deepEqual(
					r.json.workspaces,
					me.workspaces.map((w) => w.id)
				);
				assert.equal(r.json.storage.buckets, 0);
				assert.equal(r.json.storage.keys_left, 0);
				if (!EXTERNAL) {
					assert.equal(r.json.storage.tenants_retained, 0);
					assert.deepEqual(r.json.storage.smoke_tenants, { before: 1, after: 0 });
				}
				const counts = Object.fromEntries(r.json.tables.map((x) => [x.table, x]));
				for (const table of [
					'account_users',
					'account_invites',
					...(EXTERNAL ? [] : ['api_workspaces', 'api_members', 'api_tokens', 'api_audit'])
				])
					assert.ok(counts[table].before >= 1, table);
				for (const { table, after } of r.json.tables) assert.equal(after, 0, table);
				const audit = await fetch(`${BASE}/__test/audit?target=${me.user.id}`);
				const row = await audit.json();
				assert.equal(row.workspace_id, '_operator');
				assert.equal(row.credential_id, 'operator');
				assert.equal(row.actor_id, null);
				assert.equal(row.ip, null);
				assert.equal(row.user_agent, null);
			}
		);

		await t.test('the fixture is gone', async () => {
			const login = await call('POST', '/account/v1/login/password', {
				body: { email, password: PW }
			});
			assert.notEqual(login.status, 200);
			const again = await erase('POST', { token: OPERATOR_TOKEN, body: { email } });
			assert.equal(again.status, 404);
			assert.equal(again.json.error, 'fixture_not_found');
		});
	}
);

test('invite, sign-up, workspace, API, two-step and recovery', async (t) => {
	const email = at('owner');
	const local = { skip: !!EXTERNAL };
	let session;
	let me;
	let codes;
	let secret;
	let stepAtConfirm;

	await t.test('sign-up with an invite confirms the address', async () => {
		const { id: inviteId, token: invite } = await (
			await fetch(`${BASE}/__test/invite`, { method: 'POST', body: JSON.stringify({ email }) })
		).json();
		if (typeof inviteId === 'string') recordedCleanup.inviteIds.add(inviteId);
		const bad = await call('POST', '/account/v1/signup', {
			body: { invite: 'x'.repeat(43), email, name: 'Owner', password: PW }
		});
		assert.equal(bad.status, 403);
		assert.equal(bad.json.code, 'invite_invalid');
		const r = await call('POST', '/account/v1/signup', {
			body: { invite, email, name: 'Owner', password: PW }
		});
		assert.equal(r.status, 202);
		const again = await call('POST', '/account/v1/signup', {
			body: { invite, email: at('other'), name: 'Other', password: PW }
		});
		assert.equal(again.status, 403);
	});

	await t.test('the invite stands in for the link: nothing is mailed', async () => {
		await new Promise((r) => setTimeout(r, 300));
		const r = await fetch(`${BASE}/__test/outbox?to=${encodeURIComponent(email)}`);
		assert.equal(r.status, 404, 'an invited sign-up gets no confirmation mail');
	});

	await t.test('sign-in and, locally, workspace creation provision storage', async () => {
		const bad = await call('POST', '/account/v1/login/password', {
			body: { email, password: 'not the password' }
		});
		assert.equal(bad.status, 401);
		assert.equal(bad.json.code, 'invalid_credentials');
		const r = await call('POST', '/account/v1/login/password', { body: { email, password: PW } });
		assert.equal(r.status, 200);
		assert.equal(r.json.state, 'signed_in');
		session = r.json.session.token;
		me = (await call('POST', '/account/v1/session/resolve', { session })).json;
		assert.equal(me.needs, 'workspace');
		assert.ok(typeof me.csrf === 'string' && me.csrf.length > 0, 'a CSRF token');
		if (EXTERNAL) return;
		const form = { session, key: randomUUID(), body: { name: "Owner's workspace" } };
		const ws = await call('POST', '/account/v1/workspaces', form);
		assert.equal(ws.status, 201);
		assert.equal(ws.json.state, 'active');
		const again = await call('POST', '/account/v1/workspaces', form);
		assert.equal(again.status, 201);
		assert.deepEqual(again.json, ws.json, 'the same form finds its workspace');
		me = (await call('POST', '/account/v1/session/resolve', { session })).json;
		assert.equal(me.needs, null);
		assert.equal(me.workspaces.length, 1);
	});

	await t.test(
		'a newly provisioned workspace serves the signed-in overview reads',
		local,
		async () => {
			const ws = me.workspaces[0].id;
			const cs = assertion(ws, me.user.id, me.session.id);
			const [account, usage, buckets, keys] = await Promise.all(
				['account', 'usage', 'buckets?limit=200', 'keys?limit=200'].map((route) =>
					call('GET', `/v1/${route}`, { token: cs })
				)
			);
			assert.equal(account.status, 200, `account: ${account.json?.code}`);
			assert.equal(account.json.id, ws);
			assert.equal(account.json.state, 'active');
			assert.equal(usage.status, 200, `usage: ${usage.json?.code}`);
			assert.equal(usage.json.stored_bytes, 0);
			assert.equal(usage.json.object_count, 0);
			assert.equal(usage.json.open_uploads.count, 0);
			assert.equal(usage.json.open_uploads.limit, 0);
			assert.equal(usage.json.storage_remaining_bytes, undefined);
			assert.equal(usage.json.upload_24h.measured, false);
			assert.equal(usage.json.downloads.measured, false);
			assert.equal(usage.json.open_uploads.measured, false);
			assert.equal(buckets.status, 200, `buckets: ${buckets.json?.code}`);
			assert.equal(buckets.headers.get('Content-Type'), 'application/json');
			assert.deepEqual(buckets.json.data, []);
			assert.ok(buckets.headers.get('ratelimit'));
			assert.equal(keys.status, 200, `keys: ${keys.json?.code}`);
			assert.deepEqual(keys.json.data, []);
			const invalidLimit = await call('GET', '/v1/buckets?limit=%30', { token: cs });
			assert.equal(invalidLimit.status, 400);
			assert.equal(invalidLimit.json.code, 'validation_failed');
		}
	);

	await t.test('the API answers console assertions and the tokens they make', local, async () => {
		const ws = me.workspaces[0].id;
		const cs = assertion(ws, me.user.id, me.session.id);
		const create = await call('POST', '/v1/buckets', { token: cs, body: { name: 'photos' } });
		assert.equal(create.status, 201, create.json?.code);
		const duplicate = await call('POST', '/v1/buckets', { token: cs, body: { name: 'photos' } });
		assert.equal(duplicate.status, 409, duplicate.json?.code);
		assert.equal(duplicate.json.code, 'bucket_already_exists');
		const listed = await call('GET', '/v1/buckets', { token: cs });
		assert.equal(listed.status, 200, listed.json?.code);
		assert.deepEqual(
			listed.json.data.map((b) => b.name),
			['photos']
		);
		const objects = '/v1/buckets/photos/objects';
		const streamed = await call('GET', objects, { token: cs });
		assert.equal(streamed.status, 200, streamed.json?.code);
		assert.deepEqual(streamed.json.data, [
			{ key: 'été.jpg', size_bytes: 4096, last_modified_at: '2025-11-23T00:00:00Z' }
		]);
		assert.deepEqual(streamed.json.prefixes, []);
		assert.equal(streamed.json.next_cursor, null);

		const busy = await call('GET', `${objects}?prefix=busy`, { token: cs });
		assert.equal(busy.status, 503, busy.json?.code);
		assert.equal(busy.json.code, 'service_unavailable');
		assert.equal(busy.headers.get('retry-after'), '11');
		for (const access of ['read', 'read_write']) {
			const key = await call('POST', '/v1/keys', {
				token: cs,
				body: { name: `ci-${access}`, grants: [{ bucket: 'photos', access }] }
			});
			assert.equal(key.status, 201, `${access}: ${key.json?.code}`);
			assert.ok(
				typeof key.json.secret_access_key === 'string',
				'creation returns a fixture credential'
			);
			const keyPath = `/v1/keys/${key.json.id}`;
			const revoke = await call('DELETE', keyPath, { token: cs });
			assert.equal(revoke.status, 204, revoke.json?.code);
			assert.equal(revoke.headers.has('Content-Type'), false);
		}
		const keysAfterRevoke = await call('GET', '/v1/keys', { token: cs });
		assert.equal(keysAfterRevoke.status, 200, keysAfterRevoke.json?.code);
		assert.deepEqual(
			keysAfterRevoke.json.data.map((k) => k.id),
			[]
		);
		const usage = await call('GET', '/v1/usage', { token: cs });
		assert.equal(usage.status, 200, usage.json?.code);
		assert.equal(usage.json.storage_limit_bytes, 10737418240);
		assert.equal(usage.json.storage_remaining_bytes, 10737418240 - 4096);
		assert.equal(usage.json.downloads.used_bytes, 2048);
		assert.equal(usage.json.downloads.period_start, '2025-11-01T00:00:00Z');
		assert.equal(usage.json.downloads.measured, true);
		assert.deepEqual(usage.json.open_uploads, { count: 0, limit: 0, measured: false });

		const days = await call('GET', '/v1/usage/days?after=2025-11-21&limit=10', {
			token: cs
		});
		assert.equal(days.status, 200, days.json?.code);
		assert.deepEqual(days.json.data, [
			{
				day: '2025-11-22',
				status: 'final',
				peak_stored_bytes: 0,
				uploaded_bytes: 0,
				downloaded_bytes: 2048,
				requests_approx: 3
			}
		]);

		const events = await call('GET', '/v1/events', { token: cs });
		assert.equal(events.status, 503, events.json?.code);
		assert.equal(events.json.code, 'service_unavailable');
		const tok = await call('POST', '/v1/tokens', {
			token: cs,
			body: { name: 'ci', scopes: ['buckets:read', 'tokens:write'], expires_in_days: 30 }
		});
		assert.equal(tok.status, 201, tok.json?.code);
		const bearer = tok.json.token;
		assert.ok(
			typeof bearer === 'string' && /^kofra_tok_/.test(bearer),
			'the token has the kofra_tok_ prefix'
		);
		const pub = await call('GET', '/public/v1/buckets', { token: bearer });
		assert.equal(pub.status, 200);
		const write = await call('POST', '/public/v1/buckets', { token: bearer, body: { name: 'x' } });
		assert.equal(write.status, 403);
		const list = await call('GET', '/v1/tokens', { token: cs });
		assert.equal(list.json.data.length, 1);
		const verify = (token) => call('GET', '/public/v1/tokens/verify', { token });
		const verified = await verify(bearer);
		assert.equal(verified.status, 200);
		assert.deepEqual(verified.json.scopes, ['buckets:read', 'tokens:read', 'tokens:write']);
		const roll = await call('POST', `/public/v1/tokens/${tok.json.id}/roll`, { token: bearer });
		assert.equal(roll.status, 201, roll.json?.code);
		assert.ok(roll.json.id !== tok.json.id, 'rolling issues a new ID');
		assert.equal((await verify(bearer)).status, 401);
		assert.equal((await verify(roll.json.token)).status, 200);
		const revoke = await call('DELETE', `/public/v1/tokens/${roll.json.id}`, {
			token: roll.json.token
		});
		assert.equal(revoke.status, 204, revoke.json?.code);
		assert.equal((await verify(roll.json.token)).status, 401);
		const audit = await call('GET', '/v1/audit', { token: cs });
		assert.equal(audit.status, 200);
		assert.ok(
			audit.json.data.some((r) => r.operation === 'tokens.create' && r.outcome === 'succeeded')
		);
		const key = { 'Idempotency-Key': 'retry-1' };
		const first = await fetch(`${BASE}/v1/tokens`, {
			method: 'POST',
			headers: { Authorization: `Bearer ${cs}`, 'Content-Type': 'application/json', ...key },
			body: JSON.stringify({ name: 'retry', scopes: ['buckets:read'] })
		});
		const second = await fetch(`${BASE}/v1/tokens`, {
			method: 'POST',
			headers: { Authorization: `Bearer ${cs}`, 'Content-Type': 'application/json', ...key },
			body: JSON.stringify({ name: 'retry', scopes: ['buckets:read'] })
		});
		const [a, b] = await Promise.all(
			[first, second].map(async (r) => JSON.parse(await neutralText(r, '/v1/tokens')))
		);
		assert.equal(first.status, 201, a.code);
		assert.equal(second.status, 201, b.code);
		assert.ok(a.id === b.id, 'the replay answers the same token');
		assert.ok(b.token === null, 'the replay carries no secret');
	});

	await t.test('two-step verification with an authenticator app', async () => {
		const begin = await call('POST', '/account/v1/totp/begin', { session });
		assert.equal(begin.status, 200);
		secret = begin.json.secret;
		stepAtConfirm = Math.floor(Date.now() / 30_000);
		const confirm = await call('POST', '/account/v1/totp/confirm', {
			session,
			body: { code: totp(secret, stepAtConfirm), password: PW }
		});
		assert.equal(confirm.status, 200, confirm.json?.code);
		codes = confirm.json.recovery_codes;
		assert.equal(codes.length, 10);
		await assertNoticed(email, 'an authenticator app was turned on for your account on 20');
		me = (await call('POST', '/account/v1/session/resolve', { session })).json;
		assert.equal(me.session.level, 2);
		assert.equal(me.user.totp, true);
	});

	await t.test('sign-in now takes a second step; a code works once', async () => {
		const r = await call('POST', '/account/v1/login/password', { body: { email, password: PW } });
		assert.equal(r.json.state, 'second_step');
		const second = r.json.session.token;
		const limited = await call('POST', '/account/v1/session/resolve', { session: second });
		assert.equal(limited.json.needs, 'second_step');
		assert.deepEqual(limited.json.workspaces, []);
		const replay = await call('POST', '/account/v1/login/totp', {
			session: second,
			body: { code: totp(secret, stepAtConfirm) }
		});
		assert.equal(replay.status, 401);
		const ok = await call('POST', '/account/v1/login/totp', {
			session: second,
			body: { code: totp(secret, stepAtConfirm + 1) }
		});
		assert.equal(ok.status, 200, ok.json?.code);
		assert.equal(ok.json.state, 'signed_in');
	});

	await t.test('a recovery code completes the second step once', async () => {
		const r = await call('POST', '/account/v1/login/password', { body: { email, password: PW } });
		const second = r.json.session.token;
		const ok = await call('POST', '/account/v1/login/recovery', {
			session: second,
			body: { code: codes[0] }
		});
		assert.equal(ok.status, 200);
		await assertNoticed(email, 'UTC. You had 9 left.');
		const r2 = await call('POST', '/account/v1/login/password', { body: { email, password: PW } });
		const reuse = await call('POST', '/account/v1/login/recovery', {
			session: r2.json.session.token,
			body: { code: codes[0] }
		});
		assert.equal(reuse.status, 401);
		session = ok.json.session.token;
		const log = await call('GET', '/account/v1/security-log', { session });
		assert.ok(log.json.data.some((e) => e.kind === 'recovery_code_used'));
		const sessions = await call('GET', '/account/v1/sessions', { session });
		assert.ok(sessions.json.data.length >= 1);
	});

	await t.test('new recovery codes replace the old ones', async () => {
		const r = await call('POST', '/account/v1/recovery-codes', { session });
		assert.equal(r.status, 200, r.json?.code);
		assert.equal(r.json.recovery_codes.length, 10);
		await assertNoticed(email, 'New recovery codes were created for your account on 20');
	});

	await t.test('signing out ends the session', async () => {
		assert.equal((await call('POST', '/account/v1/logout', { session })).status, 204);
		const gone = await call('POST', '/account/v1/session/resolve', { session });
		assert.equal(gone.status, 401);
		assert.equal(gone.json.code, 'session_invalid');
	});
});

test(
	'test cleanup requires bearer authentication and exact targets',
	{ skip: !!EXTERNAL },
	async () => {
		const unauth = await fetch(`${BASE}/__test/cleanup`, {
			method: 'POST',
			headers: { 'Content-Type': 'application/json' },
			body: JSON.stringify({ emails: [], user_ids: [], workspace_ids: [], invite_ids: [] })
		});
		assert.equal(unauth.status, 401);

		const wrong = await fetch(`${BASE}/__test/cleanup`, {
			method: 'POST',
			headers: {
				'Content-Type': 'application/json',
				Authorization: 'Bearer wrong-cleanup-token'
			},
			body: JSON.stringify({ emails: [], user_ids: [], workspace_ids: [], invite_ids: [] })
		});
		assert.equal(wrong.status, 401);

		const at = (local, domain) => `${local}${'@'}${domain}`;
		for (const invalid of [
			{ run: RUN },
			{ emails: [at(`%+${RUN}`, 'example.com')], user_ids: [], workspace_ids: [], invite_ids: [] },
			{ emails: [at('a', 'b')], user_ids: [], workspace_ids: [], invite_ids: [] },
			{ emails: [at('a..b', 'example.com')], user_ids: [], workspace_ids: [], invite_ids: [] },
			{ emails: [at('a', '-example.com')], user_ids: [], workspace_ids: [], invite_ids: [] },
			{ emails: [at('.a', 'example.com')], user_ids: [], workspace_ids: [], invite_ids: [] },
			{ emails: [at('a', '1.2.3.4')], user_ids: [], workspace_ids: [], invite_ids: [] },
			{ emails: [], user_ids: ['not_a_user'], workspace_ids: [], invite_ids: [] }
		]) {
			const bad = await fetch(`${BASE}/__test/cleanup`, {
				method: 'POST',
				headers: {
					'Content-Type': 'application/json',
					Authorization: `Bearer ${CLEANUP_TOKEN}`
				},
				body: JSON.stringify(invalid)
			});
			assert.equal(bad.status, 400, JSON.stringify(invalid));
		}

		const keptEmail = `kept+${RUN}${'@'}example.com`;
		const targetEmail = `target+${RUN}${'@'}example.com`;
		const kept = await (
			await fetch(`${BASE}/__test/invite`, {
				method: 'POST',
				body: JSON.stringify({ email: keptEmail })
			})
		).json();
		const target = await (
			await fetch(`${BASE}/__test/invite`, {
				method: 'POST',
				body: JSON.stringify({ email: targetEmail })
			})
		).json();
		recordedCleanup.emails.add(keptEmail);
		recordedCleanup.inviteIds.add(kept.id);

		const del = await fetch(`${BASE}/__test/cleanup`, {
			method: 'POST',
			headers: {
				'Content-Type': 'application/json',
				Authorization: `Bearer ${CLEANUP_TOKEN}`
			},
			body: JSON.stringify({
				emails: [targetEmail],
				user_ids: [],
				workspace_ids: [],
				invite_ids: [target.id]
			})
		});
		assert.equal(del.status, 204);

		const targetSignup = await call('POST', '/account/v1/signup', {
			body: { invite: target.token, email: targetEmail, name: 'Target', password: PW }
		});
		assert.equal(targetSignup.status, 403, 'exact target invite was deleted');
		const keptSignup = await call('POST', '/account/v1/signup', {
			body: { invite: kept.token, email: keptEmail, name: 'Kept', password: PW }
		});
		assert.equal(keptSignup.status, 202, 'unlisted neighbor sharing the same run suffix survives');
	}
);

externalMode({
	skip: !!EXTERNAL,
	worker: BASE,
	api: STAGING_API,
	assertionKey: keys.ASSERTION_KEY,
	operatorToken: OPERATOR_TOKEN,
	cleanupToken: CLEANUP_TOKEN
});
