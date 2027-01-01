import { test } from 'node:test';
import assert from 'node:assert/strict';
import { billingSettings } from '../../../../test/fixtures/billing.mjs';
import {
	assertion,
	billingVariables,
	checkoutUrl,
	FIXTURE_ERRORS,
	FIXTURE_TIME,
	stripe,
	withBillingWorker
} from './checkout-guard.mjs';

const MINUTE = 60;
const HOUR = 60 * MINUTE;
const DAY = 24 * HOUR;
const prices = JSON.parse(billingSettings.STRIPE_PRICE_IDS);
const now = () => Math.floor(Date.now() / 1000);
const failure = () => new Response(null, { status: 500 });

// Like Stripe, a known key repeats its first answer for a day, errors included.
function fakeStripe() {
	const base = stripe({ ...prices, STRIPE_METER_DOWNLOAD: billingSettings.STRIPE_METER_DOWNLOAD });
	const keys = new Map();
	const remote = {
		calls: base.calls,
		keys,
		customers: [],
		sessions: [],
		tries: [],
		// What happens to the next new customer request: 'failed' makes none, 'lost' makes one.
		faults: [],
		searchable: () => true,
		pageSize: 100,
		beforePage: async () => {},
		refuse: () => false,
		add(workspace) {
			const customer = {
				id: `cus_${remote.customers.length + 1}`,
				livemode: false,
				created: now(),
				metadata: workspace ? { kofra_workspace: workspace } : {}
			};
			remote.customers.unshift(customer);
			return customer;
		},
		async handler(request) {
			const { origin, pathname, searchParams } = new URL(request.url);
			const call = `${request.method} ${pathname}`;
			if (await remote.refuse(call)) return failure();
			const known = /^\/v1\/(customers|checkout\/sessions)(\/|$)/.test(pathname);
			if (origin !== 'https://api.stripe.com' || !known) return base.handler(request);
			base.calls.push(`${request.method} ${origin}${pathname}`);
			if (call === 'GET /v1/customers/search') {
				const data = remote.customers.filter(
					(one) =>
						remote.searchable(one) &&
						one.metadata.kofra_workspace &&
						searchParams.get('query').includes(`'${one.metadata.kofra_workspace}'`)
				);
				return Response.json({ data, has_more: false });
			}
			if (call === 'GET /v1/customers') {
				await remote.beforePage();
				const since = Number(searchParams.get('created[gte]'));
				const after = searchParams.get('starting_after');
				const listed = remote.customers.filter(({ created }) => created >= since);
				const from = after ? listed.findIndex(({ id }) => id === after) + 1 : 0;
				const data = listed.slice(from, from + remote.pageSize);
				return Response.json({ data, has_more: from + data.length < listed.length });
			}
			if (call === 'GET /v1/checkout/sessions') {
				const customer = searchParams.get('customer');
				const data = remote.sessions.filter((one) => one.customer === customer);
				return Response.json({ data, has_more: false });
			}
			const form = new URLSearchParams(await request.text());
			if (call === 'POST /v1/checkout/sessions') {
				const expires = Number(form.get('expires_at')) - now();
				if (expires < 30 * MINUTE || expires > DAY) return new Response(null, { status: 400 });
				const session = {
					id: `cs_test_${remote.sessions.length + 1}`,
					livemode: false,
					status: 'open',
					customer: form.get('customer'),
					subscription: null,
					client_reference_id: form.get('client_reference_id'),
					metadata: { kofra_attempt: form.get('metadata[kofra_attempt]') },
					url: checkoutUrl
				};
				remote.sessions.push(session);
				return Response.json(session);
			}
			if (call !== 'POST /v1/customers') {
				assert.equal(request.method, 'POST');
				const found = remote.customers.find(({ id }) => pathname === `/v1/customers/${id}`);
				return Response.json({
					...found,
					invoice_settings: { footer: form.get('invoice_settings[footer]') }
				});
			}
			const key = request.headers.get('Idempotency-Key');
			assert.ok(key, 'a customer is never created without a key');
			remote.tries.push(key);
			const saved = keys.get(key);
			if (saved && saved.at > now() - DAY)
				return saved.customer ? Response.json(saved.customer) : failure();
			const fault = remote.faults.shift();
			const customer =
				fault === 'failed' ? undefined : remote.add(form.get('metadata[kofra_workspace]'));
			keys.set(key, { at: now(), customer: fault ? undefined : customer });
			return fault ? failure() : Response.json(customer);
		}
	};
	return remote;
}

async function withBuyer(t, run, settings) {
	const remote = fakeStripe();
	const options = { outbound: remote, fixtureClock: true, settings };
	return await withBillingWorker(options, async ({ mf, db }) => {
		const at = Date.now();
		t.mock.timers.enable({ apis: ['Date'], now: at });
		try {
			await db.batch(
				['buyer', 'rival'].flatMap((name, i) => [
					db
						.prepare(
							`INSERT INTO account_users
							   (id, email, email_key, name, password_hash, email_verified_at, created_at, updated_at)
							 VALUES (?1, ?2, ?2, 'Fixture', 'x', ?3, ?3, ?3)`
						)
						.bind(`usr_${name}`, `${name}${'@'}example.com`, at),
					db
						.prepare(
							`INSERT INTO api_workspaces (id, tenant_id, state, created_at)
							 VALUES (?1, ?2, 'active', ?3)`
						)
						.bind(`ws_${name}`, `t_${String(5 + i).repeat(16)}`, at),
					db
						.prepare(
							`INSERT INTO api_members (workspace_id, user_id, role, status, created_at)
							 VALUES (?1, ?2, 'owner', 'active', ?3)`
						)
						.bind(`ws_${name}`, `usr_${name}`, at)
				])
			);
			const call = async (method, route, body, name = 'buyer') => {
				const response = await mf.dispatchFetch(`http://console.invalid/billing/v1/${route}`, {
					method,
					headers: {
						[FIXTURE_TIME]: String(Date.now()),
						Authorization: `Bearer ${assertion(`ws_${name}`, `usr_${name}`)}`
					},
					body: body && JSON.stringify(body)
				});
				const text = await response.text();
				return { status: response.status, json: text ? JSON.parse(text) : null };
			};
			const { json: state } = await call('GET', 'state');
			const customers = () =>
				remote.customers.filter(({ metadata }) => metadata.kofra_workspace === 'ws_buyer');
			const checkout = async (name) => {
				const choice = {
					plan: state.preferred_plan,
					auto_renew_consent: true,
					terms_revision: state.terms.revision,
					start_now: true,
					tax_region: 'other'
				};
				return (await call('POST', 'checkout', choice, name)).status;
			};
			const person = {
				remote,
				customers,
				checkout,
				async logged(line) {
					const response = await mf.dispatchFetch(`http://console.invalid${FIXTURE_ERRORS}`);
					const errors = await response.json();
					assert.deepEqual(
						errors.map(({ message }) => message),
						[line]
					);
				},
				// Moves the clock of both sides. Any request carries it into the Worker.
				async wait(seconds) {
					t.mock.timers.tick(seconds * 1000);
					await call('GET', 'state');
				},
				async bought() {
					assert.equal(await checkout(), 200, remote.calls.slice(-6).join('\n'));
					await this.boughtOnce();
				},
				async boughtOnce() {
					assert.equal(customers().length, 1, 'one customer for the workspace');
					assert.equal(remote.sessions.length, 1, 'one checkout to pay');
					const row = await db
						.prepare(
							"SELECT customer_id, attempt_id FROM billing_accounts WHERE workspace_id = 'ws_buyer'"
						)
						.first();
					assert.deepEqual(row, {
						customer_id: customers()[0].id,
						attempt_id: remote.sessions[0].metadata.kofra_attempt
					});
					assert.equal(remote.sessions[0].customer, row.customer_id);
				}
			};
			await run(person);
		} finally {
			t.mock.timers.reset();
		}
	});
}

const DUPLICATES = 'billing: checkout stopped; a workspace has more than one Stripe customer';
const TOO_MANY = 'billing: checkout stopped; too many recent Stripe customers to check';

export function customerRetries(options) {
	test('checkout after Stripe failed to create the customer', options, async (t) => {
		for (const [label, delay] of [
			['10 minutes', 10 * MINUTE],
			['30 minutes', 30 * MINUTE],
			['22.5 hours', 22.5 * HOUR],
			['23 hours', 23 * HOUR],
			['23 hours and 10 minutes', 23 * HOUR + 10 * MINUTE],
			['25 hours', 25 * HOUR]
		])
			for (const fault of ['failed', 'lost'])
				await t.test(`opens ${label} after the request was ${fault}`, (t) =>
					withBuyer(t, async (person) => {
						person.remote.faults.push(fault);
						assert.equal(await person.checkout(), 503);
						assert.equal(await person.checkout(), 503, 'Stripe repeats the error');
						assert.equal(new Set(person.remote.tries).size, 1, 'an early retry keeps its key');
						await person.wait(delay);
						await person.bought();
					})
				);

		await t.test('opens after two failures', (t) =>
			withBuyer(t, async (person) => {
				person.remote.faults.push('failed', 'failed');
				assert.equal(await person.checkout(), 503);
				await person.wait(10 * MINUTE);
				assert.equal(await person.checkout(), 503);
				await person.wait(10 * MINUTE);
				await person.bought();
			})
		);

		await t.test('creates no customer just before the key changes', (t) =>
			withBuyer(t, async (person) => {
				person.remote.faults.push('failed');
				assert.equal(await person.checkout(), 503);
				await person.wait(9 * MINUTE);
				assert.equal(await person.checkout(), 503);
				assert.equal(person.remote.tries.length, 1);
				// The first request finishes at Stripe after all.
				person.remote.add('ws_buyer');
				await person.bought();
				assert.equal(person.remote.tries.length, 1);
			})
		);

		await t.test('finds the customer behind newer ones', (t) =>
			withBuyer(t, async (person) => {
				person.remote.pageSize = 2;
				person.remote.faults.push('lost');
				assert.equal(await person.checkout(), 503);
				for (let i = 0; i < 5; i++) person.remote.add();
				await person.wait(10 * MINUTE);
				await person.bought();
			})
		);

		await t.test('stays closed when not every recent customer can be checked', (t) =>
			withBuyer(t, async (person) => {
				person.remote.pageSize = 1;
				person.remote.faults.push('lost');
				assert.equal(await person.checkout(), 503);
				for (let i = 0; i < 10; i++) person.remote.add();
				await person.wait(10 * MINUTE);
				assert.equal(await person.checkout(), 503);
				assert.equal(person.customers().length, 1);
				await person.logged(TOO_MANY);
			})
		);

		await t.test('stays closed when the list shows two customers for the workspace', (t) =>
			withBuyer(t, async (person) => {
				person.remote.faults.push('lost');
				assert.equal(await person.checkout(), 503);
				person.remote.add('ws_buyer');
				await person.wait(10 * MINUTE);
				assert.equal(await person.checkout(), 503);
				assert.equal(person.remote.tries.length, 1);
				await person.logged(DUPLICATES);
			})
		);

		for (const [label, delay] of [
			['30 minutes', 30 * MINUTE],
			['23 hours', 23 * HOUR]
		])
			await t.test(`keeps the last Founders place for a retry after ${label}`, (t) => {
				const policy = JSON.parse(billingVariables().KOFRA_BILLING_POLICY);
				policy.PLANS[0].FOUNDERS_LIMIT = 1;
				const run = async (person) => {
					person.remote.faults.push('failed');
					assert.equal(await person.checkout(), 503);
					await person.wait(delay);
					// Another workspace asks for the place while the new attempt begins, which then fails.
					const rival = [];
					let asked = false;
					person.remote.refuse = async (call) => {
						if (asked || !call.startsWith('GET /v1/prices/')) return false;
						asked = true;
						rival.push(await person.checkout('rival'));
						return true;
					};
					assert.equal(await person.checkout(), 503);
					rival.push(await person.checkout('rival'));
					assert.deepEqual(rival, [409, 409], 'the only place is held');
					await person.bought();
				};
				return withBuyer(t, run, { KOFRA_BILLING_POLICY: JSON.stringify(policy) });
			});

		await t.test('finds a late customer that search does not show yet', (t) =>
			withBuyer(t, async (person) => {
				person.remote.faults.push('failed', 'lost');
				assert.equal(await person.checkout(), 503);
				await person.wait(22.5 * HOUR);
				assert.equal(await person.checkout(), 503);
				person.remote.searchable = ({ created }) => created < now() - HOUR;
				await person.wait(35 * MINUTE);
				await person.bought();
			})
		);

		await t.test('a slow scan makes no customer after another retry made one', (t) =>
			withBuyer(t, async (person) => {
				person.remote.faults.push('failed');
				assert.equal(await person.checkout(), 503);
				for (let i = 0; i < 201; i++) person.remote.add();
				await person.wait(17 * MINUTE + 50);
				let pages = 0;
				person.remote.beforePage = async () => {
					if (++pages > 3) return;
					await person.wait(45);
					if (pages === 3) assert.equal(await person.checkout(), 200);
				};
				assert.equal(await person.checkout(), 503);
				assert.equal(new Set(person.remote.tries).size, 2, 'the slow scan sends no request');
				await person.boughtOnce();
			})
		);

		await t.test('a scan that ends after its window makes no customer', (t) =>
			withBuyer(t, async (person) => {
				person.remote.faults.push('failed');
				assert.equal(await person.checkout(), 503);
				await person.wait(17 * MINUTE + 50);
				person.remote.beforePage = () => person.wait(45);
				assert.equal(await person.checkout(), 503);
				assert.equal(person.remote.tries.length, 1);
				person.remote.beforePage = async () => {};
				await person.wait(2 * MINUTE);
				await person.bought();
			})
		);

		await t.test('a scan that outlives its reservation makes no customer', (t) =>
			withBuyer(t, async (person) => {
				person.remote.faults.push('failed');
				assert.equal(await person.checkout(), 503);
				await person.wait(10 * MINUTE);
				person.remote.beforePage = () => person.wait(61);
				assert.equal(await person.checkout(), 503);
				assert.equal(person.remote.tries.length, 1);
				person.remote.beforePage = async () => {};
				await person.bought();
			})
		);

		const afterADay = (name, run) =>
			t.test(`after 23 hours, ${name}`, (t) =>
				withBuyer(t, async (person) => {
					person.remote.faults.push('failed');
					assert.equal(await person.checkout(), 503);
					await person.wait(23 * HOUR + 10 * MINUTE);
					await run(person);
				})
			);

		await afterADay('a second failure is retried ten minutes later', async (person) => {
			person.remote.faults.push('failed');
			assert.equal(await person.checkout(), 503);
			assert.equal(await person.checkout(), 503, 'Stripe repeats the error');
			assert.equal(new Set(person.remote.tries).size, 2, 'an early retry keeps its key');
			await person.wait(10 * MINUTE);
			await person.bought();
		});

		await afterADay(
			'an error before the new attempt does not bring the old key back',
			async (person) => {
				person.remote.refuse = (call) => call.startsWith('GET /v1/prices/');
				assert.equal(await person.checkout(), 503);
				person.remote.refuse = () => false;
				await person.bought();
			}
		);

		await afterADay('two customers for the workspace keep it closed', async (person) => {
			person.remote.add('ws_buyer');
			person.remote.add('ws_buyer');
			assert.equal(await person.checkout(), 503);
			assert.equal(person.remote.tries.length, 1);
			assert.equal(person.remote.sessions.length, 0);
			await person.logged(DUPLICATES);
		});

		await afterADay('a list that cannot be read to its end keeps it closed', async (person) => {
			person.remote.pageSize = 1;
			for (let i = 0; i < 11; i++) person.remote.add();
			assert.equal(await person.checkout(), 503);
			assert.equal(person.remote.tries.length, 1);
			await person.logged(TOO_MANY);
		});

		await afterADay('a slow scan makes nothing after another retry bought', async (person) => {
			let scans = 0;
			person.remote.beforePage = async () => {
				if (++scans > 1) return;
				await person.wait(61);
				assert.equal(await person.checkout(), 200);
			};
			assert.equal(await person.checkout(), 503);
			assert.equal(person.remote.tries.length, 2);
			await person.boughtOnce();
		});

		// Stripe may have made a session that is still payable, so no other one is made for an hour.
		for (const [label, delays] of [
			['10 minutes', [[10 * MINUTE, 200]]],
			[
				'61 minutes, and not from 25 minutes on',
				[
					[25 * MINUTE, 409],
					[35 * MINUTE, 409],
					[MINUTE, 200]
				]
			]
		])
			await t.test(`an interruption after saving the customer clears after ${label}`, (t) =>
				withBuyer(t, async (person) => {
					person.remote.refuse = (call) => call.startsWith('POST /v1/customers/');
					assert.equal(await person.checkout(), 503);
					person.remote.refuse = () => false;
					for (const [delay, status] of delays) {
						await person.wait(delay);
						assert.equal(person.remote.sessions.length, 0);
						assert.equal(await person.checkout(), status);
					}
					await person.boughtOnce();
				})
			);
	});
}
