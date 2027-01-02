import { test } from 'node:test';
import assert from 'node:assert/strict';
import { createHmac } from 'node:crypto';
import { billingSettings } from '../../../../test/fixtures/billing.mjs';
import {
	assertion,
	billingVariables,
	checkoutUrl,
	stripe,
	withBillingWorker
} from './checkout-guard.mjs';

const DAY = 86_400;
const now = () => Math.floor(Date.now() / 1000);
const prices = JSON.parse(billingSettings.STRIPE_PRICE_IDS);
const meter = billingSettings.STRIPE_METER_DOWNLOAD;

const paidInvoice = (start, end) => ({
	id: 'in_fixture',
	status: 'paid',
	amount_paid: 6000,
	collection_method: 'charge_automatically',
	total_taxes: [],
	payments: {
		has_more: false,
		data: [{ status: 'paid', amount_paid: 6000, payment: { type: 'payment_intent' } }]
	},
	lines: {
		data: [
			{
				amount: 6000,
				period: { start, end },
				pricing: { price_details: { price: prices.STRIPE_PRICE_PLAN_12M } }
			}
		]
	}
});
const unpaidInvoice = () => ({
	id: 'in_fixture',
	status: 'open',
	amount_paid: 0,
	collection_method: 'charge_automatically',
	total_taxes: null,
	lines: { data: [], has_more: false }
});
const voidInvoice = () => ({ ...unpaidInvoice(), status: 'void' });
const zeroInvoice = () => ({
	id: 'in_zero',
	status: 'paid',
	amount_paid: 0,
	collection_method: 'charge_automatically',
	total_taxes: [],
	payments: { has_more: false, data: [] },
	lines: { data: [] }
});

const meteredPrice = {
	id: 'price_metered',
	active: true,
	livemode: false,
	currency: 'usd',
	product: 'prod_metered',
	billing_scheme: 'per_unit',
	unit_amount: null,
	unit_amount_decimal: '0.0005',
	transform_quantity: null,
	tax_behavior: 'exclusive',
	recurring: {
		interval: 'month',
		interval_count: 1,
		usage_type: 'metered',
		meter: 'mtr_storage'
	}
};

const stripeCustomer = (workspace) => workspace.replace('ws_', 'cus_');

function fakeStripe() {
	const base = stripe({ ...prices, STRIPE_METER_DOWNLOAD: meter });
	const sessions = new Map();
	const subscriptions = new Map();
	const accounts = new Map();
	const answer = (value) => (value ? Response.json(value) : new Response(null, { status: 404 }));
	const remote = {
		calls: base.calls,
		sessions,
		subscriptions,
		accounts,
		held: new Map(),
		list: (data) => answer({ data, has_more: false }),
		async handler(request) {
			const { origin, pathname, searchParams } = new URL(request.url);
			const [, kind, id] =
				/^\/v1\/(checkout\/sessions|customers|subscriptions|subscription_items)(?:\/(.+))?$/.exec(
					pathname
				) ?? [];
			if (pathname === `/v1/prices/${meteredPrice.id}`) return answer(meteredPrice);
			if (origin !== 'https://api.stripe.com' || !kind) return base.handler(request);
			base.calls.push(`${request.method} ${origin}${pathname}`);
			if (request.method === 'GET' && kind === 'checkout/sessions' && !id) {
				const wanted = searchParams.get('subscription');
				assert.ok(wanted, 'sessions are only listed for one subscription');
				return remote.list([...sessions.values()].filter((s) => s.subscription === wanted));
			}
			if (request.method === 'GET' && kind === 'customers') {
				const found = accounts.get(id);
				if (found.outage) return new Response(null, { status: 500 });
				const expanded = searchParams.getAll('expand[]');
				if (!expanded.includes('invoice_settings.default_payment_method')) return answer(found);
				const { default_method, ...account } = found;
				account.invoice_settings.default_payment_method = default_method ?? null;
				return answer(account);
			}
			if (request.method === 'GET') {
				const found = answer((kind === 'subscriptions' ? subscriptions : sessions).get(id));
				await remote.held.get(id)?.();
				return found;
			}
			const form = new URLSearchParams(await request.text());
			if (kind === 'customers') {
				const customer = {
					id: id ?? stripeCustomer(form.get('metadata[kofra_workspace]')),
					livemode: false,
					invoice_settings: { footer: form.get('invoice_settings[footer]') }
				};
				accounts.set(customer.id, customer);
				return answer(customer);
			}
			if (kind === 'subscription_items') {
				const { items } = subscriptions.get(form.get('subscription'));
				assert.equal(form.get('price'), prices.STRIPE_PRICE_DOWNLOAD_OVERAGE);
				assert.equal(items.data.length, 1, 'the overage price is attached once');
				items.data.push(overageItem());
				return answer({ id: 'si_fixture' });
			}
			assert.equal(`${request.method} ${pathname}`, 'POST /v1/checkout/sessions');
			const session = {
				id: `cs_test_${sessions.size + 1}`,
				livemode: false,
				status: 'open',
				customer: form.get('customer'),
				subscription: null,
				client_reference_id: form.get('client_reference_id'),
				metadata: { kofra_attempt: form.get('metadata[kofra_attempt]') },
				url: checkoutUrl
			};
			sessions.set(session.id, session);
			return answer(session);
		}
	};
	return remote;
}

const overageItem = () => ({
	price: {
		id: prices.STRIPE_PRICE_DOWNLOAD_OVERAGE,
		unit_amount: null,
		recurring: { meter }
	},
	current_period_start: now(),
	current_period_end: now() + 30 * DAY
});

// Checkout sells an annual plan alone. The Worker adds the overage price once it is paid.
function subscription(id, customer, status, invoice) {
	const start = now() - DAY;
	const end = start + 365 * DAY;
	return {
		id,
		customer,
		livemode: false,
		status,
		default_payment_method: null,
		collection_method: 'charge_automatically',
		ended_at: null,
		cancel_at: null,
		start_date: start,
		cancel_at_period_end: false,
		latest_invoice: invoice(start, end),
		items: {
			has_more: false,
			data: [
				{
					price: {
						id: prices.STRIPE_PRICE_PLAN_12M,
						unit_amount: 6000,
						recurring: { meter: null }
					},
					quantity: 1,
					current_period_start: start,
					current_period_end: end
				}
			]
		}
	};
}

async function withCustomers(names, options, run) {
	if (typeof options === 'function') {
		run = options;
		options = {};
	}
	const { settings } = options ?? {};
	const remote = fakeStripe();
	return await withBillingWorker({ outbound: remote, settings }, async ({ mf, db }) => {
		const at = Date.now();
		const call = async (method, route, headers, body) => {
			const response = await mf.dispatchFetch(`http://console.invalid/billing/v1/${route}`, {
				method,
				headers,
				body
			});
			const text = await response.text();
			return { status: response.status, json: text ? JSON.parse(text) : null };
		};
		const people = [];
		for (const [i, name] of names.entries()) {
			const workspace = `ws_${name}`;
			await db.batch([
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
					.bind(workspace, `t_${String(i + 3).repeat(16)}`, at),
				db
					.prepare(
						`INSERT INTO api_members (workspace_id, user_id, role, status, created_at)
						 VALUES (?1, ?2, 'owner', 'active', ?3)`
					)
					.bind(workspace, `usr_${name}`, at)
			]);
			const auth = () => ({ Authorization: `Bearer ${assertion(workspace, `usr_${name}`)}` });
			const state = async () => (await call('GET', 'state', auth())).json;
			const { checkout: offered, preferred_plan: plan, terms } = await state();
			assert.equal(offered, true, 'a new customer is offered checkout');
			let events = 0;
			const send = async (type, id, event = `evt_${name}_${++events}`) => {
				const object = type.startsWith('invoice.')
					? { id: 'in_fixture', parent: { subscription_details: { subscription: id } } }
					: { id };
				const body = JSON.stringify({
					id: event,
					created: now(),
					livemode: false,
					type,
					data: {
						object:
							type === 'customer.updated'
								? object
								: { ...object, customer: stripeCustomer(workspace) }
					}
				});
				const sent = now();
				const tag = createHmac('sha256', billingSettings.STRIPE_WEBHOOK_SECRET)
					.update(`${sent}.${body}`)
					.digest('hex');
				const header = { 'Stripe-Signature': `t=${sent},v1=${tag}` };
				return (await call('POST', 'webhook', header, body)).status;
			};
			people.push({
				db,
				mf,
				remote,
				state,
				send,
				workspace,
				deliver: async (type, id) => assert.equal(await send(type, id), 204, `${type} ${id}`),
				row: () =>
					db
						.prepare('SELECT * FROM billing_accounts WHERE workspace_id = ?1')
						.bind(workspace)
						.first(),
				act: async (kind) => (await call('POST', kind, auth())).status,
				checkout: async () => {
					const before = remote.calls.length;
					const { status, json } = await call(
						'POST',
						'checkout',
						auth(),
						JSON.stringify({
							plan,
							auto_renew_consent: true,
							terms_revision: terms.revision,
							start_now: true,
							tax_region: 'other'
						})
					);
					return { status, url: json?.url, calls: remote.calls.slice(before) };
				}
			});
		}
		return await run(people);
	});
}

const withCustomer = (options, run) =>
	typeof options === 'function'
		? withCustomers(['owner'], {}, ([person]) => options(person))
		: withCustomers(['owner'], options, ([person]) => run(person));

function completeAtStripe(person, id, status, invoice) {
	const session = [...person.remote.sessions.values()].findLast(
		(session) => session.client_reference_id === person.workspace
	);
	Object.assign(session, { status: 'complete', subscription: id, url: null });
	person.remote.subscriptions.set(id, subscription(id, session.customer, status, invoice));
	return session;
}

async function buy(person, id, status, invoice) {
	const opened = await person.checkout();
	assert.deepEqual([opened.status, opened.url], [200, checkoutUrl]);
	const session = completeAtStripe(person, id, status, invoice);
	await person.deliver('checkout.session.completed', session.id);
	return session;
}

async function withSubscriptionReadsBlocked(person, id, events, during) {
	const { held } = person.remote;
	const barrier = Promise.withResolvers();
	const settled = Promise.withResolvers();
	let waiting = 0;
	let answered = 0;
	const settle = () => {
		if (waiting + answered === events.length) settled.resolve();
	};
	held.set(id, () => {
		waiting++;
		settle();
		return barrier.promise;
	});
	const answers = Promise.all(
		events.map(async ([type, event]) => {
			const status = await person.send(type, id, event);
			answered++;
			settle();
			return status;
		})
	);
	try {
		await settled.promise;
		held.delete(id);
		await during(waiting);
	} finally {
		barrier.resolve();
		await answers;
	}
	return answers;
}

function end(person, id, status, invoice) {
	const sub = person.remote.subscriptions.get(id);
	Object.assign(sub, { status, ended_at: now() });
	if (status === 'incomplete_expired') sub.latest_invoice = voidInvoice();
	if (invoice) sub.latest_invoice = invoice();
}

const overagePrices = (person) =>
	person.remote.calls.filter((call) => call.endsWith('/v1/subscription_items')).length;

const refused = { status: 409, url: undefined, calls: [] };

export function returningCustomer(options) {
	test('checkout after a subscription', options, async (t) => {
		await t.test('is refused while the subscription is active', () =>
			withCustomer(async (person) => {
				await buy(person, 'sub_one', 'active', paidInvoice);
				const before = await person.row();
				assert.deepEqual([before.status, before.subscription_id], ['active', 'sub_one']);
				assert.equal(overagePrices(person), 1);
				assert.deepEqual(await person.checkout(), refused);
				assert.deepEqual(await person.row(), before);
			})
		);

		await t.test('is refused while the first payment can still complete', () =>
			withCustomer(async (person) => {
				await buy(person, 'sub_one', 'incomplete', unpaidInvoice);
				const before = await person.row();
				assert.deepEqual([before.status, before.subscription_id], ['checkout_pending', 'sub_one']);
				assert.equal(overagePrices(person), 0);
				assert.deepEqual(await person.checkout(), refused);
				assert.deepEqual(await person.row(), before);
			})
		);

		await t.test('opens again once the first payment has expired', () =>
			withCustomer(async (person) => {
				const old = await buy(person, 'sub_one', 'incomplete', unpaidInvoice);

				end(person, 'sub_one', 'incomplete_expired');
				assert.deepEqual(await person.checkout(), refused, 'the final event is still on its way');

				await person.deliver('customer.subscription.updated', 'sub_one');
				const ended = await person.row();
				assert.deepEqual(
					[ended.status, ended.subscription_id, ended.ever_billed, ended.contract_started_at],
					['incomplete_expired', 'sub_one', 0, null]
				);
				assert.ok(ended.billing_ended_at);
				const { status, checkout: offered, actions } = await person.state();
				assert.equal(status, 'canceled', 'the console sees the same status as before');
				assert.deepEqual([actions.cancel, actions.withdraw], [false, false]);
				await person.deliver('customer.subscription.updated', 'sub_one');
				assert.deepEqual(await person.row(), ended, 'a repeated final event');

				const again = await person.checkout();
				assert.deepEqual([again.status, again.url], [200, checkoutUrl], again.calls.join('\n'));
				assert.equal(offered, true, 'the console offers checkout');
				const pending = await person.row();
				assert.deepEqual(
					[pending.status, pending.subscription_id, pending.checkout_id, pending.billing_ended_at],
					['checkout_pending', null, 'cs_test_2', null]
				);
				assert.equal(pending.customer_id, ended.customer_id);
				assert.notEqual(pending.attempt_id, ended.attempt_id);

				await person.deliver('customer.subscription.updated', 'sub_one');
				await person.deliver('checkout.session.completed', old.id);
				assert.deepEqual(await person.row(), pending, 'late events for the old subscription');
				assert.equal(overagePrices(person), 0);

				await buy(person, 'sub_two', 'active', paidInvoice);
				const active = await person.row();
				assert.deepEqual([active.status, active.subscription_id], ['active', 'sub_two']);
				assert.equal(overagePrices(person), 1);
				assert.equal(person.remote.sessions.size, 2, 'the open checkout is reused');
			})
		);

		await t.test('is refused before and after a paid subscription’s cancellation arrives', () =>
			withCustomer(async (person) => {
				await buy(person, 'sub_one', 'active', paidInvoice);
				const active = await person.row();
				end(person, 'sub_one', 'canceled');
				assert.deepEqual(await person.checkout(), refused, 'the final event is still on its way');
				assert.deepEqual(await person.row(), active);

				await person.deliver('customer.subscription.deleted', 'sub_one');
				const ended = await person.row();
				assert.deepEqual(
					[ended.status, ended.subscription_id, ended.ever_billed, ended.contract_started_at],
					['canceled', 'sub_one', 1, active.contract_started_at]
				);
				const offered = (await person.state()).checkout;
				assert.deepEqual(await person.checkout(), refused, 'the subscription was paid');
				assert.deepEqual(await person.row(), ended);
				assert.equal(offered, false, 'the console does not offer checkout');
			})
		);

		await t.test('opens again when the expiry is first seen after it happened', () =>
			withCustomer(async (person) => {
				await buy(person, 'sub_one', 'incomplete_expired', voidInvoice);
				assert.equal((await person.row()).status, 'incomplete_expired');
				const { checkout: offered } = await person.state();
				const again = await person.checkout();
				assert.deepEqual([again.status, again.url], [200, checkoutUrl], again.calls.join('\n'));
				assert.equal(offered, true, 'the console offers checkout');
				assert.equal(overagePrices(person), 0);
			})
		);

		const unproven = {
			'whose active life was missed': async (person) => {
				await buy(person, 'sub_one', 'incomplete', unpaidInvoice);
				end(person, 'sub_one', 'canceled', zeroInvoice);
				await person.deliver('customer.subscription.deleted', 'sub_one');
			},
			'first seen after it ended': (person) => buy(person, 'sub_one', 'canceled', zeroInvoice),
			'that was active but unfunded': async (person) => {
				await buy(person, 'sub_one', 'active', unpaidInvoice);
				end(person, 'sub_one', 'canceled', zeroInvoice);
				await person.deliver('customer.subscription.deleted', 'sub_one');
			},
			'recorded before expiry was kept apart': async (person) => {
				await buy(person, 'sub_one', 'incomplete_expired', voidInvoice);
				await person.db.prepare("UPDATE billing_accounts SET status = 'canceled'").run();
			}
		};
		for (const [name, cancel] of Object.entries(unproven))
			await t.test(`is refused for a canceled subscription ${name}`, () =>
				withCustomer(async (person) => {
					await cancel(person);
					const ended = await person.row();
					assert.deepEqual(
						[ended.status, ended.subscription_id, ended.ever_billed, ended.contract_started_at],
						['canceled', 'sub_one', 0, null]
					);
					const { checkout: offered } = await person.state();
					assert.deepEqual(await person.checkout(), refused);
					assert.deepEqual(await person.row(), ended);
					assert.equal(offered, false, 'the console does not offer checkout');
				})
			);

		const withRetrying = (options, run) => {
			if (typeof options === 'function') {
				run = options;
				options = {};
			}
			return withCustomer(options, async (person) => {
				await buy(person, 'sub_one', 'incomplete', unpaidInvoice);
				end(person, 'sub_one', 'incomplete_expired');
				await person.deliver('customer.subscription.updated', 'sub_one');
				const again = await person.checkout();
				assert.deepEqual([again.status, again.url], [200, checkoutUrl]);
				return await run(person);
			});
		};
		const processed = (person, event) =>
			person.db
				.prepare(
					'SELECT processed_at IS NOT NULL AS done FROM billing_webhook_events WHERE id = ?1'
				)
				.bind(event)
				.first('done');

		await t.test('settles late events for the expired subscription during a retry', () =>
			withRetrying(async (person) => {
				const pending = await person.row();
				assert.equal(pending.subscription_id, null);
				for (const type of [
					'customer.subscription.updated',
					'customer.subscription.deleted',
					'invoice.payment_failed'
				]) {
					const event = `evt_late_${type.replaceAll('.', '_')}`;
					assert.equal(await person.send(type, 'sub_one', event), 204, type);
					assert.equal(await processed(person, event), 1, type);
					const calls = person.remote.calls.length;
					assert.equal(await person.send(type, 'sub_one', event), 204, `${type} again`);
					assert.equal(person.remote.calls.length, calls, 'a settled event is not looked up again');
					assert.deepEqual(await person.row(), pending, type);
				}
			})
		);

		for (const status of ['active', 'incomplete_expired'])
			await t.test(`retries an early event for the new ${status} subscription`, () =>
				withRetrying(async (person) => {
					const pending = await person.row();
					const session = completeAtStripe(
						person,
						'sub_two',
						status,
						status === 'active' ? paidInvoice : voidInvoice
					);
					const early = () => person.send('customer.subscription.updated', 'sub_two', 'evt_early');
					assert.equal(await early(), 503);
					assert.equal(await early(), 503);
					assert.equal(await processed(person, 'evt_early'), 0);
					assert.deepEqual(await person.row(), pending);

					await person.deliver('checkout.session.completed', session.id);
					assert.equal(await early(), 204);
					assert.equal(await processed(person, 'evt_early'), 1);
					const row = await person.row();
					assert.deepEqual([row.status, row.subscription_id], [status, 'sub_two']);
				})
			);

		const counted = { settings: { SELF_SERVE_ENABLED: 'true' } };
		const withOpened = (options, run) => {
			if (typeof options === 'function') {
				run = options;
				options = {};
			}
			return withCustomer(options, async (person) => {
				assert.equal((await person.checkout()).status, 200);
				return await run(person);
			});
		};
		const billed = async (person) => {
			const rows = async (table) =>
				(await person.db.prepare(`SELECT * FROM ${table} ORDER BY rowid`).all()).results;
			return {
				account: await person.row(),
				periods: await rows('billing_usage_periods'),
				jobs: await rows('billing_lifecycle_jobs')
			};
		};
		const sell = (person, id) =>
			person.send(
				'checkout.session.completed',
				completeAtStripe(person, id, 'active', paidInvoice).id
			);
		const assertSold = (sold, id) => {
			const { account, periods, jobs } = sold;
			assert.deepEqual(
				[account.status, account.subscription_id, account.payment_verified],
				['active', id, 1]
			);
			assert.equal(account.funnel_paid_for, id, 'the sale is counted once');
			assert.deepEqual(
				[periods.length, jobs.filter((job) => job.kind === 'subscription_confirmation').length],
				[1, 1]
			);
		};

		for (const [purchase, start] of [
			['first purchase', withOpened],
			['retry', withRetrying]
		])
			for (const type of ['invoice.paid', 'customer.subscription.updated'])
				await t.test(`a ${purchase} activates while an early ${type} waits on Stripe`, () =>
					start(counted, async (person) => {
						const session = completeAtStripe(person, 'sub_new', 'active', paidInvoice);
						let sold;
						const [early] = await withSubscriptionReadsBlocked(
							person,
							'sub_new',
							[[type, 'evt_early']],
							async () => {
								assert.equal(
									await person.send('checkout.session.completed', session.id, 'evt_sale'),
									204,
									'the first delivery of the sale'
								);
								sold = await billed(person);
								assertSold(sold, 'sub_new');
							}
						);
						assert.equal(early, 503);
						assert.equal(await processed(person, 'evt_early'), 0);
						assert.deepEqual(await billed(person), sold, 'the waiting event');

						assert.equal(await person.send(type, 'sub_new', 'evt_early'), 204);
						assert.equal(await processed(person, 'evt_early'), 1);
						assert.deepEqual(await billed(person), sold, 'the retried event');
						const calls = person.remote.calls.length;
						for (const [again, id] of [
							[type, 'evt_early'],
							['checkout.session.completed', 'evt_sale']
						])
							assert.equal(
								await person.send(again, again === type ? 'sub_new' : session.id, id),
								204
							);
						assert.equal(person.remote.calls.length, calls, 'processed events are not repeated');
						assert.deepEqual(await billed(person), sold, 'duplicate deliveries');
						assert.equal(overagePrices(person), 1);
					})
				);

		await t.test('a retry activates while late events wait on Stripe', () =>
			withRetrying(counted, async (person) => {
				let sold;
				const late = [
					['customer.subscription.updated', 'evt_late'],
					['customer.subscription.updated', 'evt_late'],
					['invoice.payment_failed', 'evt_failed']
				];
				const answers = await withSubscriptionReadsBlocked(
					person,
					'sub_one',
					late,
					async (waiting) => {
						assert.equal(waiting, late.length, 'no late event holds up another');
						assert.equal(await sell(person, 'sub_new'), 204, 'the first delivery of the sale');
						sold = await billed(person);
						assertSold(sold, 'sub_new');
					}
				);
				assert.ok(answers.includes(204), 'one late event is settled');
				for (const answer of answers) assert.ok([204, 503].includes(answer), `${answer}`);
				for (const [type, event] of late) {
					assert.equal(await person.send(type, 'sub_one', event), 204);
					assert.equal(await processed(person, event), 1);
				}
				assert.deepEqual(await billed(person), sold);
				assert.equal(overagePrices(person), 1);
			})
		);

		await t.test('settles a late event against the checkout open when Stripe answers', () =>
			withRetrying(async (person) => {
				const second = [...person.remote.sessions.values()].at(-1);
				let third;
				const [late] = await withSubscriptionReadsBlocked(
					person,
					'sub_one',
					[['customer.subscription.updated', 'evt_late']],
					async () => {
						Object.assign(second, { status: 'expired', url: null });
						assert.equal(await person.send('checkout.session.expired', second.id), 204);
						assert.equal((await person.checkout()).status, 200);
						third = await person.row();
						assert.notEqual(third.attempt_id, second.metadata.kofra_attempt);
					}
				);
				assert.equal(late, 204);
				assert.deepEqual(await person.row(), third);
			})
		);

		await t.test('an expired sale linked while its event waits is still reconciled', () =>
			withOpened(async (person) => {
				const session = completeAtStripe(person, 'sub_new', 'incomplete_expired', voidInvoice);
				const early = [['customer.subscription.updated', 'evt_early']];
				let linked;
				const link = async () => {
					assert.equal(await person.send('checkout.session.completed', session.id), 204);
					linked = await person.row();
					assert.deepEqual(
						[linked.status, linked.subscription_id],
						['incomplete_expired', 'sub_new']
					);
				};
				assert.deepEqual(await withSubscriptionReadsBlocked(person, 'sub_new', early, link), [204]);
				assert.deepEqual(await person.row(), linked);
				assert.equal((await person.checkout()).status, 200);
			})
		);

		await t.test('an event is retried if the account changes customer meanwhile', () =>
			withRetrying(async (person) => {
				const pending = await person.row();
				const move = (customer) =>
					person.db.prepare('UPDATE billing_accounts SET customer_id = ?1').bind(customer).run();
				const late = [['customer.subscription.updated', 'evt_late']];
				assert.deepEqual(
					await withSubscriptionReadsBlocked(person, 'sub_one', late, () => move('cus_other')),
					[503]
				);
				assert.equal(await processed(person, 'evt_late'), 0);
				await move(pending.customer_id);
				assert.equal(
					await person.send('customer.subscription.updated', 'sub_one', 'evt_late'),
					204
				);
				assert.deepEqual(await person.row(), pending);
			})
		);

		await t.test('retries a late event unless Stripe proves which checkout it is from', () =>
			withRetrying(async (person) => {
				const pending = await person.row();
				const { remote } = person;
				const old = [...remote.sessions.values()][0];
				const { list } = remote;
				const uncertain = {
					'no session': () => list([]),
					'two sessions': () => list([old, old]),
					'more sessions': () => Response.json({ data: [old], has_more: true }),
					'another workspace': () => list([{ ...old, client_reference_id: 'ws_other' }]),
					'another customer': () => list([{ ...old, customer: 'cus_other' }]),
					'another subscription': () => list([{ ...old, subscription: 'sub_other' }]),
					'no attempt': () => list([{ ...old, metadata: {} }]),
					'the open attempt': () =>
						list([{ ...old, metadata: { kofra_attempt: pending.attempt_id } }]),
					'no answer': () => new Response(null, { status: 500 })
				};
				for (const [name, answer] of Object.entries(uncertain)) {
					remote.list = answer;
					const event = 'evt_uncertain';
					assert.equal(
						await person.send('customer.subscription.updated', 'sub_one', event),
						503,
						name
					);
					assert.equal(await processed(person, event), 0, name);
				}
				remote.list = list;
				for (const status of ['canceled', 'active', 'past_due', 'incomplete']) {
					remote.subscriptions.get('sub_one').status = status;
					assert.equal(
						await person.send('customer.subscription.updated', 'sub_one', 'evt_uncertain'),
						503,
						status
					);
				}
				assert.deepEqual(await person.row(), pending);
			})
		);

		await t.test('retries a late event until the open checkout is known', () =>
			withRetrying(async (person) => {
				const pending = await person.row();
				const know = (id) =>
					person.db.prepare('UPDATE billing_accounts SET checkout_id = ?1').bind(id).run();
				const late = () => person.send('customer.subscription.updated', 'sub_one', 'evt_late');
				await know(null);
				assert.equal(await late(), 503);
				assert.equal(await processed(person, 'evt_late'), 0);
				await know(pending.checkout_id);
				assert.equal(await late(), 204);
				assert.deepEqual(await person.row(), pending);
			})
		);

		for (const [status, invoice] of [
			['active', paidInvoice],
			['incomplete_expired', voidInvoice]
		])
			await t.test(`retries an ${status} sale’s event whatever its metadata says`, () =>
				withRetrying(async (person) => {
					const pending = await person.row();
					const [old] = person.remote.sessions.values();
					const session = completeAtStripe(person, 'sub_new', status, invoice);
					const { metadata } = session;
					const early = () => person.send('customer.subscription.updated', 'sub_new', 'evt_early');
					for (const [name, altered] of Object.entries({
						missing: {},
						unknown: { kofra_attempt: 'attempt_unknown' },
						'the earlier attempt': old.metadata
					})) {
						session.metadata = altered;
						assert.equal(await early(), 503, name);
						assert.equal(await processed(person, 'evt_early'), 0, name);
						assert.deepEqual(await person.row(), pending, name);
					}
					session.metadata = metadata;
					await person.deliver('checkout.session.completed', session.id);
					const linked = await person.row();
					assert.deepEqual([linked.status, linked.subscription_id], [status, 'sub_new']);
					assert.equal(await early(), 204);
					assert.deepEqual(await person.row(), linked);
				})
			);

		const endsAt = async (person) => (await person.state()).actions.ends_at;
		const scheduleEnd = async (person, id, days) => {
			const at = now() + days * DAY;
			person.remote.subscriptions.get(id).cancel_at = at;
			await person.deliver('customer.subscription.updated', id);
			assert.equal(await endsAt(person), at, 'a scheduled end is shown');
			return at;
		};

		await t.test('an expired subscription’s end date never reaches the next checkout', () =>
			withCustomer(async (person) => {
				await buy(person, 'sub_one', 'incomplete', unpaidInvoice);
				await scheduleEnd(person, 'sub_one', 30);
				const seen = {};
				end(person, 'sub_one', 'incomplete_expired');
				await person.deliver('customer.subscription.updated', 'sub_one');
				seen.expired = await endsAt(person);
				assert.equal((await person.checkout()).status, 200);
				seen.open = await endsAt(person);
				const abandoned = [...person.remote.sessions.values()].at(-1);
				Object.assign(abandoned, { status: 'expired', url: null });
				await person.deliver('checkout.session.expired', abandoned.id);
				seen.abandoned = await endsAt(person);
				await buy(person, 'sub_two', 'active', paidInvoice);
				seen.sold = await endsAt(person);
				assert.deepEqual(seen, { expired: null, open: null, abandoned: null, sold: null });
				await scheduleEnd(person, 'sub_two', 60);
			})
		);

		await t.test('a paid subscription keeps its end date once canceled', () =>
			withCustomer(async (person) => {
				await buy(person, 'sub_one', 'active', paidInvoice);
				const at = await scheduleEnd(person, 'sub_one', 30);
				end(person, 'sub_one', 'canceled');
				await person.deliver('customer.subscription.deleted', 'sub_one');
				assert.equal(await endsAt(person), at);
				assert.deepEqual(await person.checkout(), refused);
			})
		);

		await t.test('an expired first payment frees its Founders place', () => {
			const policy = JSON.parse(billingVariables().KOFRA_BILLING_POLICY);
			policy.PLANS[0].FOUNDERS_LIMIT = 1;
			return withCustomers(
				['first', 'second'],
				{ settings: { KOFRA_BILLING_POLICY: JSON.stringify(policy) } },
				async ([first, second]) => {
					await buy(first, 'sub_one', 'incomplete', unpaidInvoice);
					assert.equal((await first.row()).founding_state, 1);
					assert.equal((await second.checkout()).status, 409, 'the only place is held');

					end(first, 'sub_one', 'incomplete_expired');
					await first.deliver('customer.subscription.updated', 'sub_one');
					const { founding_state, founder_group } = await first.row();
					assert.deepEqual([founding_state, founder_group], [0, null]);
					await buy(second, 'sub_two', 'active', paidInvoice);
					assert.equal((await second.row()).founding_state, 2);

					assert.equal((await first.checkout()).status, 409, 'the only place is taken');
					await first.deliver('customer.subscription.updated', 'sub_one');
				}
			);
		});

		await t.test('retires notices for the expired subscription', () =>
			withCustomers(['owner', 'other'], async ([person, other]) => {
				await buy(other, 'sub_other', 'active', paidInvoice);
				await buy(person, 'sub_one', 'incomplete_expired', voidInvoice);
				const jobs = ['subscription_confirmation', 'renewal_reminder', 'payment_failed'];
				await person.db.batch(
					jobs.map((kind) =>
						person.db
							.prepare(
								`INSERT INTO billing_lifecycle_jobs
								   (workspace_id, subscription_id, kind, due_at, message)
								 VALUES (?1, 'sub_one', ?2, ?3, 'Obsolete')`
							)
							.bind(person.workspace, kind, now() - 60)
					)
				);
				const api = await person.mf.getWorker('api');
				await api.scheduled({ scheduledTime: new Date(Math.floor(Date.now() / 3.6e6) * 3.6e6) });
				const { results: left } = await person.db
					.prepare(
						`SELECT kind FROM billing_lifecycle_jobs
						 WHERE subscription_id = 'sub_one' AND message IS NOT NULL`
					)
					.all();
				const { results: mail } = await person.db
					.prepare('SELECT to_addr, subject FROM account_mail_outbox')
					.all();
				assert.deepEqual(mail, [
					{ to_addr: `other${'@'}example.com`, subject: 'Your Kofra subscription' }
				]);
				assert.deepEqual(left, []);
			})
		);

		await t.test('an expired subscription cannot be canceled or withdrawn from', () =>
			withCustomer(async (person) => {
				await buy(person, 'sub_one', 'incomplete_expired', voidInvoice);
				assert.deepEqual([await person.act('cancel'), await person.act('withdraw')], [409, 409]);
			})
		);
	});
	test('a metered plan without a card', options, async (t) => {
		const metered = (run) => {
			const policy = JSON.parse(billingVariables().KOFRA_BILLING_POLICY);
			policy.PLANS = [
				{
					id: 'metered',
					label: 'Metered',
					monthly_cents: 500,
					minimum_monthly_cents: 500,
					terms: [{ months: 1 }]
				}
			];
			const settings = {
				KOFRA_BILLING_POLICY: JSON.stringify(policy),
				STRIPE_PRICE_METERED_1M: meteredPrice.id,
				STRIPE_METER_PLAN_METERED: meteredPrice.recurring.meter
			};
			return withCustomer({ settings }, async (person) => {
				const opened = await person.checkout();
				assert.deepEqual([opened.status, opened.url], [200, checkoutUrl], opened.calls.join('\n'));
				await run(person);
			});
		};
		const sell = async (person, status, invoice) => {
			const session = completeAtStripe(person, 'sub_one', status, invoice);
			const sub = person.remote.subscriptions.get('sub_one');
			sub.default_payment_method = { type: 'card', customer: session.customer };
			sub.items.data = [
				{ ...overageItem(), price: { ...meteredPrice, unit_amount: null } },
				overageItem()
			];
			await person.deliver('checkout.session.completed', session.id);
			return sub;
		};
		const seen = async (person) => {
			const { status, capacity_status, card_missing, checkout, portal } = await person.state();
			return { status, capacity_status, card_missing, checkout, portal };
		};
		const paid = {
			status: 'active',
			capacity_status: 'paid',
			card_missing: false,
			checkout: false,
			portal: true
		};

		await t.test('says the card is missing until one is back', () =>
			metered(async (person) => {
				const sub = await sell(person, 'active', paidInvoice);
				assert.deepEqual(await seen(person), paid);

				const card = sub.default_payment_method;
				sub.default_payment_method = null;
				await person.deliver('customer.subscription.updated', 'sub_one');
				assert.deepEqual(await seen(person), {
					status: 'suspended',
					capacity_status: 'paused',
					card_missing: true,
					checkout: false,
					portal: true
				});
				assert.deepEqual(await person.checkout(), refused);
				assert.deepEqual([await person.act('cancel'), await person.act('withdraw')], [200, 200]);

				sub.default_payment_method = card;
				await person.deliver('customer.subscription.updated', 'sub_one');
				assert.deepEqual(await seen(person), paid);
			})
		);

		const withoutCard = {
			...paid,
			status: 'suspended',
			capacity_status: 'paused',
			card_missing: true
		};
		const cardless = (run) =>
			metered(async (person) => {
				const sub = await sell(person, 'active', paidInvoice);
				sub.default_payment_method = null;
				await person.deliver('customer.subscription.updated', 'sub_one');
				assert.deepEqual(await seen(person), withoutCard);
				const account = person.remote.accounts.get(sub.customer);
				await run({ person, sub, account, card: { type: 'card', customer: sub.customer } });
			});

		await t.test('restores storage when the customer adds a default card', () =>
			cardless(async ({ person, account, card }) => {
				account.default_method = card;
				await person.deliver('customer.updated', account.id);
				assert.deepEqual(await seen(person), paid);

				account.default_method = null;
				await person.deliver('customer.updated', account.id);
				assert.deepEqual(await seen(person), withoutCard);
			})
		);

		await t.test('ignores a default that Stripe would not charge as a card', () =>
			cardless(async ({ person, sub, account, card }) => {
				const link = { ...card, type: 'link' };
				for (const [name, own, fallback] of [
					['another customer', null, { ...card, customer: 'cus_other' }],
					['not a card', null, link],
					['the subscription has its own method', link, card]
				]) {
					sub.default_payment_method = own;
					account.default_method = fallback;
					await person.deliver('customer.updated', account.id);
					assert.deepEqual(await seen(person), withoutCard, name);
				}
			})
		);

		await t.test('recognizes an expanded legacy card source and clears card_missing', () =>
			cardless(async ({ person, sub, account, card }) => {
				const expanded = { id: 'card_fixture', object: 'card', customer: sub.customer };
				for (const [name, own, theirs, method] of [
					["the subscription's source", expanded, null, null],
					["the subscription's source comes before a new card", expanded, null, card],
					["the customer's source", null, expanded, null]
				]) {
					sub.default_source = own;
					Object.assign(account, { default_source: theirs, default_method: method });
					await person.deliver('customer.updated', account.id);
					assert.deepEqual(await seen(person), paid, name);
				}
				sub.default_source = {
					id: 'card_expired',
					object: 'card',
					customer: sub.customer,
					exp_month: 1,
					exp_year: 2020
				};
				Object.assign(account, { default_source: null, default_method: null });
				await person.deliver('customer.updated', account.id);
				assert.deepEqual(
					await seen(person),
					withoutCard,
					'an expired legacy card pauses with card_missing'
				);
			})
		);

		await t.test('follows Stripe when customer events repeat or arrive late', () =>
			cardless(async ({ person, account, card }) => {
				account.default_method = card;
				assert.equal(await person.send('customer.updated', account.id, 'evt_added'), 204);
				assert.deepEqual(await seen(person), paid);
				const { calls } = person.remote;
				const before = calls.length;
				assert.equal(await person.send('customer.updated', account.id, 'evt_added'), 204);
				assert.equal(calls.length, before, 'a settled event is not looked up again');

				account.default_method = null;
				assert.equal(await person.send('customer.updated', account.id, 'evt_removed'), 204);
				assert.equal(await person.send('customer.updated', account.id, 'evt_added_late'), 204);
				assert.deepEqual(await seen(person), withoutCard);
			})
		);

		await t.test('keeps the last answer when the card lookup fails, and retries', () =>
			cardless(async ({ person, sub, account, card }) => {
				const change = async (method, event, before, after) => {
					Object.assign(account, { default_method: method, outage: true });
					assert.equal(await person.send('customer.updated', account.id, event), 503);
					assert.deepEqual(await seen(person), before);
					account.outage = false;
					assert.equal(await person.send('customer.updated', account.id, event), 204);
					assert.deepEqual(await seen(person), after);
				};
				await change(card, 'evt_added', withoutCard, paid);
				await change(null, 'evt_removed', paid, withoutCard);

				account.outage = true;
				sub.default_payment_method = card;
				await person.deliver('customer.subscription.updated', 'sub_one');
				assert.deepEqual(await seen(person), paid, 'its own card needs no lookup');
			})
		);

		await t.test('settles customer events without a subscription', () =>
			metered(async (person) => {
				const [id] = person.remote.accounts.keys();
				const before = await person.row();
				const calls = person.remote.calls.length;
				for (const customer of [id, 'cus_unknown'])
					await person.deliver('customer.updated', customer);
				assert.equal(person.remote.calls.length, calls, 'Stripe is not asked');
				assert.deepEqual(await person.row(), before);
			})
		);

		await t.test('does not say so during the first checkout', () =>
			metered(async (person) => {
				const waiting = { ...paid, status: 'checkout_pending', capacity_status: 'paused' };
				assert.deepEqual(await seen(person), { ...waiting, checkout: true });
				await sell(person, 'incomplete', unpaidInvoice);
				assert.deepEqual(await seen(person), { ...waiting, checkout: true });
			})
		);
	});
	test('an annual plan that renews', options, async (t) => {
		const seen = async (person) => {
			const { status, capacity_status, checkout, actions } = await person.state();
			return { status, capacity_status, checkout, cancel: actions.cancel };
		};
		const running = { status: 'active', capacity_status: 'paid', checkout: false, cancel: true };
		// The paid year ended a minute ago and Stripe has started the next one.
		const renewed = (invoice, run) =>
			withCustomer(async (person) => {
				await buy(person, 'sub_one', 'active', paidInvoice);
				const sub = person.remote.subscriptions.get('sub_one');
				const start = now() - 60;
				for (const [i, days] of [365, 30].entries())
					Object.assign(sub.items.data[i], {
						current_period_start: start,
						current_period_end: start + days * DAY
					});
				sub.latest_invoice = invoice;
				await person.db
					.prepare('UPDATE billing_accounts SET funded_through = ?1')
					.bind(start)
					.run();
				await run({ person, sub, end: start + 365 * DAY, start });
			});

		await t.test('keeps running until the renewal is paid', () =>
			renewed({ ...unpaidInvoice(), status: 'draft' }, async ({ person, sub, start, end }) => {
				assert.deepEqual(await seen(person), running, 'before Stripe says so');
				for (const status of ['draft', 'open']) {
					sub.latest_invoice.status = status;
					await person.deliver('customer.subscription.updated', 'sub_one');
					assert.deepEqual(await seen(person), running, status);
					await person.deliver('customer.updated', sub.customer);
					assert.deepEqual(await seen(person), running, `${status}, customer changed`);
				}
				assert.equal((await person.row()).funded_through, start, 'nothing is paid yet');
				sub.latest_invoice = paidInvoice(start, end);
				await person.deliver('invoice.paid', 'sub_one');
				assert.deepEqual(await seen(person), running);
				assert.equal((await person.row()).funded_through, end);
			})
		);

		await t.test('says the payment is overdue once the card is refused', () =>
			renewed(unpaidInvoice(), async ({ person, sub }) => {
				sub.status = 'past_due';
				await person.deliver('invoice.payment_failed', 'sub_one');
				assert.deepEqual(await seen(person), { ...running, status: 'past_due' });
			})
		);

		await t.test('stops when Stripe will not collect the renewal', () =>
			renewed(voidInvoice(), async ({ person }) => {
				await person.deliver('customer.subscription.updated', 'sub_one');
				const { status, capacity_status } = await seen(person);
				assert.deepEqual([status, capacity_status], ['checkout_pending', 'paused']);
			})
		);
	});
}
