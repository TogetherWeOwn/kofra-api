import assert from 'node:assert/strict';
import { createHmac, randomBytes } from 'node:crypto';
import { mkdtemp, readFile, rm } from 'node:fs/promises';
import { readFileSync, readdirSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { DatabaseSync } from 'node:sqlite';
import test from 'node:test';
import { migrationName } from '../tools/release/billing.mjs';
import {
	EPISODE_BUDGET_MS,
	NOTICE_SUBJECT,
	STRIPE_VERSION,
	addMonths,
	allowedRecipient,
	cleanupDunningProbe,
	nextTick,
	probeIds,
	probePlan,
	runDunningProbe,
	runSettings,
	stripeClient
} from '../tools/release/dunning-probe.mjs';

const host = 'api-staging.kofra.app';
const webhookSecret = `whsec_${randomBytes(12).toString('hex')}`;
const stripeKey = `rk_test_${randomBytes(16).toString('hex')}`;
const cloudflareToken = randomBytes(24).toString('base64url');
const catalog = {
	PRICE_EXTRA_PER_GB: 0.01,
	DOWNLOAD_MULTIPLE: 2,
	PLANS: [
		{
			id: 'founders',
			label: 'Founders block',
			monthly_cents: 400,
			capacity_tb: 1,
			FOUNDERS_LIMIT: 5,
			terms: [{ months: 12 }]
		},
		{
			id: 'vault',
			label: 'Vault block',
			monthly_cents: 500,
			capacity_tb: 2,
			terms: [{ months: 24, TERM_DISCOUNT_PCT: 10 }, { months: 12 }]
		},
		{
			id: 'payg',
			label: 'Pay as you go',
			monthly_cents: 600,
			minimum_monthly_cents: 600,
			terms: [{ months: 1 }]
		}
	]
};
const priceIds = {
	STRIPE_PRICE_VAULT_12M: 'price_vault12',
	STRIPE_PRICE_VAULT_24M: 'price_vault24',
	STRIPE_PRICE_FOUNDERS_12M: 'price_founders12',
	STRIPE_PRICE_DOWNLOAD_OVERAGE: 'price_overage'
};

function environment(extra = {}) {
	return {
		KOFRA_ENV: 'staging',
		PUBLIC_API_HOST: host,
		BILLING_ENABLED: 'true',
		GITHUB_RUN_ID: '4242',
		GITHUB_RUN_ATTEMPT: '1',
		STRIPE_SECRET_KEY: stripeKey,
		STRIPE_WEBHOOK_SECRET: webhookSecret,
		STRIPE_PRICE_IDS: JSON.stringify(priceIds),
		KOFRA_BILLING_CATALOG: JSON.stringify(catalog),
		MAIL_ALLOW: 'owner@kofra.app,@kofra.dev',
		CLOUDFLARE_ACCOUNT_ID: 'a'.repeat(32),
		CLOUDFLARE_API_TOKEN: cloudflareToken,
		D1_DATABASE_ID: '12345678-1234-1234-1234-123456789abc',
		...extra
	};
}

function database() {
	const db = new DatabaseSync(':memory:');
	db.exec('PRAGMA foreign_keys = ON');
	const files = [
		...readdirSync('migrations')
			.filter((f) => migrationName.test(f))
			.map((f) => `migrations/${f}`),
		...readdirSync('migrations/pending').flatMap((dir) =>
			readdirSync(`migrations/pending/${dir}`).map((f) => `migrations/pending/${dir}/${f}`)
		)
	].sort((a, b) => a.split('/').at(-1).localeCompare(b.split('/').at(-1)));
	for (const file of files) db.exec(readFileSync(file, 'utf8'));
	return db;
}

const queueSql = readFileSync('workers/kofra-api/src/billing/queue-payment-failure.sql', 'utf8');
const currentSql = readFileSync(
	'workers/kofra-api/src/billing/payment-failure-notice-current.sql',
	'utf8'
);

/**
 * A fake Stripe sandbox and staging Worker. Stripe keeps a test clock, invoices and events; the
 * Worker handles each event with the real dedup SQL and delivers notices at the top of the hour
 * the way src/billing/notices.rs does. `eventTime` picks the time Stripe stamps on clock events.
 */
function world({ start, eventTime = 'simulated', naive = false, retryDays = 3 } = {}) {
	const db = database();
	let wall = start;
	let serial = 0;
	const id = (prefix) => `${prefix}_${(++serial).toString(36).padStart(8, '0')}`;
	const clocks = new Map();
	const customers = new Map();
	const methods = new Map();
	const subs = new Map();
	const invoices = new Map();
	const events = [];
	const calls = [];
	const seconds = () => Math.floor(wall / 1000);
	const ok = (data) => Response.json(data);
	const stripeError = (status, code, type = 'invalid_request_error') =>
		Response.json({ error: { type, code } }, { status });

	const clockOf = (sub) => clocks.get(customers.get(sub.customer).test_clock);
	const emit = (type, object, sub) => {
		const clock = sub && clockOf(sub);
		const event = {
			id: id('evt'),
			object: 'event',
			type,
			livemode: false,
			created: clock && eventTime === 'simulated' ? clock.frozen_time : seconds(),
			data: { object }
		};
		events.unshift(event);
		worker(event);
	};
	const invoiceObject = (invoice) => ({
		id: invoice.id,
		object: 'invoice',
		customer: invoice.customer,
		status: invoice.status,
		attempt_count: invoice.attempts,
		parent: { subscription_details: { subscription: invoice.sub } }
	});
	const attempt = (invoice, method) => {
		const sub = subs.get(invoice.sub);
		invoice.attempts++;
		invoice.lastTry = clockOf(sub).frozen_time;
		if (methods.get(method)?.fails) {
			sub.status = 'past_due';
			emit('invoice.payment_failed', invoiceObject(invoice), sub);
			return false;
		}
		invoice.status = 'paid';
		sub.status = 'active';
		emit('invoice.paid', invoiceObject(invoice), sub);
		return true;
	};
	const newInvoice = (sub, status = 'draft') => {
		const invoice = { id: id('in'), sub: sub.id, customer: sub.customer, status, attempts: 0 };
		invoices.set(invoice.id, invoice);
		sub.latest = invoice.id;
		return invoice;
	};
	const advanceClock = (clock, to) => {
		clock.frozen_time = to;
		for (const sub of subs.values()) {
			if (clockOf(sub) !== clock || sub.status === 'canceled') continue;
			if (to >= sub.periodEnd && invoices.get(sub.latest).status === 'paid') {
				sub.periodStart = sub.periodEnd;
				sub.periodEnd = addMonths(sub.periodStart, 12);
				newInvoice(sub);
				emit(
					'customer.subscription.updated',
					{ id: sub.id, object: 'subscription', customer: sub.customer },
					sub
				);
			}
			const invoice = invoices.get(sub.latest);
			if (invoice.status === 'draft' && to >= sub.periodStart + 3600) {
				invoice.status = 'open';
				attempt(invoice, customers.get(sub.customer).default);
			}
			if (invoice.status === 'open' && to >= invoice.lastTry + retryDays * 86_400)
				attempt(invoice, customers.get(sub.customer).default);
		}
	};

	function worker(event) {
		const seen = db
			.prepare(
				`INSERT INTO billing_webhook_events (id, received_at) VALUES (?1, ?2)
				ON CONFLICT(id) DO UPDATE SET id = excluded.id RETURNING processed_at`
			)
			.get(event.id, seconds());
		if (seen.processed_at !== null) return;
		const object = event.data.object;
		const subId =
			object.object === 'subscription'
				? object.id
				: object.parent?.subscription_details?.subscription;
		const row = db
			.prepare(
				'SELECT workspace_id, subscription_id, payment_failed_at FROM billing_accounts WHERE customer_id = ?1'
			)
			.get(object.customer);
		if (row && row.subscription_id === subId) {
			const sub = subs.get(subId);
			if (sub.status === 'active') {
				db.prepare(
					"UPDATE billing_accounts SET status = 'active', payment_failed_at = NULL WHERE workspace_id = ?1"
				).run(row.workspace_id);
			} else {
				const latest = invoices.get(sub.latest);
				const failed =
					event.type === 'invoice.payment_failed' &&
					latest.id === object.id &&
					latest.status !== 'paid'
						? event.created
						: null;
				const earliest = [row.payment_failed_at, failed].filter((v) => v !== null);
				db.prepare(
					"UPDATE billing_accounts SET status = 'past_due', payment_failed_at = ?2 WHERE workspace_id = ?1"
				).run(row.workspace_id, earliest.length ? Math.min(...earliest) : null);
				if (failed !== null && naive) {
					db.prepare(
						`INSERT OR IGNORE INTO billing_lifecycle_jobs (workspace_id, subscription_id, kind, due_at, message)
						VALUES (?1, ?2, 'payment_failed', ?3, 'notice')`
					).run(row.workspace_id, subId, failed);
				} else if (failed !== null) {
					db.prepare(
						"UPDATE billing_accounts SET lease_token = 'lease', lease_until = ?2 WHERE workspace_id = ?1"
					).run(row.workspace_id, seconds() + 60);
					db.prepare(queueSql).run(row.workspace_id, 'lease', seconds(), subId, failed, 'notice');
					db.prepare(
						'UPDATE billing_accounts SET lease_token = NULL, lease_until = 0 WHERE workspace_id = ?1'
					).run(row.workspace_id);
				}
			}
		}
		db.prepare('UPDATE billing_webhook_events SET processed_at = ?2 WHERE id = ?1').run(
			event.id,
			seconds()
		);
	}

	// notices.rs `deliver`, at the hourly run.
	function hourly(atMs) {
		const clock = Math.floor(atMs / 1000) + 5;
		const rows = db
			.prepare(
				`SELECT workspace_id, subscription_id, kind, due_at FROM billing_lifecycle_jobs
				WHERE message IS NOT NULL AND notified_at IS NULL AND last_try_at <= ?1 AND due_at <= ?2
				ORDER BY last_try_at, due_at LIMIT 8`
			)
			.all(clock - 3600, clock);
		for (const job of rows) {
			const keys = [job.workspace_id, job.subscription_id, job.kind, job.due_at];
			db.prepare(
				`UPDATE billing_lifecycle_jobs SET last_try_at = ?5 WHERE workspace_id = ?1
				AND subscription_id = ?2 AND kind = ?3 AND due_at = ?4`
			).run(...keys, clock);
			if (!db.prepare(currentSql).get(job.workspace_id, job.subscription_id, job.due_at)) {
				db.prepare(
					`UPDATE billing_lifecycle_jobs SET message = NULL WHERE workspace_id = ?1
					AND subscription_id = ?2 AND kind = ?3 AND due_at = ?4`
				).run(...keys);
				continue;
			}
			const owner = db
				.prepare(
					`SELECT u.email FROM api_members AS m JOIN account_users AS u ON u.id = m.user_id
					WHERE m.workspace_id = ?1 AND m.status = 'active' AND m.role = 'owner'
					AND u.email_verified_at IS NOT NULL`
				)
				.get(job.workspace_id);
			db.prepare(
				'INSERT INTO account_mail_outbox (to_addr, subject, text_body, created_at) VALUES (?1, ?2, ?3, ?4)'
			).run(owner.email.toLowerCase(), NOTICE_SUBJECT, 'notice', atMs);
			db.prepare(
				`UPDATE billing_lifecycle_jobs SET notified_at = ?5 WHERE workspace_id = ?1
				AND subscription_id = ?2 AND kind = ?3 AND due_at = ?4`
			).run(...keys, clock);
		}
	}

	async function stripe(method, url, body) {
		const params = new URLSearchParams(method === 'POST' ? body : url.search);
		const path = url.pathname.replace(/^\/v1/, '');
		const parts = path.split('/').filter(Boolean);
		calls.push(`${method} ${parts[0]}`);
		if (method === 'GET' && path === '/webhook_endpoints')
			return ok({
				data: [
					{
						url: `https://${host}/webhooks/stripe`,
						status: 'enabled',
						livemode: false,
						api_version: STRIPE_VERSION,
						enabled_events: [
							'invoice.payment_failed',
							'invoice.paid',
							'customer.subscription.updated'
						]
					}
				],
				has_more: false
			});
		if (method === 'GET' && parts[0] === 'prices')
			return ok({
				id: parts[1],
				active: true,
				livemode: false,
				unit_amount: 6000,
				recurring: { interval: 'year', interval_count: 1, usage_type: 'licensed' }
			});
		if (parts[0] === 'test_helpers') {
			const clock = clocks.get(parts[2]);
			if (method === 'POST' && parts.length === 2) {
				const created = {
					id: id('clock'),
					name: params.get('name'),
					frozen_time: Number(params.get('frozen_time')),
					status: 'ready'
				};
				clocks.set(created.id, created);
				return ok(created);
			}
			if (method === 'GET' && parts.length === 2)
				return ok({ data: [...clocks.values()], has_more: false });
			if (!clock) return stripeError(404, 'resource_missing');
			if (method === 'POST' && parts[3] === 'advance') {
				const to = Number(params.get('frozen_time'));
				if (!(to > clock.frozen_time)) return stripeError(400, 'parameter_invalid_integer');
				advanceClock(clock, to);
				return ok(clock);
			}
			if (method === 'GET') return ok(clock);
			if (method === 'DELETE') {
				clocks.delete(clock.id);
				for (const [key, customer] of customers)
					if (customer.test_clock === clock.id) customers.delete(key);
				return ok({ id: clock.id, deleted: true });
			}
		}
		if (parts[0] === 'customers') {
			if (method === 'POST' && parts.length === 1) {
				const customer = { id: id('cus'), test_clock: params.get('test_clock') };
				customers.set(customer.id, customer);
				return ok(customer);
			}
			const customer = customers.get(parts[1]);
			if (!customer) return stripeError(404, 'resource_missing');
			if (method === 'POST') {
				customer.default = params.get('invoice_settings[default_payment_method]');
				return ok(customer);
			}
			if (method === 'DELETE') {
				customers.delete(customer.id);
				return ok({ id: customer.id, deleted: true });
			}
			return ok(customer);
		}
		if (parts[0] === 'payment_methods') {
			const pm = { id: id('pm'), fails: parts[1] === 'pm_card_chargeCustomerFail' };
			methods.set(pm.id, pm);
			return ok(pm);
		}
		if (parts[0] === 'subscriptions') {
			if (method === 'POST' && parts.length === 1) {
				const customer = customers.get(params.get('customer'));
				const clock = clocks.get(customer.test_clock);
				const sub = {
					id: id('sub'),
					customer: customer.id,
					status: 'active',
					periodStart: clock.frozen_time,
					periodEnd: addMonths(clock.frozen_time, 12)
				};
				subs.set(sub.id, sub);
				const invoice = newInvoice(sub, 'open');
				attempt(invoice, customer.default);
				return ok(view(sub));
			}
			const sub = subs.get(parts[1]);
			if (!sub) return stripeError(404, 'resource_missing');
			if (method === 'POST') {
				sub.periodStart = clockOf(sub).frozen_time;
				sub.periodEnd = addMonths(sub.periodStart, 12);
				const invoice = newInvoice(sub, 'open');
				attempt(invoice, customers.get(sub.customer).default);
				return ok(view(sub));
			}
			if (method === 'DELETE') {
				sub.status = 'canceled';
				return ok(view(sub));
			}
			return ok(view(sub));
		}
		if (parts[0] === 'invoices' && parts[2] === 'pay') {
			const invoice = invoices.get(parts[1]);
			if (attempt(invoice, params.get('payment_method'))) return ok(invoiceObject(invoice));
			return stripeError(402, 'card_declined', 'card_error');
		}
		if (method === 'GET' && path === '/events') {
			const type = params.get('type');
			const after = params.get('starting_after');
			const all = events.filter((event) => event.type === type);
			const from = after ? all.findIndex((event) => event.id === after) + 1 : 0;
			const page = all.slice(from, from + 2);
			return ok({ data: page, has_more: from + 2 < all.length });
		}
		if (method === 'GET' && parts[0] === 'events')
			return ok(events.find((event) => event.id === parts[1]));
		return stripeError(404, 'resource_missing');
	}
	const view = (sub) => ({
		id: sub.id,
		status: sub.status,
		start_date: sub.periodStart,
		items: { data: [{ current_period_start: sub.periodStart, current_period_end: sub.periodEnd }] },
		latest_invoice: invoiceObject(invoices.get(sub.latest))
	});

	function webhook(init) {
		const signature = init.headers?.['Stripe-Signature'];
		if (!signature) return Response.json({ code: 'validation_failed' }, { status: 400 });
		const [, stamp, v1] = /^t=(\d+),v1=([a-f0-9]{64})$/.exec(signature) ?? [];
		const expected = createHmac('sha256', webhookSecret)
			.update(`${stamp}.${init.body}`)
			.digest('hex');
		if (v1 !== expected || Math.abs(Number(stamp) - seconds()) > 300)
			return Response.json({ code: 'validation_failed' }, { status: 400 });
		worker(JSON.parse(init.body));
		return new Response(null, { status: 204 });
	}

	function d1(init) {
		const { sql, params } = JSON.parse(init.body);
		const statement = db.prepare(sql);
		const results = /^\s*SELECT/i.test(sql)
			? statement.all(...params)
			: (statement.run(...params), []);
		return Response.json({ success: true, result: [{ success: true, results }] });
	}

	const pass = (ms) => {
		const before = wall;
		wall += Math.max(0, ms);
		for (let hour = nextTick(before); hour <= wall; hour += 3_600_000) hourly(hour);
	};
	return {
		db,
		calls,
		clocks,
		now: () => wall,
		async sleep(ms) {
			pass(ms);
		},
		async fetch(input, init = {}) {
			// Each request takes a second of wall time, so wall-clock events have distinct times.
			pass(1_000);
			const url = new URL(input);
			const method = init.method ?? 'GET';
			if (url.hostname === 'api.stripe.com') {
				assert.equal(init.headers.Authorization, `Bearer ${stripeKey}`);
				assert.equal(init.headers['Stripe-Version'], STRIPE_VERSION);
				return stripe(method, url, init.body);
			}
			if (url.hostname === host && url.pathname === '/webhooks/stripe') return webhook(init);
			if (url.hostname === 'api.cloudflare.com') {
				assert.equal(init.headers.Authorization, `Bearer ${cloudflareToken}`);
				return d1(init);
			}
			throw new Error(`Unexpected request to ${url.hostname}`);
		}
	};
}

async function summaryFile(t) {
	const dir = await mkdtemp(join(tmpdir(), 'kofra-dunning-probe-'));
	t.after(() => rm(dir, { recursive: true }));
	return join(dir, 'summary.md');
}

const remaining = (db, ids) =>
	db
		.prepare(
			`SELECT (SELECT COUNT(*) FROM billing_accounts WHERE workspace_id = ?1) +
			(SELECT COUNT(*) FROM billing_lifecycle_jobs WHERE workspace_id = ?1) +
			(SELECT COUNT(*) FROM api_members WHERE workspace_id = ?1) +
			(SELECT COUNT(*) FROM api_workspaces WHERE id = ?1) +
			(SELECT COUNT(*) FROM account_users WHERE id = ?2) +
			(SELECT COUNT(*) FROM account_mail_outbox WHERE to_addr = ?3) AS n`
		)
		.get(ids.workspace, ids.user, ids.email).n;

test('probe records are derived from the run and are synthetic', () => {
	const ids = probeIds('4242:1');
	assert.match(ids.workspace, /^ws_[0-9abcdefghjkmnpqrstvwxyz]{26}$/);
	assert.match(ids.user, /^usr_[0-9abcdefghjkmnpqrstvwxyz]{26}$/);
	assert.match(ids.tenant, /^t_[0-9a-f]{16}$/);
	assert.match(ids.email, /^dunning-probe-[0-9a-f]{20}@example\.com$/);
	assert.equal(ids.clock, 'kofra-dunning-probe-4242-1');
	assert.deepEqual(probeIds('4242:1'), ids);
	assert.notEqual(probeIds('4242:2').workspace, ids.workspace);
	assert.throws(() => probeIds('4242'), /Invalid probe run/);
});

test('the probe subscribes to a plain prepaid plan with the Worker snapshot shape', () => {
	const { snapshot, base, overage, months } = probePlan(environment());
	assert.equal(base, 'price_vault12');
	assert.equal(overage, 'price_overage');
	assert.equal(months, 12);
	// Every field of src/billing/catalog.rs Plan, as serde writes it.
	assert.deepEqual(snapshot, {
		id: 'vault-12m',
		label: 'Vault block',
		setting: 'STRIPE_PRICE_VAULT_12M',
		product: 'vault',
		months: 12,
		capacity_tb: 2,
		cents: 6000,
		minimum_monthly_cents: null,
		first_term: null,
		founders_cap: null
	});
	const missing = { ...priceIds };
	delete missing.STRIPE_PRICE_VAULT_12M;
	assert.throws(
		() => probePlan(environment({ STRIPE_PRICE_IDS: JSON.stringify(missing) })),
		/STRIPE_PRICE_VAULT_12M/
	);
	assert.throws(
		() => probePlan(environment({ KOFRA_BILLING_CATALOG: '{' })),
		/KOFRA_BILLING_CATALOG/
	);
});

test('the probe refuses anything but staging, a test key and billing on', () => {
	assert.ok(runSettings(environment()));
	for (const [extra, message] of [
		[{ KOFRA_ENV: 'production' }, /only against staging/],
		[{ PUBLIC_API_HOST: 'api.kofra.app' }, /staging API host/],
		[{ STRIPE_SECRET_KEY: `sk_live_${'x'.repeat(20)}` }, /test-mode key/],
		[
			{
				STRIPE_SECRET_KEY: `rk_test_${'x'.repeat(20)}`,
				STRIPE_PROBE_KEY: `sk_live_${'y'.repeat(20)}`
			},
			/test-mode key/
		],
		[{ BILLING_ENABLED: 'false' }, /billing is off/],
		[{ STRIPE_WEBHOOK_SECRET: 'nope' }, /STRIPE_WEBHOOK_SECRET/],
		[{ DUNNING_PROBE_RECOVER_RUN: 'x' }, /recover run/]
	])
		assert.throws(() => runSettings(environment(extra)), message);
	assert.equal(allowedRecipient(['owner@kofra.app', '@example.com'], 'A@Example.com'), true);
	assert.equal(allowedRecipient(['owner@kofra.app'], 'a@example.com'), false);
});

test('the Stripe version matches the Worker', () => {
	const worker = readFileSync('workers/kofra-api/src/billing/stripe.rs', 'utf8');
	assert.ok(worker.includes(`"Stripe-Version", "${STRIPE_VERSION}"`));
});

test('Stripe errors name the step and code, never the path or body', async () => {
	const fetch = async () =>
		Response.json(
			{ error: { code: 'resource_missing', message: 'No such customer: cus_secret' } },
			{
				status: 404
			}
		);
	const stripe = stripeClient(stripeKey, fetch, async () => {});
	await assert.rejects(
		stripe('GET', '/customers/cus_secret', null, { label: 'read customer' }),
		(error) =>
			error.message === 'Stripe: read customer failed (HTTP 404, resource_missing)' &&
			!error.message.includes('cus_')
	);
	const refused = stripeClient(
		stripeKey,
		async () => Response.json({}, { status: 403 }),
		async () => {}
	);
	await assert.rejects(
		refused('GET', '/test_helpers/test_clocks', null, { label: 'list test clocks' }),
		/lacks this access/
	);
});

for (const eventTime of ['simulated', 'wall']) {
	test(`one notice per episode, delivered at the hourly run (${eventTime} event time)`, async (t) => {
		const fake = world({ start: Date.UTC(2026, 11, 5, 22, 40), eventTime });
		const lines = [];
		const env = environment({ GITHUB_STEP_SUMMARY: await summaryFile(t) });
		const { summary, steps } = await runDunningProbe(env, {
			fetch: fake.fetch,
			now: fake.now,
			sleep: fake.sleep,
			log: (line) => lines.push(line)
		});
		assert.equal(summary.ok, true);
		assert.equal(
			summary.event_time,
			eventTime === 'simulated' ? 'simulated test-clock time' : 'wall-clock time'
		);
		// One automatic retry in the advance, one manual retry.
		assert.deepEqual(summary.episode_1, {
			payment_failed_events: 3,
			stripe_retry_events: 1,
			manual_retry_events: 1,
			processed: 3,
			notices: 1,
			replay_status: 204
		});
		assert.deepEqual(summary.episode_2, {
			payment_failed_events: 2,
			manual_retry_events: 1,
			processed: 2,
			new_notices: 1
		});
		assert.deepEqual(summary.hourly_run, { notified: 1, outbox: 1, retired_undelivered: 1 });
		// The episodes waited for the hour after 23:00 and finished before midnight.
		assert.equal(summary.tick_at, '2026-12-06T00:00:00Z');
		assert.ok(steps.some((row) => row.step === 'Wait for a full hour'));
		const ids = probeIds('4242:1');
		const jobs = fake.db
			.prepare(
				'SELECT message, notified_at FROM billing_lifecycle_jobs WHERE workspace_id = ?1 ORDER BY due_at'
			)
			.all(ids.workspace);
		assert.deepEqual(
			jobs.map((job) => [job.message !== null, job.notified_at !== null]),
			[
				[false, false],
				[true, true]
			]
		);
		const output = [...lines, await readFile(env.GITHUB_STEP_SUMMARY, 'utf8')].join('\n');
		for (const secret of [
			ids.workspace,
			ids.user,
			ids.email,
			'cus_',
			'sub_',
			'evt_',
			'in_0',
			'pm_',
			'clock_',
			stripeKey,
			webhookSecret,
			cloudflareToken
		])
			assert.ok(!output.includes(secret), `the output must not include ${secret.slice(0, 4)}`);
		assert.match(output, /\| Observed at \(UTC\) \| Step \| Result \| Evidence \|/);

		const cleaned = await cleanupDunningProbe(environment(), {
			fetch: fake.fetch,
			sleep: fake.sleep,
			log: () => {}
		});
		assert.deepEqual(cleaned, { ok: true, runs: 1, stripe_clocks: 1, rows_left: 0 });
		assert.equal(remaining(fake.db, ids), 0);
		assert.equal(fake.clocks.size, 0);
	});
}

test('the probe fails when a retry queues a second notice', async () => {
	const fake = world({ start: Date.UTC(2026, 11, 5, 22, 5), naive: true, eventTime: 'wall' });
	await assert.rejects(
		runDunningProbe(environment(), {
			fetch: fake.fetch,
			now: fake.now,
			sleep: fake.sleep,
			log: () => {}
		}),
		/Episode 1 queued 3 payment-failure notices/
	);
});

test('the probe starts at once when the hour leaves room for the episodes', async () => {
	const start = Date.UTC(2026, 11, 5, 22, 5);
	assert.ok(nextTick(start) - start >= EPISODE_BUDGET_MS);
	const fake = world({ start, retryDays: 30 });
	const { summary, steps } = await runDunningProbe(environment(), {
		fetch: fake.fetch,
		now: fake.now,
		sleep: fake.sleep,
		log: () => {}
	});
	assert.equal(summary.tick_at, '2026-12-05T23:00:00Z');
	assert.ok(!steps.some((row) => row.step === 'Wait for a full hour'));
	// No automatic retry in this account: manual retries make up the count.
	assert.equal(summary.episode_1.stripe_retry_events, 0);
	assert.equal(summary.episode_1.manual_retry_events, 2);
});

test('cleanup erases a recovered run and an empty current run', async () => {
	const fake = world({ start: Date.UTC(2026, 11, 5, 22, 5) });
	const failing = async (input, init) => {
		// Interrupt the first run after the subscription exists.
		if (String(input).includes('/invoices/')) throw new Error('interrupted');
		return fake.fetch(input, init);
	};
	await assert.rejects(
		runDunningProbe(environment({ GITHUB_RUN_ID: '777' }), {
			fetch: failing,
			now: fake.now,
			sleep: fake.sleep,
			log: () => {}
		})
	);
	const ids = probeIds('777:1');
	assert.ok(remaining(fake.db, ids) > 0);
	const lines = [];
	const summary = await cleanupDunningProbe(
		environment({ GITHUB_RUN_ID: '778', DUNNING_PROBE_RECOVER_RUN: '777:1' }),
		{ fetch: fake.fetch, sleep: fake.sleep, log: (line) => lines.push(line) }
	);
	assert.deepEqual(summary, { ok: true, runs: 2, stripe_clocks: 1, rows_left: 0 });
	assert.equal(remaining(fake.db, ids), 0);
	assert.equal(fake.clocks.size, 0);
	assert.ok(
		lines.every((line) => !line.includes(ids.workspace) && !/\b(?:cus|sub|clock)_/.test(line))
	);
});

test('cleanup at a later attempt erases what an earlier attempt left', async () => {
	const fake = world({ start: Date.UTC(2026, 11, 5, 22, 5) });
	const failing = async (input, init) => {
		if (String(input).includes('/invoices/')) throw new Error('interrupted');
		return fake.fetch(input, init);
	};
	await assert.rejects(
		runDunningProbe(environment({ GITHUB_RUN_ID: '779', GITHUB_RUN_ATTEMPT: '1' }), {
			fetch: failing,
			now: fake.now,
			sleep: fake.sleep,
			log: () => {}
		})
	);
	const ids = probeIds('779:1');
	assert.ok(remaining(fake.db, ids) > 0);
	// "Re-run failed jobs" starts the cleanup as attempt 2 with no recover input.
	const summary = await cleanupDunningProbe(
		environment({ GITHUB_RUN_ID: '779', GITHUB_RUN_ATTEMPT: '2' }),
		{ fetch: fake.fetch, sleep: fake.sleep, log: () => {} }
	);
	assert.deepEqual(summary, { ok: true, runs: 2, stripe_clocks: 1, rows_left: 0 });
	assert.equal(remaining(fake.db, ids), 0);
	assert.equal(fake.clocks.size, 0);
});
