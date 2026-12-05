// Synthetic onboarding probe: how long a new customer takes from opening an invite link to their
// first signed API response byte, through the real console and API. Each sample is a release smoke
// fixture (operator invite, synthetic address, no mail, zero storage quota), erased afterwards.
//
//   node tools/release/onboard-probe.mjs --run      # ONBOARD_PROBE_SAMPLES samples (default 5)
//   node tools/release/onboard-probe.mjs --erase    # erases this run's fixtures (and a recovered run's)
//
// Settings are the release fixture smoke's (PUBLIC_API_HOST, CONSOLE_ORIGIN, the Access client and
// CONSOLE_SMOKE_OPERATOR_TOKEN, GITHUB_RUN_ID/ATTEMPT). ONBOARD_PROBE_BUDGET_MS (default 60000)
// fails the run when the p95 of the total is above it or the run is incomplete. The report contains
// timings, sample counts and fixed milestone names.
import { createHash, randomBytes } from 'node:crypto';
import { appendFile } from 'node:fs/promises';
import { setTimeout as delay } from 'node:timers/promises';
import { pathToFileURL } from 'node:url';
import {
	ErasureIncomplete,
	FixtureSmokeError,
	assert,
	config,
	consoleClient,
	eraseFixture,
	expect,
	formToken,
	operator,
	redirectTo,
	request,
	signUpWithInvite,
	withRequestSignal
} from './fixture-smoke.mjs';

const MAX_SAMPLES = 8; // the API allows 10 sign-ups per client address an hour
const JOURNEY_TIMEOUT_MS = 180_000;
const INLINE_ERASE_TIMEOUT_MS = 5 * 60_000;
// Leave time in the job for the last journey and its erase drain. Cleanup also has its own job.
const START_BUDGET_MS = 10 * 60_000;
const ERASE_ATTEMPTS = 3;
const releaseRun = /^[1-9][0-9]{0,18}:[1-9][0-9]{0,5}$/;
const STEPS = [
	['signed_up', 'Sign up'],
	['signed_in', 'Sign in'],
	['workspace_ready', 'Create and wait for workspace'],
	['token_created', 'Create API token'],
	['first_api_call', 'Request bucket list through response headers'],
	['first_api_byte', 'Read first bucket-list response byte']
];

/**
 * The synthetic address of sample `i` of probe run `run`. It depends on nothing secret, so a later
 * run can derive it again after the operator token rotates. Knowing it grants nothing: sign-up in
 * the fixture domain needs an operator smoke invite, and erase needs the operator token.
 */
export function probeAddress(run, i) {
	assert(releaseRun.test(run) && Number.isSafeInteger(i) && i >= 0, 'Invalid probe sample');
	const suffix = createHash('sha256').update(`onboard-probe:v1:${run}:${i}`).digest('hex');
	return `probe-${suffix.slice(0, 24)}@fixtures.kofra.invalid`;
}

/**
 * Erases every address, retrying each a few times and going on past failures; throws once at the
 * end if any address could not be erased.
 */
export async function eraseAll(settings, addresses, fetch, { pause = delay, signal } = {}) {
	let failed = 0;
	for (const email of addresses) {
		for (let attempt = 1; ; attempt++) {
			try {
				await eraseFixture(settings, email, fetch, signal);
				break;
			} catch (error) {
				signal?.throwIfAborted();
				// An erase the API answered as incomplete is final for this address; anything else
				// (an outage, a busy drain) is tried again.
				if (error instanceof ErasureIncomplete || attempt >= ERASE_ATTEMPTS) {
					failed++;
					break;
				}
				await pause(2_000 * attempt, undefined, { signal });
			}
		}
	}
	assert(failed === 0, `${failed} probe fixture(s) could not be erased; rerun with recover`);
}

/** Nearest-rank percentile of `values` (milliseconds). */
export function percentile(values, p) {
	assert(values.length > 0, 'No samples');
	const sorted = [...values].sort((a, b) => a - b);
	return sorted[Math.min(sorted.length, Math.max(1, Math.ceil((p / 100) * sorted.length))) - 1];
}

function samples(env) {
	const n = Number(env.ONBOARD_PROBE_SAMPLES || 5);
	assert(Number.isSafeInteger(n) && n >= 1 && n <= MAX_SAMPLES, 'Invalid ONBOARD_PROBE_SAMPLES');
	return n;
}

function budget(env) {
	const ms = Number(env.ONBOARD_PROBE_BUDGET_MS || 60_000);
	assert(Number.isSafeInteger(ms) && ms > 0, 'Invalid ONBOARD_PROBE_BUDGET_MS');
	return ms;
}

/** Waits until Overview shows the workspace instead of the setting-up notice. */
async function workspaceReady(client, signal) {
	for (;;) {
		const page = await client('/');
		if (page.status === 200 && !/workspace is being set up/i.test(await page.text())) return;
		assert(page.status === 200, `Overview returned HTTP ${page.status} while setting up`);
		await delay(500, undefined, { signal });
	}
}

/** Creates a read-only API token and reads the first body byte of a signed request. */
async function firstApiCall(client, settings, password, fetch, mark) {
	const tokenForm = '/tokens/new';
	if ((await client(tokenForm)).status === 303) {
		const confirm = '/confirm-identity?next=%2Ftokens%2Fnew';
		const _csrf = await formToken(client, confirm, 'Confirm identity form');
		redirectTo(
			await client(confirm, { _csrf, password }),
			settings.origin,
			tokenForm,
			'Confirm identity'
		);
	}
	const _csrf = await formToken(client, tokenForm, 'API token form');
	const result = expect(
		await client(tokenForm, {
			_csrf,
			name: 'Onboarding probe',
			scopes: ['buckets:read'],
			expiry: '30'
		}),
		200,
		'Create API token'
	);
	const token = /<code\b[^>]*\bid="api-token"[^>]*>([A-Za-z0-9_.-]{24,256})<\/code>/.exec(
		await result.text()
	)?.[1];
	assert(token, 'The console did not reveal the API token');
	mark('token_created');
	const response = expect(
		await request(settings.api, fetch, '/v1/buckets?limit=1', { authorization: `Bearer ${token}` }),
		200,
		'First signed API request'
	);
	mark('first_api_call');
	for await (const chunk of response.body ?? []) {
		if (chunk.byteLength > 0) {
			mark('first_api_byte');
			return;
		}
	}
	assert(false, 'First signed API response had no body bytes');
}

/** One sample: milliseconds from opening the invite link to the end of each step. */
async function sample(env, settings, email, fetch, signal, completed) {
	const password = `A9!${randomBytes(30).toString('base64url')}`;
	const minted = expect(
		await operator(settings, fetch, '/operator/v1/invites', {
			email,
			smoke: true,
			ttl_minutes: 10
		}),
		201,
		'Mint probe invite'
	);
	const url = new URL((await minted.json()).url);
	assert(
		url.origin === settings.origin && url.pathname === '/signup',
		'The probe invite did not match the console'
	);
	const client = consoleClient(settings, env, fetch);
	const signup = url.pathname + url.search;
	const at = {};
	const opened = performance.now();
	completed('invite_minted');
	const mark = (step) => {
		at[step] = Math.round(performance.now() - opened);
		completed(step);
	};
	const page = expect(await client(signup), 200, 'Sign-up form');
	const legalVersion =
		/name="legal_version"\s+value="(\d{4}-\d{2}-\d{2})"/.exec(await page.text())?.[1] ?? '';
	await signUpWithInvite(
		client,
		settings,
		signup,
		{ email, password, name: 'Onboarding probe', legal_version: legalVersion },
		mark
	);
	await workspaceReady(client, signal);
	mark('workspace_ready');
	await firstApiCall(client, settings, password, fetch, mark);
	return at;
}

function timingStats(values) {
	return { p50: percentile(values, 50), p95: percentile(values, 95), max: Math.max(...values) };
}

/** Reports cumulative milestones and phase durations, each measured per sample. */
export function report(results, budgetMs) {
	const rows = STEPS.map(([step]) => ({ step, ...timingStats(results.map((r) => r[step])) }));
	const phases = STEPS.map(([step, phase], index) => {
		const previous = STEPS[index - 1]?.[0];
		const durations = results.map((r) => r[step] - (previous ? r[previous] : 0));
		return { phase, ...timingStats(durations) };
	});
	const total = rows.at(-1);
	return {
		samples: results.length,
		rows,
		phases,
		p95_ms: total.p95,
		budget_ms: budgetMs,
		ok: total.p95 <= budgetMs
	};
}

function markdown(r, target) {
	const s = (ms) => (ms / 1000).toFixed(1);
	const lines = [
		`### Onboarding probe (${target}): invite link to first signed API response byte`,
		'',
		`${r.samples} of ${r.requested_samples} requested samples completed and erased.`,
		''
	];
	if (r.stopped?.reason === 'start_budget') {
		lines.push('The time limit for starting another sample elapsed.', '');
	} else if (r.stopped) {
		const { sample, reason, last_completed: lastCompleted } = r.stopped;
		lines.push(
			`Sample ${sample} stopped during ${reason}. Last completed milestone was ${lastCompleted}.`,
			''
		);
		if (r.stopped.cleanup_failed)
			lines.push('Immediate fixture erasure failed. Check the separate erase job.', '');
	}
	if (r.samples === 0) return [...lines, 'No timing results.', ''].join('\n');
	return [
		...lines,
		r.stopped
			? `Completed samples reached p95 ${s(r.p95_ms)} s.`
			: `p95 ${s(r.p95_ms)} s, budget ${s(r.budget_ms)} s: ${r.ok ? 'within' : 'OVER'}.`,
		'',
		'| Step (from opening the invite link) | p50 s | p95 s | max s |',
		'| --- | ---: | ---: | ---: |',
		...r.rows.map((row) => `| ${row.step} | ${s(row.p50)} | ${s(row.p95)} | ${s(row.max)} |`),
		'',
		'| Phase | p50 ms | p95 ms | max ms |',
		'| --- | ---: | ---: | ---: |',
		...r.phases.map((row) => `| ${row.phase} | ${row.p50} | ${row.p95} | ${row.max} |`),
		''
	].join('\n');
}

export async function runOnboardProbe(env, mode, fetch = globalThis.fetch) {
	const settings = config(env);
	if (mode === '--erase') {
		// This run's fixtures are always erased, even when the recovery input is wrong.
		const previous = env.ONBOARD_PROBE_RECOVER_RUN;
		const recover = previous && releaseRun.test(previous) && previous !== settings.run;
		// This attempt and the requested run first, then every earlier attempt of this run: a
		// re-run of failed jobs has a new attempt number.
		const [id, attempt] = settings.run.split(':');
		const runs = [settings.run, ...(recover ? [previous] : [])];
		for (let a = Number(attempt) - 1; a >= 1; a--) runs.push(`${id}:${a}`);
		const addresses = [];
		for (const run of runs)
			for (let i = 0; i < MAX_SAMPLES; i++) addresses.push(probeAddress(run, i));
		await eraseAll(settings, addresses, fetch);
		assert(!previous || recover, 'Invalid earlier probe run: nothing recovered');
		return;
	}
	assert(mode === '--run', 'Invalid probe mode');
	const previous = env.ONBOARD_PROBE_RECOVER_RUN;
	assert(
		!previous || (releaseRun.test(previous) && previous !== settings.run),
		'Invalid earlier probe run'
	);
	const n = samples(env);
	const budgetMs = budget(env);
	const started = Date.now();
	assert(
		env.CONSOLE_SMOKE_ACCESS_ID && env.CONSOLE_SMOKE_ACCESS_SECRET,
		'Missing console Access token'
	);
	const results = [];
	let stopped = { reason: 'start_budget' };
	let r;
	let summaryError;
	try {
		for (let i = 0; i < n && Date.now() - started < START_BUDGET_MS; i++) {
			stopped = { reason: 'journey', sample: i + 1, last_completed: 'none' };
			const email = probeAddress(settings.run, i);
			const deadline = AbortSignal.timeout(JOURNEY_TIMEOUT_MS);
			const journeyFetch = withRequestSignal(fetch, deadline);
			let at;
			try {
				at = await sample(env, settings, email, journeyFetch, deadline, (step) => {
					stopped.last_completed = step;
				});
				console.log(JSON.stringify({ sample: i, ...at }));
				stopped.reason = 'cleanup';
			} catch (error) {
				if (deadline.aborted)
					throw new FixtureSmokeError('The onboarding journey exceeded its three-minute deadline');
				throw error;
			} finally {
				// Erase even when a request failed after reaching the server. Use fresh request signals.
				const eraseDeadline = AbortSignal.timeout(INLINE_ERASE_TIMEOUT_MS);
				await eraseAll(settings, [email], fetch, { signal: eraseDeadline }).catch((error) => {
					stopped.cleanup_failed = true;
					if (at) {
						if (eraseDeadline.aborted)
							throw new FixtureSmokeError(
								'Immediate fixture erasure exceeded its five-minute deadline'
							);
						throw error;
					}
					console.error('Immediate onboarding probe fixture erasure failed');
				});
			}
			results.push(at);
			stopped = { reason: 'start_budget' };
		}
	} finally {
		const timing = results.length
			? report(results, budgetMs)
			: { samples: 0, p95_ms: null, budget_ms: budgetMs };
		const complete = results.length === n;
		r = {
			...timing,
			requested_samples: n,
			stopped: complete ? null : stopped,
			ok: complete && timing.ok
		};
		console.log(JSON.stringify({ report: r }));
		if (env.GITHUB_STEP_SUMMARY) {
			try {
				await appendFile(env.GITHUB_STEP_SUMMARY, markdown(r, new URL(settings.api).hostname));
			} catch (error) {
				summaryError = error;
				if (!r.ok) console.error('Onboarding probe summary could not be written');
			}
		}
	}
	assert(results.length === n, `Onboarding probe completed ${results.length} of ${n} samples`);
	assert(r.ok, `Onboarding p95 ${r.p95_ms} ms is over the ${r.budget_ms} ms budget`);
	if (summaryError) throw summaryError;
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
	try {
		await runOnboardProbe(process.env, process.argv[2]);
	} catch (error) {
		// Native network and parser errors can quote URLs, response data or headers.
		console.error(error instanceof FixtureSmokeError ? error.message : 'Onboarding probe failed');
		process.exitCode = 1;
	}
}
