import { createHash, createHmac, randomBytes } from 'node:crypto';
import { readFile } from 'node:fs/promises';
import { setTimeout as delay } from 'node:timers/promises';
import { pathToFileURL } from 'node:url';
import { checkSignedInUsage } from './usage-smoke.mjs';

const apiOrigins = new Set(['https://api.kofra.app', 'https://api-staging.kofra.app']);
const productionConsole = 'https://console.kofra.app';
const releaseRun = /^[1-9][0-9]{0,18}:[1-9][0-9]{0,5}$/;
const pathId = '[0-9abcdefghjkmnpqrstvwxyz]{26}';
const bearer = /^[A-Za-z0-9_.-]{24,256}$/;
const browserSession = '__Host-kofra_session';

export class FixtureSmokeError extends Error {}

export class ErasureIncomplete extends FixtureSmokeError {}

export function assert(condition, message) {
	if (!condition) throw new FixtureSmokeError(message);
}

export function expect(response, status, step) {
	assert(
		response.status === status,
		`${step} returned HTTP ${response.status}, expected ${status}`
	);
	return response;
}

/** This attempt, then the earlier ones: a re-run must also erase what they left. */
export function runAttempts(run) {
	const [id, attempt] = run.split(':');
	return Array.from({ length: Number(attempt) }, (_, i) => `${id}:${attempt - i}`);
}

export function config(env) {
	const api = `https://${env.PUBLIC_API_HOST}`;
	const origin = env.CONSOLE_ORIGIN?.replace(/\/$/, '');
	const token = env.CONSOLE_SMOKE_OPERATOR_TOKEN;
	const run = `${env.GITHUB_RUN_ID}:${env.GITHUB_RUN_ATTEMPT}`;
	assert(apiOrigins.has(api), 'Invalid release API origin');
	const consoleUrl = URL.parse(origin ?? '');
	assert(
		consoleUrl?.origin === origin &&
			consoleUrl.protocol === 'https:' &&
			consoleUrl.hostname.endsWith('.kofra.app') &&
			!consoleUrl.port &&
			origin !== api,
		'Invalid release console origin'
	);
	assert(
		(api === 'https://api.kofra.app') === (origin === productionConsole),
		'The console and API smoke must use the same release environment'
	);
	assert(bearer.test(token ?? ''), 'The release fixture operator token is missing or invalid');
	assert(releaseRun.test(run), 'The release run identity is missing or invalid');
	return { api, origin, token, runs: runAttempts(run) };
}

function fixtureAddress(token, run) {
	assert(releaseRun.test(run), 'Invalid fixture recovery run');
	const suffix = createHmac('sha256', token).update(`console-smoke:v1:${run}`).digest('hex');
	return `smoke-${suffix.slice(0, 24)}@fixtures.kofra.invalid`;
}

export function request(origin, fetch, path, headers, body) {
	return fetch(new URL(path, origin), {
		method: body ? 'POST' : 'GET',
		headers,
		body,
		redirect: 'manual',
		signal: AbortSignal.timeout(15_000)
	});
}

export function withRequestSignal(fetch, signal) {
	return (input, init) => fetch(input, { ...init, signal: AbortSignal.any([init.signal, signal]) });
}

export function operator(settings, fetch, path, body) {
	return request(
		settings.api,
		fetch,
		path,
		{ authorization: `Bearer ${settings.token}`, 'content-type': 'application/json' },
		JSON.stringify(body)
	);
}

export function consoleClient(settings, env, fetch) {
	const headers = new Headers({
		'CF-Access-Client-Id': env.CONSOLE_SMOKE_ACCESS_ID,
		'CF-Access-Client-Secret': env.CONSOLE_SMOKE_ACCESS_SECRET,
		accept: 'text/html',
		origin: settings.origin
	});
	return async (path, form) => {
		const response = await request(
			settings.origin,
			fetch,
			path,
			new Headers(headers),
			form &&
				new URLSearchParams(
					Object.entries(form).flatMap(([key, value]) =>
						Array.isArray(value) ? value.map((item) => [key, item]) : [[key, value]]
					)
				)
		);
		for (const cookie of response.headers.getSetCookie()) {
			const first = cookie.split(';', 1)[0];
			if (first.startsWith(`${browserSession}=`)) headers.set('cookie', first);
		}
		return response;
	};
}

export async function formToken(client, path, step) {
	const response = expect(await client(path), 200, step);
	const csrf = /name="_csrf"\s+value="([A-Za-z0-9_-]+)"/.exec(await response.text())?.[1];
	assert(csrf, 'The fixture console form is missing a CSRF token');
	return csrf;
}

export function redirectTo(response, origin, path, step) {
	expect(response, 303, step);
	const location = response.headers.get('location');
	const target = location && new URL(location, origin);
	assert(target?.origin === origin && target.pathname === path, `${step} redirected unexpectedly`);
	return target;
}

export async function signUpWithInvite(client, settings, signup, form, mark = () => {}) {
	const answer = await client(signup, form);
	expect(answer, 303, 'Fixture sign-up');
	const landed = new URL(answer.headers.get('location') ?? '', settings.origin);
	assert(
		landed.origin === settings.origin && ['/verify', '/', '/start'].includes(landed.pathname),
		'Fixture sign-up redirected unexpectedly'
	);
	mark('signed_up');
	if (landed.pathname === '/verify')
		redirectTo(
			await client('/sign-in?next=%2Fwelcome', { email: form.email, password: form.password }),
			settings.origin,
			'/welcome',
			'Fixture sign-in'
		);
	mark('signed_in');
	if (landed.pathname === '/start') return;
	const _csrf = await formToken(client, '/welcome', 'Workspace form');
	redirectTo(
		await client('/welcome', { _csrf, name: form.name }),
		settings.origin,
		'/welcome',
		'Create fixture workspace'
	);
}

async function canary(client, settings, password, fetch) {
	const tokenForm = '/tokens/new';
	if ((await client(tokenForm)).status === 303) {
		const confirm = '/confirm-identity?next=%2Ftokens%2Fnew';
		const _csrf = await formToken(client, confirm, 'Confirm identity form');
		redirectTo(
			await client(confirm, { _csrf, password }),
			settings.origin,
			tokenForm,
			'Confirm fixture identity'
		);
	}
	const _csrf = await formToken(client, tokenForm, 'API token form');
	const result = expect(
		await client(tokenForm, {
			_csrf,
			name: 'Release smoke',
			scopes: ['buckets:read', 'usage:read'],
			expiry: '30'
		}),
		200,
		'Create scoped API token'
	);
	const token = /<code\b[^>]*\bid="api-token"[^>]*>([A-Za-z0-9_.-]{24,256})<\/code>/.exec(
		await result.text()
	)?.[1];
	assert(token, 'The console did not reveal the API token');
	const signed = (path) => request(settings.api, fetch, path, { authorization: `Bearer ${token}` });
	const verify = expect(await signed('/v1/tokens/verify'), 200, 'Verify scoped API token');
	const claims = await verify.json();
	assert(
		new RegExp(`^tok_${pathId}$`).test(claims.id) &&
			Array.isArray(claims.scopes) &&
			claims.scopes.length === 2 &&
			claims.scopes.includes('buckets:read') &&
			claims.scopes.includes('usage:read'),
		'The API token did not have the expected scope'
	);
	const revoke = `/tokens/${claims.id}/revoke`;
	try {
		const bucketList = expect(await signed('/v1/buckets?limit=1'), 200, 'Signed bucket read');
		const buckets = await bucketList.json();
		assert(
			Array.isArray(buckets.data) && buckets.data.length === 0,
			'Fixture buckets were not empty'
		);
		const usage = expect(await signed('/v1/usage'), 200, 'Signed usage read');
		const totals = await usage.json();
		assert(
			totals.stored_bytes === 0 && totals.object_count === 0,
			'The fixture reported nonzero stored usage'
		);
		const daily = expect(await signed('/v1/usage/days'), 200, 'Signed daily usage read');
		const { data: days } = await daily.json();
		const flags = ['peak_stored_bytes_measured', 'uploaded_bytes_measured'];
		assert(
			Array.isArray(days) &&
				days.length > 0 &&
				days.every((day) => flags.every((flag) => typeof day?.[flag] === 'boolean')),
			'A usage day did not say whether its storage and uploads were measured'
		);
		const [stored, uploaded] = flags.map((flag) => days.filter((day) => day[flag]).length);
		const final = days.filter(({ status }) => status === 'final').length;
		console.log(
			`Daily usage checked: ${days.length} days, ${final} final; storage measured on ${stored}, uploads on ${uploaded}.`
		);
		expect(await signed('/v1/keys'), 403, 'Out-of-scope API request');
	} finally {
		const _csrf = await formToken(client, revoke, 'Revoke scoped API token form');
		redirectTo(
			await client(revoke, { _csrf }),
			settings.origin,
			'/tokens',
			'Revoke scoped API token'
		);
	}
	expect(await signed('/v1/buckets?limit=1'), 401, 'Revoked API token');
	console.log('Scoped API token checked: signed storage read 200, out of scope 403, revoked 401.');
}

async function smoke(env, settings, pages, fetch) {
	const email = fixtureAddress(settings.token, settings.runs[0]);
	const password = `A9!${randomBytes(30).toString('base64url')}`;
	const minted = expect(
		await operator(settings, fetch, '/operator/v1/invites', {
			email,
			smoke: true,
			ttl_minutes: 10
		}),
		201,
		'Mint fixture invite'
	);
	const invite = await minted.json();
	const url = new URL(invite.url);
	assert(
		invite.email === email &&
			invite.smoke === true &&
			url.origin === settings.origin &&
			url.pathname === '/signup' &&
			/^\?invite=[A-Za-z0-9_-]{43}$/.test(url.search),
		'The fixture invite did not match the release console'
	);
	const client = consoleClient(settings, env, fetch);
	const signup = url.pathname + url.search;
	const signupPage = expect(await client(signup), 200, 'Fixture sign-up form');
	const legalVersion =
		/name="legal_version"\s+value="(\d{4}-\d{2}-\d{2})"/.exec(await signupPage.text())?.[1] ?? '';
	await signUpWithInvite(client, settings, signup, {
		email,
		password,
		name: 'Release smoke',
		legal_version: legalVersion
	});
	const rendered = await checkSignedInUsage(
		{ ...env, CONSOLE_SMOKE_EMAIL: email, CONSOLE_SMOKE_PASSWORD: password },
		fetch,
		pages
	);
	console.log(`Signed-in pages rendered with HTTP 200: ${rendered.join(', ')}.`);
	await canary(client, settings, password, fetch);
}

async function erase(settings, run, fetch) {
	await eraseFixture(settings, fixtureAddress(settings.token, run), fetch);
}

export async function eraseFixture(settings, email, fetch, signal) {
	const eraseFetch = signal ? withRequestSignal(fetch, signal) : fetch;
	for (let attempt = 0; attempt < 8; attempt++) {
		const response = await operator(settings, eraseFetch, '/operator/v1/fixtures/erase', { email });
		const body = await response.json();
		if (
			body?.error === 'fixture_erase_incomplete' ||
			body?.error === 'fixture_erased_recount_unavailable'
		)
			throw new ErasureIncomplete(`Fixture erase answered ${body.error}`);
		if (response.status === 404 && body.error === 'fixture_not_found') return;
		if (response.status === 202) {
			assert(
				Number.isSafeInteger(body.retry_after) && body.retry_after >= 0 && body.retry_after <= 120,
				'The erase drain returned an invalid retry interval'
			);
			await delay(body.retry_after * 1000 + 500, undefined, { signal });
			continue;
		}
		expect(response, 200, 'Erase smoke fixture');
		const { tables, storage } = body;
		if (!(
			body.complete === true &&
			Array.isArray(tables) &&
			tables.length > 0 &&
			tables.every(
				({ table, before, after }) =>
					/^[a-z_]+$/.test(table) && Number.isSafeInteger(before) && before >= 0 && after === 0
			) &&
			storage?.buckets === 0 &&
			storage?.keys_left === 0 &&
			storage?.tenants_retained === 0 &&
			(storage?.smoke_tenants?.after === 0 ||
				tables.some(({ table, before }) => table === 'api_workspaces' && before === 0) ||
				tables.every(({ table }) => table === 'account_invites'))
		))
			throw new ErasureIncomplete('Fixture erase did not confirm zero account and storage counts');
		for (const table of tables) console.log(`${table.table} ${table.before} -> ${table.after}`);
		if (storage.smoke_tenants) {
			assert(
				Number.isSafeInteger(storage.smoke_tenants.before) && storage.smoke_tenants.before >= 0,
				'Invalid smoke tenant before count'
			);
			console.log(`Smoke tenants ${storage.smoke_tenants.before} -> 0`);
		}
		const readback = await operator(settings, eraseFetch, '/operator/v1/fixtures/erase', { email });
		expect(readback, 404, 'Erased fixture readback');
		assert(
			(await readback.json()).error === 'fixture_not_found',
			'Fixture erase readback was inconclusive'
		);
		return;
	}
	throw new FixtureSmokeError('The fixture erase drain did not complete');
}

export async function runFixtureSmoke(env, mode, fetch = globalThis.fetch) {
	const settings = config(env);
	if (mode === '--erase') {
		let failed;
		for (const run of settings.runs) {
			try {
				await erase(settings, run, fetch);
			} catch (error) {
				failed ??= error;
				console.error(`The erase of run ${run} is not confirmed`);
			}
		}
		if (failed) throw failed;
		return;
	}
	assert(
		env.CONSOLE_SMOKE_ACCESS_ID && env.CONSOLE_SMOKE_ACCESS_SECRET,
		'Missing console Access token'
	);
	const pages = JSON.parse(await readFile(env.CONSOLE_SMOKE_PAGES_FILE, 'utf8'));
	assert(
		Array.isArray(pages) &&
			pages.some(({ path, marker }) => path === '/' && typeof marker === 'string'),
		'The release smoke must check Overview'
	);
	const previous = env.CONSOLE_SMOKE_RECOVER_RUN;
	assert(
		!previous || (releaseRun.test(previous) && previous !== settings.runs[0]),
		'Invalid earlier fixture run'
	);
	if (mode === '--check-config') {
		assert(env.STORAGE_SERVICE, 'The release fixture needs the storage management binding');
		assert(
			createHash('sha256').update(settings.token).digest('hex') === env.OPERATOR_TOKEN_SHA256,
			'The fixture operator token does not match the deployed token hash'
		);
		return;
	}
	assert(mode === '--run', 'Invalid fixture smoke mode');
	if (previous) await erase(settings, previous, fetch);
	await smoke(env, settings, pages, fetch);
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
	try {
		await runFixtureSmoke(process.env, process.argv[2]);
	} catch (error) {
		// Native network and parser errors can quote URLs, response data or headers.
		console.error(
			error instanceof FixtureSmokeError ? error.message : 'Release fixture smoke failed'
		);
		process.exitCode = 1;
	}
}
