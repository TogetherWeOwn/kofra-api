import { test } from 'node:test';
import assert from 'node:assert/strict';
import { createHmac } from 'node:crypto';
import { billingSettings } from '../../../../test/fixtures/billing.mjs';
import { assertion, FIXTURE_TIME, withBillingWorker } from './checkout-guard.mjs';

const MINUTE = 60;
const HOUR = 60 * MINUTE;
const DAY = 24 * HOUR;
const START = Date.UTC(2027, 0, 15, 13) / 1000;
const YEAR_CENTS = 6000;
// For tests that wait until the Worker makes a certain Stripe call.
const HELD = { timeout: 60_000 };
const PRICES = JSON.parse(billingSettings.STRIPE_PRICE_IDS);
const PLAN_PRICE = PRICES.STRIPE_PRICE_PLAN_12M;
const OVERAGE_PRICE = PRICES.STRIPE_PRICE_DOWNLOAD_OVERAGE;

const storage = (request) => {
	const url = new URL(request.url);
	const [, tenant, route = ''] = /^\/v1\/tenants\/(t_[0-9a-f]{16})(\/.*)?$/.exec(url.pathname);
	const limit = 1e12;
	if (route === '/usage')
		return Response.json({
			as_of_ms: START * 1000,
			stored_bytes: 0,
			object_count: 0,
			storage_limit_bytes: limit,
			upload_24h: null,
			downloads: null,
			open_uploads: null
		});
	if (route === '/usage/days') {
		const day = new Date(Date.parse(url.searchParams.get('after_day')) + DAY * 1000);
		return Response.json({
			items: [
				{
					day: day.toISOString().slice(0, 10),
					status: 'final',
					requests_approx: 0,
					peak_stored_bytes: 0,
					uploaded_bytes: 0,
					downloaded_bytes: 0
				}
			],
			next: null
		});
	}
	assert.equal(route, '');
	return Response.json({
		id: tenant,
		state: 'active',
		access: 'full',
		created_at_ms: START * 1000,
		limits: {
			storage_bytes: limit,
			upload_24h_bytes: null,
			download_allowance_bytes: null,
			active_keys: 20
		},
		suspension: null,
		deletion: null
	});
};

// Like Stripe, a POST with a known key repeats its first answer for a day, refuses other
// fields, and refuses to overlap with itself. Everything else that arrives takes effect.
function fakeStripe() {
	const stripe = {
		clock: START,
		customers: [],
		sessions: [],
		subscriptions: [],
		posts: [],
		unexpected: [],
		fault: () => undefined,
		before: async () => {}
	};
	const keys = new Map();
	const find = (list, id) => list.find((one) => one.id === id);
	const price = (id, unit_amount_decimal, recurring) => ({
		id,
		active: true,
		livemode: false,
		currency: 'usd',
		product: 'prod_fixture',
		billing_scheme: 'per_unit',
		unit_amount: null,
		unit_amount_decimal,
		transform_quantity: null,
		tax_behavior: 'exclusive',
		recurring: { interval_count: 1, meter: null, ...recurring }
	});
	const prices = [
		price(PLAN_PRICE, String(YEAR_CENTS), { interval: 'year', usage_type: 'licensed' }),
		price(OVERAGE_PRICE, '0.001', {
			interval: 'month',
			usage_type: 'metered',
			meter: billingSettings.STRIPE_METER_DOWNLOAD
		})
	];
	const session = (one) => ({
		...one,
		status: one.status === 'open' && stripe.clock >= one.expires_at ? 'expired' : one.status
	});
	const list = (data) => ({ data, has_more: false });
	const item = (id, meter, days, quantity) => ({
		price: { id, unit_amount: YEAR_CENTS, recurring: { meter } },
		quantity,
		current_period_start: START,
		current_period_end: START + days * DAY
	});
	const routes = [
		[/^GET \/prices\/(\w+)$/, (id) => find(prices, id)],
		[
			/^GET \/customers\/search$/,
			(_, query) =>
				list(stripe.customers.filter(({ workspace }) => query.get('query').includes(workspace)))
		],
		[
			/^GET \/customers$/,
			(_, query) =>
				list(stripe.customers.filter(({ created }) => created >= Number(query.get('created[gte]'))))
		],
		[
			/^POST \/customers$/,
			(_, form) => {
				const workspace = form.get('metadata[kofra_workspace]');
				const id = `cus_${workspace.slice(3)}${stripe.customers.length}`;
				stripe.customers.push({
					id,
					livemode: false,
					workspace,
					created: stripe.clock,
					metadata: { kofra_workspace: workspace }
				});
				return stripe.customers.at(-1);
			}
		],
		[
			/^POST \/customers\/(cus_\w+)$/,
			(id, form) => ({
				...find(stripe.customers, id),
				invoice_settings: { footer: form.get('invoice_settings[footer]') }
			})
		],
		[
			/^GET \/checkout\/sessions$/,
			(_, query) =>
				list(
					stripe.sessions
						.filter(
							({ customer, created }) =>
								customer === query.get('customer') && created >= Number(query.get('created[gte]'))
						)
						.map(session)
				)
		],
		[/^GET \/checkout\/sessions\/(\w+)$/, (id) => session(find(stripe.sessions, id))],
		[
			/^POST \/checkout\/sessions$/,
			(_, form) => {
				const id = `cs_test_${stripe.sessions.length}`;
				stripe.sessions.push({
					id,
					livemode: false,
					status: 'open',
					created: stripe.clock,
					expires_at: Number(form.get('expires_at')),
					customer: form.get('customer'),
					subscription: null,
					client_reference_id: form.get('client_reference_id'),
					metadata: { kofra_attempt: form.get('metadata[kofra_attempt]') },
					submitted: [...form].filter(([field]) => field.startsWith('line_items')),
					url: `https://checkout.stripe.com/c/pay/${id}`
				});
				return session(stripe.sessions.at(-1));
			}
		],
		[/^GET \/subscriptions\/(sub_\w+)$/, (id) => find(stripe.subscriptions, id)],
		[
			/^POST \/subscription_items$/,
			(_, form) => {
				const { items } = find(stripe.subscriptions, form.get('subscription'));
				items.data.push(item(form.get('price'), billingSettings.STRIPE_METER_DOWNLOAD, 31));
				return items.data.at(-1);
			}
		]
	];
	stripe.pay = (customer) => {
		const open = stripe.sessions.filter(
			(one) => one.customer === customer && session(one).status === 'open'
		);
		assert.equal(open.length, 1, `${customer} can pay once`);
		const id = `sub_${customer.slice(4)}`;
		Object.assign(open[0], { status: 'complete', subscription: id });
		stripe.subscriptions.push({
			id,
			customer,
			livemode: false,
			status: 'active',
			default_payment_method: null,
			collection_method: 'charge_automatically',
			ended_at: null,
			cancel_at: null,
			start_date: START,
			cancel_at_period_end: false,
			latest_invoice: {
				id: `in_${customer.slice(4)}`,
				status: 'paid',
				amount_paid: YEAR_CENTS,
				collection_method: 'charge_automatically',
				lines: {
					data: [
						{
							amount: YEAR_CENTS,
							period: { start: START, end: START + 365 * DAY },
							pricing: { price_details: { price: PLAN_PRICE } }
						}
					]
				},
				payments: list([
					{ status: 'paid', amount_paid: YEAR_CENTS, payment: { type: 'payment_intent' } }
				]),
				total_taxes: []
			},
			items: list([item(PLAN_PRICE, null, 365, 1)])
		});
		return { session: open[0], subscription: stripe.subscriptions.at(-1) };
	};
	stripe.handler = async (request) => {
		const { origin, pathname, searchParams } = new URL(request.url);
		const call = `${request.method} ${pathname.replace(/^\/v1/, '')}`;
		const body = await request.text();
		const key = request.headers.get('Idempotency-Key');
		const [match, answer] =
			routes.map(([route, run]) => [route.exec(call), run]).find(([found]) => found) ?? [];
		if (origin !== 'https://api.stripe.com' || !match) {
			stripe.unexpected.push(`${request.method} ${origin}${pathname}`);
			return new Response(null, { status: 500 });
		}
		if (request.method === 'POST') stripe.posts.push({ call, key });
		const known = key && keys.get(key);
		if (known && stripe.clock < known.at + DAY) {
			if (known.body !== body) stripe.unexpected.push(`${key} was reused for other fields`);
			const headers = { 'Idempotent-Replayed': 'true' };
			if (known.failed) return new Response(null, { status: 500, headers });
			return known.answer
				? Response.json(known.answer, { headers })
				: Response.json({ error: { type: 'idempotency_error' } }, { status: 409 });
		}
		const record = { at: stripe.clock, body };
		if (key) keys.set(key, record);
		const fault = stripe.fault(call, body);
		if (fault === 'refused') {
			keys.delete(key);
			return new Response(null, { status: 500 });
		}
		if (fault === 'failed') {
			record.failed = true;
			return new Response(null, { status: 500 });
		}
		await stripe.before(call, body);
		record.answer = answer(
			match[1],
			request.method === 'GET' ? searchParams : new URLSearchParams(body)
		);
		return fault === 'lost' ? new Response(null, { status: 500 }) : Response.json(record.answer);
	};
	return stripe;
}

const times = (n, run) => Promise.all(Array.from({ length: n }, (_, i) => run(i)));

export function checkoutRetries(options) {
	test('overlapping and repeated purchases charge each account once', options, async (t) => {
		const stripe = fakeStripe();
		await withBillingWorker(
			{
				outbound: { handler: (request) => stripe.handler(request) },
				plane: storage,
				fixtureClock: true
			},
			async ({ mf, db }) => {
				const statement = (sql, ...values) => db.prepare(sql).bind(...values);
				const rows = async (sql, ...values) => (await statement(sql, ...values).all()).results;
				let accounts = 0;
				const open = async (...names) => {
					await db.batch(
						names.flatMap((name) => [
							statement(
								`INSERT INTO account_users
						   (id, email, email_key, name, password_hash, email_verified_at, created_at, updated_at)
						 VALUES (?1, ?2, ?2, 'Fixture', 'x', 1, 1, 1)`,
								`usr_${name}`,
								`${name}${'@'}example.com`
							),
							statement(
								"INSERT INTO api_workspaces (id, tenant_id, state, created_at) VALUES (?1, ?2, 'active', 1)",
								`ws_${name}`,
								`t_${(++accounts).toString(16).padStart(16, '0')}`
							),
							statement(
								`INSERT INTO api_members (workspace_id, user_id, role, status, created_at)
						 VALUES (?1, ?2, 'owner', 'active', 1)`,
								`ws_${name}`,
								`usr_${name}`
							)
						])
					);
					return names;
				};
				const reset = () => {
					stripe.clock += 2 * DAY;
					stripe.fault = () => undefined;
					stripe.before = async () => {};
				};
				const call = async (method, route, name, body) => {
					const response = await mf.dispatchFetch(`http://console.invalid/billing/v1/${route}`, {
						method,
						headers: {
							[FIXTURE_TIME]: String(stripe.clock * 1000),
							Authorization: `Bearer ${assertion(`ws_${name}`, `usr_${name}`, stripe.clock * 1000)}`
						},
						body: body && JSON.stringify(body)
					});
					const text = await response.text();
					return { status: response.status, json: text ? JSON.parse(text) : null };
				};
				const [reader] = await open('reader');
				const { json: state } = await call('GET', 'state', reader);
				const buy = (name) =>
					call('POST', 'checkout', name, {
						plan: state.preferred_plan,
						auto_renew_consent: true,
						terms_revision: state.terms.revision,
						start_now: true,
						tax_region: 'other'
					});
				const customers = (name) =>
					stripe.customers.filter(({ workspace }) => workspace === `ws_${name}`);
				const sessions = (name) =>
					stripe.sessions.filter(({ client_reference_id }) => client_reference_id === `ws_${name}`);
				const payable = (name) =>
					sessions(name).filter((one) => one.status === 'open' && stripe.clock < one.expires_at);
				const boughtOnce = async (name, answer) => {
					assert.equal(answer.status, 200, `${name}: ${JSON.stringify(answer.json)}`);
					assert.equal(customers(name).length, 1, `${name} has one Stripe customer`);
					const [session, ...more] = payable(name);
					assert.deepEqual(more, [], `${name} has one payable session`);
					assert.deepEqual(answer.json, { url: session.url }, `${name} is sent to its own session`);
					assert.deepEqual(
						session.submitted,
						[
							['line_items[0][price]', PLAN_PRICE],
							['line_items[0][quantity]', '1']
						],
						`${name} is charged for one plan`
					);
					const [account] = await rows(
						`SELECT customer_id, attempt_id, lease_token,
				   (SELECT count(*) FROM billing_checkout_consent AS c
				    WHERE c.workspace_id = a.workspace_id AND c.attempt_id = a.attempt_id) AS consents
				 FROM billing_accounts AS a WHERE workspace_id = ?1`,
						`ws_${name}`
					);
					assert.deepEqual(account, {
						customer_id: customers(name)[0].id,
						attempt_id: session.metadata.kofra_attempt,
						lease_token: null,
						consents: 1
					});
				};

				await t.test('several accounts each send several requests at once', async () => {
					const names = await open('one', 'two', 'three');
					const answers = await times(12, async (i) => ({
						name: names[i % names.length],
						...(await buy(names[i % names.length]))
					}));
					for (const { name, status, json } of answers)
						assert.ok(
							status === 200 || status === 503,
							`${name}: ${status} ${JSON.stringify(json)}`
						);
					for (const name of names) {
						const won = answers.filter((answer) => answer.name === name && answer.status === 200);
						assert.ok(won.length > 0, `${name} got through`);
						for (const answer of won) await boughtOnce(name, answer);
						await boughtOnce(name, await buy(name));
						assert.equal(sessions(name).length, 1);
					}
				});

				await t.test('a purchase waiting on Stripe blocks its own account only', HELD, async () => {
					reset();
					const [slow, other] = await open('slow', 'other');
					const reached = Promise.withResolvers();
					const release = Promise.withResolvers();
					stripe.before = async (call, body) => {
						if (call !== 'POST /customers' || !body.includes('ws_slow')) return;
						reached.resolve();
						await release.promise;
					};
					const first = buy(slow);
					await reached.promise;
					const calls = stripe.posts.length;
					for (const { status } of await times(4, () => buy(slow))) assert.equal(status, 503);
					assert.equal(stripe.posts.length, calls, 'a refused request reaches no Stripe write');
					await boughtOnce(other, await buy(other));
					release.resolve();
					await boughtOnce(slow, await first);
					await boughtOnce(slow, await buy(slow));
				});

				await t.test(
					'a request that outlives its reservation cannot finish a second one',
					HELD,
					async () => {
						reset();
						const [name] = await open('stalled');
						const reached = Promise.withResolvers();
						const release = Promise.withResolvers();
						stripe.before = async (call) => {
							if (call !== 'POST /checkout/sessions') return;
							reached.resolve();
							await release.promise;
						};
						const first = buy(name);
						await reached.promise;
						stripe.clock += 61;
						assert.equal((await buy(name)).status, 503, 'Stripe is still working on the same key');
						release.resolve();
						assert.equal(
							(await first).status,
							503,
							'the late answer no longer holds the reservation'
						);
						await boughtOnce(name, await buy(name));
						assert.equal(sessions(name).length, 1);
					}
				);

				// While Stripe may still hold an open session that cannot be found, no other one is made.
				const delays = [
					{ label: 'at once', delay: 0 },
					{ label: 'after 30 minutes', delay: 30 * MINUTE, blocked: true },
					{ label: 'after 2 hours', delay: 2 * HOUR }
				];
				const cases = ['POST /customers', 'POST /checkout/sessions'].flatMap((write) =>
					['refused', 'lost'].flatMap((fault) => delays.map((one) => ({ write, fault, ...one })))
				);
				cases.push({
					write: 'POST /customers',
					fault: 'lost',
					label: 'after a day',
					delay: DAY + HOUR
				});
				for (const [i, { write, fault, label, delay, blocked }] of cases.entries())
					await t.test(`retried ${label}: ${write} is ${fault}`, async () => {
						reset();
						const names = await open(`fault${i}a`, `fault${i}b`);
						const failed = new Set();
						stripe.fault = (call, body) => {
							if (call !== write) return undefined;
							failed.add(names.find((name) => body.includes(`ws_${name}`)));
							return fault;
						};
						for (const { status } of await times(2, (n) => buy(names[n])))
							assert.equal(status, 503);
						assert.deepEqual([...failed].sort(), names, 'both accounts hit the failure');
						const made = names.map((name) => sessions(name).length);
						stripe.fault = () => undefined;
						stripe.clock += delay;
						await times(6, (n) => buy(names[n % 2]));
						stripe.clock += MINUTE;
						if (blocked && write === 'POST /checkout/sessions' && !made[0]) {
							for (const name of names) assert.equal((await buy(name)).status, 409);
							assert.deepEqual(
								names.map((name) => sessions(name).length),
								[0, 0]
							);
							stripe.clock += HOUR;
						}
						for (const name of names) await boughtOnce(name, await buy(name));
					});

				let events = 0;
				const event = (type, object) => ({
					id: `evt_${++events}`,
					created: stripe.clock,
					livemode: false,
					type,
					data: { object }
				});
				const deliver = async (body) => {
					const raw = JSON.stringify(body);
					const tag = createHmac('sha256', billingSettings.STRIPE_WEBHOOK_SECRET)
						.update(`${stripe.clock}.${raw}`)
						.digest('hex');
					const response = await mf.dispatchFetch('http://console.invalid/billing/v1/webhook', {
						method: 'POST',
						headers: {
							[FIXTURE_TIME]: String(stripe.clock * 1000),
							'Stripe-Signature': `t=${stripe.clock},v1=${tag}`
						},
						body: raw
					});
					await response.arrayBuffer();
					return response.status;
				};
				// Stripe sends an event again until it is accepted, and may repeat one that was.
				const deliverAll = async (bodies) => {
					let waiting = bodies.flatMap((body) => [body, body, body]);
					for (let round = 0; waiting.length; round++) {
						assert.ok(round < 20, 'every event is accepted in the end');
						const answers = await times(waiting.length, (i) => deliver(waiting[i]));
						assert.ok(answers.every((status) => status === 204 || status === 503));
						waiting = waiting.filter((_, i) => answers[i] !== 204);
					}
					for (const body of bodies) assert.equal(await deliver(body), 204);
				};
				const completed = (name) => {
					const { session, subscription } = stripe.pay(customers(name)[0].id);
					return {
						name,
						subscription,
						events: [
							event('checkout.session.completed', session),
							event('invoice.paid', {
								id: subscription.latest_invoice.id,
								customer: subscription.customer,
								subscription: subscription.id
							})
						]
					};
				};
				const billed = async (name) => {
					const [account] = await rows(
						`SELECT status, subscription_id, payment_failed_at, payment_verified, ever_billed
				 FROM billing_accounts WHERE workspace_id = ?1`,
						`ws_${name}`
					);
					const periods = await rows(
						`SELECT subscription_id, start_at, end_at FROM billing_usage_periods WHERE workspace_id = ?1`,
						`ws_${name}`
					);
					const notices = await rows(
						'SELECT kind FROM billing_lifecycle_jobs WHERE workspace_id = ?1 ORDER BY kind',
						`ws_${name}`
					);
					return { account, periods, notices: notices.map(({ kind }) => kind) };
				};

				// The event arrives again while the request for the download price still runs.
				const overlap = async (body, wait) => {
					const reached = Promise.withResolvers();
					const release = Promise.withResolvers();
					let held = false;
					stripe.before = async (call) => {
						if (call !== 'POST /subscription_items' || held) return;
						held = true;
						reached.resolve();
						await release.promise;
					};
					const first = deliver(body);
					await reached.promise;
					stripe.clock += wait;
					await deliver(body);
					release.resolve();
					await first;
				};
				const metersOnce = async ({ name, subscription, events: sent }) => {
					await deliverAll(sent);
					assert.deepEqual(
						subscription.items.data.map(({ price }) => price.id),
						[PLAN_PRICE, OVERAGE_PRICE]
					);
					const { status, capacity_status } = (await call('GET', 'state', name)).json;
					assert.deepEqual([status, capacity_status], ['active', 'paid']);
				};

				for (const [name, wait, title] of [
					['overtaken', 61, 'a payment that outlives its reservation meters downloads once'],
					[
						'overtaken_late',
						23 * HOUR,
						'a payment that stays unanswered for hours meters downloads once'
					]
				])
					await t.test(title, HELD, async () => {
						reset();
						await open(name);
						await boughtOnce(name, await buy(name));
						const paid = completed(name);
						await overlap(paid.events[0], wait);
						await metersOnce(paid);
					});

				const failedOnce = async (name) => {
					reset();
					await open(name);
					await boughtOnce(name, await buy(name));
					const paid = completed(name);
					let calls = 0;
					stripe.fault = (call) =>
						call === 'POST /subscription_items' && !calls++ ? 'failed' : undefined;
					assert.equal(await deliver(paid.events[0]), 503);
					return paid;
				};

				await t.test(
					'a paid plan opens after Stripe failed once to meter its downloads',
					async () => {
						const paid = await failedOnce('unmetered');
						assert.equal(await deliver(paid.events[0]), 204);
						await metersOnce(paid);
					}
				);

				await t.test('a slow request after a failed one meters downloads once', HELD, async () => {
					const paid = await failedOnce('unmetered_slow');
					// Stripe drops the first key while the second request runs.
					stripe.clock += DAY - MINUTE;
					await overlap(paid.events[0], 2 * MINUTE);
					await metersOnce(paid);
				});

				await t.test('payments and restored access are recorded once per account', async () => {
					reset();
					const names = await open('paid', 'neighbour');
					const bought = await times(2, (i) => buy(names[i]));
					for (const [i, name] of names.entries()) await boughtOnce(name, bought[i]);
					const paid = names.map(completed);
					await deliverAll(paid.flatMap((one) => one.events));
					const active = (id) => ({
						account: {
							status: 'active',
							subscription_id: id,
							payment_failed_at: null,
							payment_verified: 1,
							ever_billed: 1
						},
						periods: [{ subscription_id: id, start_at: START, end_at: START + 31 * DAY }],
						notices: ['renewal_reminder', 'subscription_confirmation']
					});
					for (const { name, subscription } of paid) {
						assert.deepEqual(await billed(name), active(subscription.id));
						assert.deepEqual(
							subscription.items.data.map(({ price }) => price.id),
							[PLAN_PRICE, OVERAGE_PRICE],
							'downloads are metered by one item'
						);
						assert.equal((await buy(name)).status, 409, 'a paying account cannot buy again');
						assert.equal(sessions(name).length, 1);
					}

					const [{ name, subscription }, neighbour] = paid;
					const invoice = { ...subscription.latest_invoice, id: 'in_renewal' };
					const signal = {
						id: invoice.id,
						customer: subscription.customer,
						subscription: subscription.id
					};
					stripe.clock += HOUR;
					subscription.status = 'past_due';
					subscription.latest_invoice = { ...invoice, status: 'open', amount_paid: 0 };
					await deliverAll([event('invoice.payment_failed', signal)]);
					const failed = await billed(name);
					assert.equal(failed.account.status, 'past_due');
					assert.equal(failed.account.payment_failed_at, stripe.clock);

					stripe.clock += HOUR;
					subscription.status = 'active';
					subscription.latest_invoice = invoice;
					const posts = stripe.posts.length;
					await deliverAll([
						event('invoice.paid', signal),
						event('customer.subscription.updated', { ...signal, id: subscription.id })
					]);
					assert.deepEqual(await billed(name), {
						...active(subscription.id),
						notices: ['payment_failed', 'renewal_reminder', 'subscription_confirmation']
					});
					assert.deepEqual(await billed(neighbour.name), active(neighbour.subscription.id));
					assert.equal(stripe.posts.length, posts, 'restoring access sends no Stripe write');
				});

				await t.test('an account that paid cannot buy again before the webhook', async () => {
					reset();
					const [name] = await open('early');
					await boughtOnce(name, await buy(name));
					const { subscription, events: sent } = completed(name);
					assert.equal((await buy(name)).status, 409);
					assert.equal(sessions(name).length, 1);
					await deliverAll(sent);
					assert.equal((await billed(name)).account.subscription_id, subscription.id);
					assert.equal(
						stripe.subscriptions.filter(({ customer }) => customer === subscription.customer)
							.length,
						1
					);
				});

				assert.deepEqual(stripe.unexpected, []);
			}
		);
	});
}
