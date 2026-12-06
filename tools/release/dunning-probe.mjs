// Staging dunning-notice probe: proves in Stripe test mode that one subscription dunning episode
// yields exactly one actionable payment-failure notice, whatever Stripe retries or replays.
//
//   node tools/release/dunning-probe.mjs --run      # seed, two episodes, wait for the hourly tick
//   node tools/release/dunning-probe.mjs --cleanup  # erase this run's records (and a recovered run's)
//
// Staging only. Stripe objects live on a test clock whose time starts in the past, so every event
// is dated no later than the wall clock whichever time Stripe stamps on it. Records use ids derived
// from the run ID, so a later run can erase them again. Output holds counts, step names and UTC
// times only: no ids, addresses, tokens or response bodies.
import { createHash, createHmac } from 'node:crypto';
import { appendFile, readFile } from 'node:fs/promises';
import { setTimeout as delay } from 'node:timers/promises';
import { pathToFileURL } from 'node:url';
import { approvedCatalog } from './billing.mjs';
import { termPrices } from './pricing.mjs';

export class ProbeError extends Error {}
export function assert(condition, message) {
	if (!condition) throw new ProbeError(message);
}

// Must equal the Worker's Stripe-Version (src/billing/stripe.rs) and the provisioned endpoint.
export const STRIPE_VERSION = '2026-11-18.endive';
export const STAGING_HOST = 'api-staging.kofra.app';
export const NOTICE_SUBJECT = 'Kofra payment failed';
const HOUR_MS = 3_600_000;
const DAY = 86_400;
// The episodes must finish before the next hourly notice run; the run starts after one if needed.
export const EPISODE_BUDGET_MS = 30 * 60_000;
const TICK_GRACE_MS = 45_000;
const TICK_WAIT_MS = 10 * 60_000;
const WEBHOOK_WAIT_MS = 4 * 60_000;
const CLOCK_WAIT_MS = 5 * 60_000;
// Renewal is dated this far before the wall clock, which leaves room for the retry window.
const RENEWAL_LEAD_S = 20 * DAY;
const RETRY_ADVANCE_S = 4 * DAY;
const RETRY_SETTLE_MS = 30_000;
const MIN_EPISODE_ONE_EVENTS = 3;
const MIN_EPISODE_TWO_EVENTS = 2;
const runPattern = /^[1-9][0-9]{0,18}:[1-9][0-9]{0,5}$/;
const crockford = '0123456789abcdefghjkmnpqrstvwxyz';
const objectId = (id, prefix) =>
	typeof id === 'string' && new RegExp(`^${prefix}[A-Za-z0-9_]{1,200}$`).test(id);
const iso = (ms) => new Date(ms).toISOString().replace(/\.\d{3}Z$/, 'Z');

/**
 * The records of probe run `run` ("run-id:attempt"). Nothing here is secret: a later run derives
 * them again to erase an interrupted run. The address is synthetic and outside the fixture domain,
 * so staging keeps the notice in its outbox instead of dropping it.
 */
export function probeIds(run) {
	assert(runPattern.test(run ?? ''), 'Invalid probe run');
	const hash = (label) => createHash('sha256').update(`dunning-probe:v1:${run}:${label}`).digest();
	const base32 = (bytes, n) => [...bytes.subarray(0, n)].map((b) => crockford[b & 31]).join('');
	return {
		run,
		workspace: `ws_${base32(hash('workspace'), 26)}`,
		user: `usr_${base32(hash('user'), 26)}`,
		tenant: `t_${hash('tenant').toString('hex').slice(0, 16)}`,
		email: `dunning-probe-${hash('email').toString('hex').slice(0, 20)}@example.com`,
		clock: `kofra-dunning-probe-${run.replace(':', '-')}`
	};
}

/** The prepaid plan the probe subscribes to, with the snapshot the Worker stores at checkout. */
export function probePlan(env) {
	let catalog;
	try {
		catalog = approvedCatalog(env.KOFRA_BILLING_CATALOG);
	} catch {
		throw new ProbeError('Invalid setting KOFRA_BILLING_CATALOG');
	}
	let prices;
	try {
		prices = JSON.parse(env.STRIPE_PRICE_IDS || '{}');
	} catch {
		throw new ProbeError('Invalid setting STRIPE_PRICE_IDS');
	}
	assert(prices && typeof prices === 'object', 'Invalid setting STRIPE_PRICE_IDS');
	const choices = catalog.PLANS.filter((plan) => plan.capacity_tb !== undefined)
		.flatMap((plan) => plan.terms.map((term) => ({ plan, term })))
		.sort(
			(a, b) =>
				Number(a.plan.FOUNDERS_LIMIT !== undefined) - Number(b.plan.FOUNDERS_LIMIT !== undefined) ||
				Number(a.term.first_term !== undefined) - Number(b.term.first_term !== undefined) ||
				a.term.months - b.term.months
		);
	assert(choices.length > 0, 'The billing catalog has no prepaid plan to probe');
	const { plan, term } = choices[0];
	const setting = `STRIPE_PRICE_${plan.id.toUpperCase()}_${term.months}M`;
	const base = prices[setting] ?? env[setting];
	const overage = prices.STRIPE_PRICE_DOWNLOAD_OVERAGE ?? env.STRIPE_PRICE_DOWNLOAD_OVERAGE;
	assert(objectId(base, 'price_'), `Invalid setting ${setting}`);
	assert(objectId(overage, 'price_'), 'Invalid setting STRIPE_PRICE_DOWNLOAD_OVERAGE');
	assert(base !== overage, 'The plan and overage prices must differ');
	const { renewal, first } = termPrices(plan, term);
	// Field for field the Worker's catalog::Plan (serde names), so Plan::from_row reads it.
	const snapshot = {
		id: `${plan.id}-${term.months}m`,
		label: plan.label,
		setting,
		product: plan.id,
		months: term.months,
		capacity_tb: plan.capacity_tb,
		cents: renewal,
		minimum_monthly_cents: null,
		first_term: term.first_term ? { cents: first, coupon_id: term.first_term.coupon_id } : null,
		founders_cap: plan.FOUNDERS_LIMIT ?? null
	};
	return { snapshot, base, overage, months: term.months };
}

function stripeKey(env) {
	const key = env.STRIPE_PROBE_KEY || env.STRIPE_SECRET_KEY || '';
	assert(/^(sk|rk)_test_[A-Za-z0-9]{10,200}$/.test(key), 'The Stripe key must be a test-mode key');
	return key;
}

/** Settings shared by both modes. Both refuse anything but staging and a test-mode key. */
export function baseSettings(env) {
	assert(env.KOFRA_ENV === 'staging', 'The dunning probe runs only against staging');
	assert(env.PUBLIC_API_HOST === STAGING_HOST, 'PUBLIC_API_HOST must be the staging API host');
	assert(/^[1-9][0-9]{0,18}$/.test(env.GITHUB_RUN_ID ?? ''), 'Invalid GITHUB_RUN_ID');
	assert(/^[1-9][0-9]{0,5}$/.test(env.GITHUB_RUN_ATTEMPT ?? ''), 'Invalid GITHUB_RUN_ATTEMPT');
	const account = env.CLOUDFLARE_ACCOUNT_ID ?? '';
	const database = env.D1_DATABASE_ID ?? '';
	const token = env.CLOUDFLARE_API_TOKEN ?? '';
	assert(/^[a-f0-9]{32}$/.test(account), 'Invalid setting CLOUDFLARE_ACCOUNT_ID');
	assert(
		/^[a-f0-9]{8}(?:-[a-f0-9]{4}){3}-[a-f0-9]{12}$/.test(database),
		'Invalid setting D1_DATABASE_ID'
	);
	assert(/^[\x21-\x7e]{10,}$/.test(token), 'Invalid setting CLOUDFLARE_API_TOKEN');
	const recover = env.DUNNING_PROBE_RECOVER_RUN || '';
	assert(!recover || runPattern.test(recover), 'Invalid recover run (run-id:attempt)');
	return {
		host: env.PUBLIC_API_HOST,
		stripeKey: stripeKey(env),
		cloudflare: { account, database, token },
		run: `${env.GITHUB_RUN_ID}:${env.GITHUB_RUN_ATTEMPT}`,
		recover
	};
}

export function runSettings(env) {
	const base = baseSettings(env);
	assert(env.BILLING_ENABLED === 'true', 'Staging billing is off: enable it before probing');
	const webhookSecret = env.STRIPE_WEBHOOK_SECRET ?? '';
	assert(
		/^whsec_[A-Za-z0-9]{10,100}$/.test(webhookSecret),
		'Invalid setting STRIPE_WEBHOOK_SECRET'
	);
	const allow = (env.MAIL_ALLOW ?? '')
		.split(',')
		.map((entry) => entry.trim().toLowerCase())
		.filter(Boolean);
	return { ...base, webhookSecret, allow, plan: probePlan(env) };
}

/** True when staging would really send mail to `address` instead of keeping it in the outbox. */
export function allowedRecipient(allow, address) {
	const to = address.toLowerCase();
	const domain = `@${to.split('@')[1]}`;
	return allow.some((entry) => entry === to || entry === domain);
}

const retryable = (status) => status === 429 || status >= 500;

/** A Stripe client that names each call by `label` in errors instead of quoting the path. */
export function stripeClient(key, fetch, sleep) {
	return async function stripe(method, path, params, { label, idempotency, allow = [] } = {}) {
		assert(label, 'Unlabelled Stripe call');
		const form = new URLSearchParams(params ?? {});
		const headers = { Authorization: `Bearer ${key}`, 'Stripe-Version': STRIPE_VERSION };
		let url = `https://api.stripe.com/v1${path}`;
		const init = { method, headers, redirect: 'error' };
		if (method === 'POST') {
			headers['Content-Type'] = 'application/x-www-form-urlencoded';
			if (idempotency) headers['Idempotency-Key'] = idempotency;
			init.body = form.toString();
		} else if (form.size) {
			url += `?${form}`;
		}
		for (let attempt = 1; ; attempt++) {
			let response;
			try {
				response = await fetch(url, { ...init, signal: AbortSignal.timeout(30_000) });
			} catch {
				if (attempt < 4 && (method !== 'POST' || idempotency)) {
					await sleep(2_000 * attempt);
					continue;
				}
				throw new ProbeError(`Stripe: ${label} failed (network)`);
			}
			const data = await response.json().catch(() => null);
			if (allow.includes(response.status)) return { status: response.status, data };
			if (response.ok) return data;
			if (retryable(response.status) && attempt < 4 && (method !== 'POST' || idempotency)) {
				await sleep(2_000 * attempt);
				continue;
			}
			const code = /^[a-z_]{1,64}$/.test(data?.error?.code ?? '') ? `, ${data.error.code}` : '';
			if (response.status === 401 || response.status === 403)
				throw new ProbeError(
					`Stripe: ${label} refused (HTTP ${response.status}${code}); the key lacks this access`
				);
			throw new ProbeError(`Stripe: ${label} failed (HTTP ${response.status}${code})`);
		}
	};
}

/** The D1 REST query API. Every probe query is a point or range read on the probe's own keys. */
export function d1Client({ account, database, token }, fetch) {
	return async function d1(sql, params = []) {
		let body;
		try {
			const response = await fetch(
				`https://api.cloudflare.com/client/v4/accounts/${account}/d1/database/${database}/query`,
				{
					method: 'POST',
					headers: { Authorization: `Bearer ${token}`, 'Content-Type': 'application/json' },
					body: JSON.stringify({ sql, params }),
					redirect: 'error',
					signal: AbortSignal.timeout(20_000)
				}
			);
			body = response.ok ? await response.json() : null;
		} catch {
			body = null;
		}
		if (!body?.success || !body.result?.[0]?.success) throw new ProbeError('D1 query failed');
		return body.result[0].results ?? [];
	};
}

async function until(check, { timeout, what, now, sleep, every = 5_000 }) {
	const deadline = now() + timeout;
	for (;;) {
		const value = await check();
		if (value) return value;
		assert(now() < deadline, `Timed out waiting for ${what}`);
		await sleep(every);
	}
}

/** Adds whole calendar months in UTC, as Stripe does for a subscription period. */
export function addMonths(seconds, months) {
	const date = new Date(seconds * 1000);
	date.setUTCMonth(date.getUTCMonth() + months);
	return Math.floor(date.getTime() / 1000);
}

/** Milliseconds from `ms` to the next top of the hour, when the Worker delivers notices. */
export function nextTick(ms) {
	return Math.floor(ms / HOUR_MS) * HOUR_MS + HOUR_MS;
}

const ACCOUNT_SQL = `SELECT status, payment_failed_at, subscription_id FROM billing_accounts
	WHERE workspace_id = ?1`;
const JOBS_SQL = `SELECT due_at, message IS NOT NULL AS actionable, notified_at
	FROM billing_lifecycle_jobs
	WHERE workspace_id = ?1 AND subscription_id = ?2 AND kind = 'payment_failed'
	ORDER BY due_at LIMIT 20`;
const OUTBOX_SQL = `SELECT subject FROM account_mail_outbox WHERE to_addr = ?1 ORDER BY id LIMIT 10`;

function stepLog(log, steps, now) {
	return (step, result, observed) => {
		const row = { at: iso(now()), step, result, observed };
		steps.push(row);
		log(`DUNNING_PROBE_STEP ${JSON.stringify(row)}`);
	};
}

/** The probe: preflight, seed, two dunning episodes, then the hourly notice run. */
export async function runDunningProbe(env, deps = {}) {
	const fetch = deps.fetch ?? globalThis.fetch;
	const now = deps.now ?? Date.now;
	const sleep = deps.sleep ?? ((ms) => delay(ms));
	const log = deps.log ?? console.log;
	const settings = runSettings(env);
	const ids = probeIds(settings.run);
	const stripe = stripeClient(settings.stripeKey, fetch, sleep);
	const d1 = d1Client(settings.cloudflare, fetch);
	const currentSql = await readFile(
		new URL(
			'../../workers/kofra-api/src/billing/payment-failure-notice-current.sql',
			import.meta.url
		),
		'utf8'
	);
	const wait = (check, timeout, what, every) => until(check, { timeout, what, now, sleep, every });
	const steps = [];
	const record = stepLog(log, steps, now);
	const key = (step) => `kofra-dunning-probe-${ids.run}-${step}`;
	const { snapshot, base, overage, months } = settings.plan;
	const webhookUrl = `https://${settings.host}/webhooks/stripe`;

	// Preflight: the gate is open, the Stripe endpoint is live, and nothing would really be mailed.
	assert(
		!allowedRecipient(settings.allow, ids.email),
		'The probe address is in MAIL_ALLOW; staging would send real mail'
	);
	const gate = await fetch(webhookUrl, {
		method: 'POST',
		redirect: 'manual',
		signal: AbortSignal.timeout(15_000)
	});
	const gateCode = (await gate.json().catch(() => null))?.code;
	assert(
		gate.status === 400 && gateCode === 'validation_failed',
		`The staging webhook route answered HTTP ${gate.status}; billing is not on`
	);
	const endpoints = await stripe(
		'GET',
		'/webhook_endpoints',
		{ limit: '100' },
		{
			label: 'list webhook endpoints'
		}
	);
	const endpoint = endpoints?.data?.find((hook) => hook.url === webhookUrl);
	assert(endpoint, 'No Stripe webhook endpoint is registered for the staging host');
	const needed = ['invoice.payment_failed', 'invoice.paid', 'customer.subscription.updated'];
	assert(
		endpoint.status === 'enabled' &&
			endpoint.livemode === false &&
			endpoint.api_version === STRIPE_VERSION &&
			(endpoint.enabled_events?.includes('*') ||
				needed.every((type) => endpoint.enabled_events?.includes(type))),
		'The staging Stripe webhook endpoint is disabled or misconfigured'
	);
	const price = await stripe('GET', `/prices/${base}`, null, { label: 'read plan price' });
	assert(
		price?.active === true &&
			price.livemode === false &&
			price.recurring?.interval === 'year' &&
			price.recurring.interval_count === months / 12 &&
			price.recurring.usage_type === 'licensed' &&
			price.unit_amount > 0,
		'The plan price is not an active test-mode annual price'
	);
	const existing = await d1('SELECT id FROM api_workspaces WHERE id = ?1', [ids.workspace]);
	assert(existing.length === 0, 'This run already has probe records; run cleanup first');
	record(
		'Preflight',
		'Pass',
		'Webhook gate HTTP 400, Stripe endpoint enabled, address not allowed'
	);

	// Start right after an hourly run if the next one would fall inside the episodes.
	let tick = nextTick(now());
	if (tick - now() < EPISODE_BUDGET_MS) {
		record(
			'Wait for a full hour',
			'Pass',
			`Next notice run in ${Math.ceil((tick - now()) / 60_000)} min`
		);
		await sleep(tick + 90_000 - now());
		tick = nextTick(now());
	}
	const beforeTick = (what) =>
		assert(now() < tick - 60_000, `The hourly notice run started during ${what}; rerun the probe`);

	// Seed the owner, workspace and member. The address has a verified e-mail for notices only.
	const seededAt = now();
	await d1(
		`INSERT INTO account_users (id, email, email_key, name, password_hash, email_verified_at,
			created_at, updated_at) VALUES (?1, ?2, ?2, 'Dunning probe', '!', ?3, ?3, ?3)`,
		[ids.user, ids.email, seededAt]
	);
	await d1(
		`INSERT INTO api_workspaces (id, name, tenant_id, state, created_at)
		VALUES (?1, 'Dunning probe', ?2, 'active', ?3)`,
		[ids.workspace, ids.tenant, seededAt]
	);
	await d1(
		`INSERT INTO api_members (workspace_id, user_id, role, status, created_at)
		VALUES (?1, ?2, 'owner', 'active', ?3)`,
		[ids.workspace, ids.user, seededAt]
	);

	// Stripe: a test clock that starts one term plus the lead before the wall clock.
	const wall = Math.floor(now() / 1000);
	const start = addMonths(wall - RENEWAL_LEAD_S, -months);
	const clock = await stripe(
		'POST',
		'/test_helpers/test_clocks',
		{ frozen_time: String(start), name: ids.clock },
		{ label: 'create test clock', idempotency: key('clock') }
	);
	assert(objectId(clock?.id, 'clock_'), 'Stripe returned no test clock');
	const advance = async (to, what) => {
		await stripe(
			'POST',
			`/test_helpers/test_clocks/${clock.id}/advance`,
			{ frozen_time: String(to) },
			{ label: `advance test clock (${what})`, idempotency: key(`advance-${to}`) }
		);
		await wait(
			async () => {
				const state = await stripe('GET', `/test_helpers/test_clocks/${clock.id}`, null, {
					label: 'read test clock'
				});
				assert(state?.status !== 'internal_failure', 'The Stripe test clock failed to advance');
				return state?.status === 'ready' && state.frozen_time === to;
			},
			CLOCK_WAIT_MS,
			`the test clock (${what})`
		);
		return to;
	};
	const customer = await stripe(
		'POST',
		'/customers',
		{
			test_clock: clock.id,
			description: 'Kofra dunning probe (synthetic)',
			'metadata[kofra_workspace]': ids.workspace,
			'metadata[kofra_probe]': 'dunning'
		},
		{ label: 'create customer', idempotency: key('customer') }
	);
	assert(objectId(customer?.id, 'cus_'), 'Stripe returned no customer');
	const attach = async (source, step) => {
		const method = await stripe(
			'POST',
			`/payment_methods/${source}/attach`,
			{ customer: customer.id },
			{ label: `attach ${step} card`, idempotency: key(`attach-${step}`) }
		);
		assert(objectId(method?.id, 'pm_'), 'Stripe returned no payment method');
		return method.id;
	};
	const goodCard = await attach('pm_card_visa', 'good');
	const badCard = await attach('pm_card_chargeCustomerFail', 'failing');
	const useCard = (card, step) =>
		stripe(
			'POST',
			`/customers/${customer.id}`,
			{ 'invoice_settings[default_payment_method]': card },
			{ label: `set ${step} card as default`, idempotency: key(`default-${step}`) }
		);
	await useCard(goodCard, 'good');
	// As Checkout does for a prepaid plan: the licensed price only, flexible billing mode.
	const created = await stripe(
		'POST',
		'/subscriptions',
		{
			customer: customer.id,
			'items[0][price]': base,
			'items[0][quantity]': '1',
			'billing_mode[type]': 'flexible',
			payment_behavior: 'error_if_incomplete',
			'expand[0]': 'latest_invoice'
		},
		{ label: 'create subscription', idempotency: key('subscription') }
	);
	assert(objectId(created?.id, 'sub_'), 'Stripe returned no subscription');
	assert(
		created.status === 'active' && created.latest_invoice?.status === 'paid',
		'The first invoice was not paid'
	);
	const item = created.items?.data?.[0];
	const renewalAt = item?.current_period_end;
	assert(
		Number.isSafeInteger(renewalAt) && renewalAt <= wall - RENEWAL_LEAD_S / 2,
		'The subscription renews too close to the wall clock'
	);
	const sub = created.id;
	// The account an owner has after a paid checkout of this plan.
	await d1(
		`INSERT INTO billing_accounts (workspace_id, customer_id, subscription_id, status, plan,
			plan_snapshot, base_price_id, overage_price_id, ever_billed, contract_started_at,
			funded_through, payment_verified, next_sample_at)
		VALUES (?1, ?2, ?3, 'active', ?4, ?5, ?6, ?7, 1, ?8, ?9, 1, ?10)`,
		[
			ids.workspace,
			customer.id,
			sub,
			snapshot.id,
			JSON.stringify(snapshot),
			base,
			overage,
			created.start_date,
			renewalAt,
			wall + 30 * DAY
		]
	);
	record(
		'Seed',
		'Pass',
		'Synthetic owner, workspace and paid prepaid subscription on a test clock'
	);

	const account = async () => {
		const [row] = await d1(ACCOUNT_SQL, [ids.workspace]);
		assert(row?.subscription_id === sub, 'The probe account is missing or unlinked');
		return row;
	};
	const jobs = () => d1(JOBS_SQL, [ids.workspace, sub]);
	const latestInvoice = async () =>
		(
			await stripe(
				'GET',
				`/subscriptions/${sub}`,
				{ 'expand[0]': 'latest_invoice' },
				{
					label: 'read subscription'
				}
			)
		)?.latest_invoice;
	const failureEvents = async (invoice) => {
		const found = new Map();
		let cursor;
		for (let page = 0; page < 5; page++) {
			const list = await stripe(
				'GET',
				'/events',
				{ type: 'invoice.payment_failed', limit: '100', ...(cursor && { starting_after: cursor }) },
				{ label: 'list payment failure events' }
			);
			assert(Array.isArray(list?.data), 'Stripe returned no event list');
			for (const event of list.data)
				if (event.data?.object?.id === invoice && objectId(event.id, 'evt_'))
					found.set(event.id, event);
			if (!list.has_more || !list.data.length) break;
			cursor = list.data.at(-1).id;
		}
		return [...found.values()].sort((a, b) => a.created - b.created || (a.id < b.id ? -1 : 1));
	};
	const processed = async (events) => {
		const rows = await d1(
			`SELECT id, received_at, processed_at FROM billing_webhook_events
			WHERE id IN (${events.map((_, i) => `?${i + 1}`).join(', ')})`,
			events.map((event) => event.id)
		);
		return rows;
	};
	// Waits until Stripe lists `count` failures for `invoice` and staging processed every one.
	const failuresProcessed = (invoice, count, what) =>
		wait(
			async () => {
				const events = await failureEvents(invoice);
				if (events.length < count) return null;
				const rows = await processed(events);
				const done = rows.filter((row) => row.processed_at !== null).length;
				return done === events.length ? events : null;
			},
			WEBHOOK_WAIT_MS,
			what,
			10_000
		);
	const payFails = async (invoice, step) => {
		const answer = await stripe(
			'POST',
			`/invoices/${invoice}/pay`,
			{ payment_method: badCard },
			{ label: 'retry invoice with failing card', idempotency: key(step), allow: [402] }
		);
		assert(answer?.status === 402, 'A failing card paid the invoice');
		assert(answer.data?.error?.type === 'card_error', 'The retry failed without a card decline');
	};
	// Stripe stamps a test-clock event with either time; record which one this account used.
	const eventClock = (events) =>
		events[0].created < wall - DAY ? 'simulated test-clock time' : 'wall-clock time';

	// Episode 1: the renewal invoice fails, then Stripe retries and manual retries fail again.
	await useCard(badCard, 'failing-1');
	let frozen = await advance(renewalAt + 3_900, 'renewal');
	let invoice = await latestInvoice();
	for (let extra = 1; invoice?.status === 'draft' && extra <= 2; extra++) {
		frozen = await advance(frozen + 2 * 3_600, `finalize renewal ${extra}`);
		invoice = await latestInvoice();
	}
	assert(
		objectId(invoice?.id, 'in_') &&
			invoice.id !== created.latest_invoice.id &&
			invoice.status === 'open',
		'The renewal invoice was not finalized'
	);
	const first = invoice.id;
	await failuresProcessed(first, 1, 'the first renewal failure');
	frozen = await advance(frozen + RETRY_ADVANCE_S, 'retry window');
	// Let Stripe emit and deliver any scheduled retry before counting.
	await sleep(RETRY_SETTLE_MS);
	let episodeOne = await failuresProcessed(first, 1, 'Stripe retries');
	const automatic = episodeOne.length;
	let manual = 0;
	while (episodeOne.length < MIN_EPISODE_ONE_EVENTS && manual < MIN_EPISODE_ONE_EVENTS) {
		manual++;
		await payFails(first, `episode-1-retry-${manual}`);
		episodeOne = await failuresProcessed(first, episodeOne.length + 1, 'a manual retry failure');
	}
	assert(episodeOne.length >= MIN_EPISODE_ONE_EVENTS, 'Too few payment failures in episode 1');
	const firstFailure = episodeOne[0].created;
	let state = await account();
	let notices = await jobs();
	assert(
		state.status !== 'canceled',
		'The retry window canceled the subscription; the account must stay past due or unpaid'
	);
	assert(
		['past_due', 'unpaid'].includes(state.status) && state.payment_failed_at === firstFailure,
		'Episode 1 did not record the earliest failure on the account'
	);
	assert(
		notices.length === 1 &&
			notices[0].actionable === 1 &&
			notices[0].due_at === firstFailure &&
			notices[0].notified_at === null,
		`Episode 1 queued ${notices.length} payment-failure notices`
	);
	record(
		'Episode 1 failures',
		'Pass',
		`${episodeOne.length} invoice.payment_failed events for one invoice (${automatic} from Stripe, ${manual} manual), all processed; 1 notice dated at the first failure (${eventClock(episodeOne)})`
	);

	// Replay one delivered event, signed now, as a duplicate delivery would arrive.
	const replayed = episodeOne.at(-1);
	const [before] = await processed([replayed]);
	const raw = JSON.stringify(
		await stripe('GET', `/events/${replayed.id}`, null, { label: 'read event for replay' })
	);
	const stamp = Math.floor(now() / 1000);
	const signature = createHmac('sha256', settings.webhookSecret)
		.update(`${stamp}.${raw}`)
		.digest('hex');
	const replay = await fetch(webhookUrl, {
		method: 'POST',
		headers: {
			'Content-Type': 'application/json',
			'Stripe-Signature': `t=${stamp},v1=${signature}`
		},
		body: raw,
		redirect: 'manual',
		signal: AbortSignal.timeout(15_000)
	});
	const [after] = await processed([replayed]);
	const replayNotices = await jobs();
	state = await account();
	assert(
		replay.status === 204 &&
			after?.processed_at === before?.processed_at &&
			after?.received_at === before?.received_at &&
			replayNotices.length === 1 &&
			state.payment_failed_at === firstFailure,
		`The signed replay was not ignored (HTTP ${replay.status})`
	);
	record('Signed replay', 'Pass', 'HTTP 204; event record, account and notice count unchanged');
	beforeTick('episode 1');

	// Recovery before the hourly run: a good card pays the invoice.
	await useCard(goodCard, 'good-2');
	const paid = await stripe(
		'POST',
		`/invoices/${first}/pay`,
		{ payment_method: goodCard },
		{ label: 'pay invoice with good card', idempotency: key('recover') }
	);
	assert(paid?.status === 'paid', 'The good card did not pay the invoice');
	await wait(
		async () => {
			const row = await account();
			return row.status === 'active' && row.payment_failed_at === null;
		},
		WEBHOOK_WAIT_MS,
		'recovery to active'
	);
	notices = await jobs();
	const stale = await d1(currentSql, [ids.workspace, sub, firstFailure]);
	assert(
		notices.length === 1 && notices[0].notified_at === null && stale.length === 0,
		'The episode 1 notice is still deliverable after recovery'
	);
	record(
		'Recovery',
		'Pass',
		'Invoice paid; account active, failure cleared; episode 1 notice no longer deliverable'
	);
	beforeTick('recovery');

	// Episode 2: a new invoice fails, and one manual retry fails again.
	frozen = await advance(frozen + 3_600, 'before episode 2');
	await useCard(badCard, 'failing-2');
	const reset = await stripe(
		'POST',
		`/subscriptions/${sub}`,
		{
			billing_cycle_anchor: 'now',
			proration_behavior: 'none',
			payment_behavior: 'allow_incomplete',
			'expand[0]': 'latest_invoice'
		},
		{ label: 'start a new billing period', idempotency: key('episode-2') }
	);
	invoice = reset?.latest_invoice;
	for (let extra = 1; invoice?.status === 'draft' && extra <= 2; extra++) {
		frozen = await advance(frozen + 2 * 3_600, `finalize episode 2 ${extra}`);
		invoice = await latestInvoice();
	}
	assert(
		objectId(invoice?.id, 'in_') && invoice.id !== first && invoice.status === 'open',
		'Episode 2 did not leave an unpaid invoice'
	);
	const second = invoice.id;
	let episodeTwo = await failuresProcessed(second, 1, 'the episode 2 failure');
	let manualTwo = 0;
	while (episodeTwo.length < MIN_EPISODE_TWO_EVENTS && manualTwo < MIN_EPISODE_TWO_EVENTS) {
		manualTwo++;
		await payFails(second, `episode-2-retry-${manualTwo}`);
		episodeTwo = await failuresProcessed(
			second,
			episodeTwo.length + 1,
			'an episode 2 retry failure'
		);
	}
	assert(episodeTwo.length >= MIN_EPISODE_TWO_EVENTS, 'Too few payment failures in episode 2');
	const secondFailure = episodeTwo[0].created;
	state = await account();
	notices = await jobs();
	const newNotices = notices.filter((job) => job.due_at !== firstFailure);
	assert(
		['past_due', 'unpaid'].includes(state.status) && state.payment_failed_at === secondFailure,
		'Episode 2 did not record its earliest failure'
	);
	assert(
		notices.length === 2 &&
			newNotices.length === 1 &&
			newNotices[0].actionable === 1 &&
			newNotices[0].due_at === secondFailure &&
			newNotices[0].notified_at === null,
		`Episode 2 queued ${newNotices.length} new payment-failure notices`
	);
	record(
		'Episode 2 failures',
		'Pass',
		`${episodeTwo.length} invoice.payment_failed events for a new invoice (${manualTwo} manual), all processed; 1 new notice`
	);
	beforeTick('episode 2');

	// The hourly run delivers the current episode's notice and retires the recovered one.
	await sleep(Math.max(0, tick + TICK_GRACE_MS - now()));
	notices = await wait(
		async () => {
			const rows = await jobs();
			return rows.some((job) => job.notified_at !== null) ? rows : null;
		},
		TICK_WAIT_MS,
		'the hourly notice run',
		60_000
	);
	const mail = await d1(OUTBOX_SQL, [ids.email]);
	const old = notices.find((job) => job.due_at === firstFailure);
	const current = notices.find((job) => job.due_at === secondFailure);
	const notified = notices.filter((job) => job.notified_at !== null).length;
	assert(
		notices.length === 2 &&
			notified === 1 &&
			current?.notified_at !== null &&
			old?.notified_at === null &&
			old?.actionable === 0,
		'The hourly run did not deliver exactly the current episode notice'
	);
	assert(
		mail.length === 1 && mail[0].subject === NOTICE_SUBJECT,
		`The outbox holds ${mail.length} messages for the probe owner`
	);
	record(
		'Hourly notice run',
		'Pass',
		`${notified} notice delivered, ${mail.length} outbox message "${NOTICE_SUBJECT}"; episode 1 notice retired undelivered`
	);

	const summary = {
		ok: true,
		started_at: steps[0].at,
		tick_at: iso(tick),
		event_time: eventClock(episodeOne),
		episode_1: {
			payment_failed_events: episodeOne.length,
			stripe_retry_events: automatic - 1,
			manual_retry_events: manual,
			processed: episodeOne.length,
			notices: 1,
			replay_status: replay.status
		},
		recovery: { status: 'active', deliverable_notices: 0 },
		episode_2: {
			payment_failed_events: episodeTwo.length,
			manual_retry_events: manualTwo,
			processed: episodeTwo.length,
			new_notices: 1
		},
		hourly_run: { notified: notified, outbox: mail.length, retired_undelivered: 1 }
	};
	log(`DUNNING_PROBE_SUMMARY ${JSON.stringify(summary)}`);
	if (env.GITHUB_STEP_SUMMARY) await appendFile(env.GITHUB_STEP_SUMMARY, markdown(steps));
	return { summary, steps };
}

export function markdown(steps) {
	const rows = steps.map((row) => `| ${row.at} | ${row.step} | ${row.result} | ${row.observed} |`);
	return [
		'### Staging dunning probe',
		'',
		'| Observed at (UTC) | Step | Result | Evidence |',
		'| --- | --- | --- | --- |',
		...rows,
		''
	].join('\n');
}

/** Erases the probe's Stripe objects and D1 rows for each run, then reads back zero of each. */
export async function cleanupDunningProbe(env, deps = {}) {
	const fetch = deps.fetch ?? globalThis.fetch;
	const sleep = deps.sleep ?? ((ms) => delay(ms));
	const log = deps.log ?? console.log;
	const settings = baseSettings(env);
	const stripe = stripeClient(settings.stripeKey, fetch, sleep);
	const d1 = d1Client(settings.cloudflare, fetch);
	// This attempt and the requested run first, then every earlier attempt of this run: a re-run of
	// failed jobs has a new attempt number and must still erase what an earlier attempt left.
	const [runId, attempt] = settings.run.split(':');
	const earlier = [];
	for (let a = Number(attempt) - 1; a >= 1; a--) earlier.push(`${runId}:${a}`);
	const runs = [...new Set([settings.run, settings.recover, ...earlier].filter(Boolean))];
	let failures = 0;
	const totals = { stripe_clocks: 0, rows_left: 0 };
	for (const run of runs) {
		const ids = probeIds(run);
		const label =
			run === settings.run
				? 'this run'
				: run === settings.recover
					? 'recovered run'
					: 'earlier attempt';
		let linked;
		try {
			linked = (
				await d1(
					'SELECT customer_id, subscription_id FROM billing_accounts WHERE workspace_id = ?1',
					[ids.workspace]
				)
			)[0];
			// Unlink first so late webhooks for these Stripe objects find no workspace.
			if (linked)
				await d1(
					'UPDATE billing_accounts SET customer_id = NULL, subscription_id = NULL WHERE workspace_id = ?1',
					[ids.workspace]
				);
		} catch {
			failures++;
			log(`DUNNING_PROBE_CLEANUP {"run":"${label}","step":"unlink","result":"fail"}`);
		}
		try {
			totals.stripe_clocks += await eraseStripe(stripe, ids, linked);
		} catch (error) {
			failures++;
			const message = error instanceof ProbeError ? error.message : 'Stripe cleanup failed';
			log(
				`DUNNING_PROBE_CLEANUP ${JSON.stringify({ run: label, step: 'stripe', result: message })}`
			);
		}
		try {
			const left = await eraseRows(d1, ids);
			totals.rows_left += left;
			if (left !== 0) failures++;
		} catch {
			failures++;
			log(`DUNNING_PROBE_CLEANUP {"run":"${label}","step":"d1","result":"fail"}`);
		}
	}
	const summary = { ok: failures === 0, runs: runs.length, ...totals };
	log(`DUNNING_PROBE_CLEANUP_SUMMARY ${JSON.stringify(summary)}`);
	assert(failures === 0, 'Probe cleanup is incomplete; rerun with recover');
	return summary;
}

async function eraseStripe(stripe, ids, linked) {
	const gone = [200, 404];
	if (objectId(linked?.subscription_id, 'sub_'))
		await stripe('DELETE', `/subscriptions/${linked.subscription_id}`, null, {
			label: 'cancel subscription',
			allow: [404]
		});
	if (objectId(linked?.customer_id, 'cus_'))
		await stripe('DELETE', `/customers/${linked.customer_id}`, null, {
			label: 'delete customer',
			allow: [404]
		});
	const clocks = [];
	let cursor;
	for (let page = 0; page < 5; page++) {
		const list = await stripe(
			'GET',
			'/test_helpers/test_clocks',
			{ limit: '100', ...(cursor && { starting_after: cursor }) },
			{ label: 'list test clocks' }
		);
		assert(Array.isArray(list?.data), 'Stripe returned no test clock list');
		clocks.push(
			...list.data.filter((clock) => clock.name === ids.clock && objectId(clock.id, 'clock_'))
		);
		if (!list.has_more || !list.data.length) break;
		cursor = list.data.at(-1).id;
	}
	// Deleting the clock deletes its customers and cancels their subscriptions.
	for (const clock of clocks) {
		await stripe('DELETE', `/test_helpers/test_clocks/${clock.id}`, null, {
			label: 'delete test clock',
			allow: [404]
		});
		const read = await stripe('GET', `/test_helpers/test_clocks/${clock.id}`, null, {
			label: 'read back test clock',
			allow: gone
		});
		assert(read.status === 404 || read.data?.deleted === true, 'The test clock still exists');
	}
	if (objectId(linked?.customer_id, 'cus_')) {
		const read = await stripe('GET', `/customers/${linked.customer_id}`, null, {
			label: 'read back customer',
			allow: gone
		});
		assert(read.status === 404 || read.data?.deleted === true, 'The Stripe customer still exists');
	}
	return clocks.length;
}

// Children before parents. Each statement is a point or prefix lookup on the probe's own keys.
const ERASE = [
	[
		`DELETE FROM billing_meter_delivery WHERE identifier IN
			(SELECT identifier FROM billing_meter_reports WHERE workspace_id = ?1)`,
		'workspace'
	],
	['DELETE FROM billing_meter_reports WHERE workspace_id = ?1', 'workspace'],
	['DELETE FROM billing_usage_periods WHERE workspace_id = ?1', 'workspace'],
	['DELETE FROM billing_storage_daily WHERE workspace_id = ?1', 'workspace'],
	['DELETE FROM billing_lifecycle_jobs WHERE workspace_id = ?1', 'workspace'],
	['DELETE FROM billing_customer_actions WHERE workspace_id = ?1', 'workspace'],
	['DELETE FROM billing_accounts WHERE workspace_id = ?1', 'workspace'],
	['DELETE FROM api_deletion_requests WHERE workspace_id = ?1', 'workspace'],
	['DELETE FROM account_provisioning WHERE workspace_id = ?1', 'workspace'],
	['DELETE FROM api_members WHERE workspace_id = ?1', 'workspace'],
	['DELETE FROM api_workspaces WHERE id = ?1', 'workspace'],
	['DELETE FROM account_users WHERE id = ?1', 'user'],
	['DELETE FROM account_mail_outbox WHERE to_addr = ?1', 'email']
];
const READBACK = `SELECT
	(SELECT COUNT(*) FROM billing_meter_reports WHERE workspace_id = ?1) +
	(SELECT COUNT(*) FROM billing_usage_periods WHERE workspace_id = ?1) +
	(SELECT COUNT(*) FROM billing_storage_daily WHERE workspace_id = ?1) +
	(SELECT COUNT(*) FROM billing_lifecycle_jobs WHERE workspace_id = ?1) +
	(SELECT COUNT(*) FROM billing_customer_actions WHERE workspace_id = ?1) +
	(SELECT COUNT(*) FROM billing_accounts WHERE workspace_id = ?1) +
	(SELECT COUNT(*) FROM api_members WHERE workspace_id = ?1) +
	(SELECT COUNT(*) FROM api_workspaces WHERE id = ?1) +
	(SELECT COUNT(*) FROM account_users WHERE id = ?2) +
	(SELECT COUNT(*) FROM account_mail_outbox WHERE to_addr = ?3) AS left_rows`;

async function eraseRows(d1, ids) {
	for (const [sql, key] of ERASE) await d1(sql, [ids[key]]);
	const [row] = await d1(READBACK, [ids.workspace, ids.user, ids.email]);
	return Number(row?.left_rows ?? -1);
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
	const mode = process.argv[2];
	try {
		if (mode === '--run') await runDunningProbe(process.env);
		else if (mode === '--cleanup') await cleanupDunningProbe(process.env);
		else throw new ProbeError('Usage: dunning-probe.mjs --run | --cleanup');
	} catch (error) {
		// Native network and parser errors can quote URLs, response data or headers.
		console.error(error instanceof ProbeError ? error.message : 'Dunning probe failed');
		process.exitCode = 1;
	}
}
