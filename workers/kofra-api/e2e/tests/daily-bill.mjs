import { test } from 'node:test';
import assert from 'node:assert/strict';
import { createHash, createHmac, randomBytes } from 'node:crypto';
import { billingSettings } from '../../../../test/fixtures/billing.mjs';
import { meterInvoiceReadback } from '../../../../tools/observability/meter-invoice-readback.mjs';
import { assertion, FIXTURE_TIME, withBillingWorker } from './checkout-guard.mjs';
import { checkOperations, operationUsage } from './daily-operations.mjs';

const MINUTE = 60;
const HOUR = 60 * MINUTE;
const DAY = 24 * HOUR;
const FIRST_DAY = Date.UTC(2027, 0, 31) / 1000;
const TIME_OF_DAY = 13 * HOUR + 37 * MINUTE + 21;
const CLOSING_DAYS = [Date.UTC(2027, 1, 28) / 1000, Date.UTC(2027, 2, 31) / 1000];
const [START, RENEWAL, END] = [FIRST_DAY, ...CLOSING_DAYS].map((day) => day + TIME_OF_DAY);
const CYCLES = [
	[START, RENEWAL],
	[RENEWAL, END]
];
const FINAL_AFTER = 2 * HOUR;
const REPORTED = CLOSING_DAYS.map((day) => day + FINAL_AFTER);

// The console counts completed UTC days in the calendar month. The first day has no
// total yet. February 1 adds one request, February 27 adds three, and March starts fresh.
const MONTH_REQUESTS = {
	'2027-02': [null, ...Array(26).fill(1), 4],
	'2027-03': [null, ...Array(30).fill(0)],
	'2027-04': [null, 0]
};

const PRICES = JSON.parse(billingSettings.STRIPE_PRICE_IDS);
export const PLAN_PRICE = PRICES.STRIPE_PRICE_PLAN_12M;
export const DOWNLOAD_PRICE = PRICES.STRIPE_PRICE_DOWNLOAD_OVERAGE;
export const STORAGE_PRICE = 'price_storage';
export const METERS = { storage: 'mtr_storage', download: billingSettings.STRIPE_METER_DOWNLOAD };
const UNIT_CENTS = { storage: '0.0006', download: '0.001' };

export const PREPAID = {
	id: 'plan-12m',
	label: 'Fixed',
	setting: 'PLAN_12M',
	product: 'plan',
	months: 12,
	capacity_tb: 1,
	cents: 6000,
	minimum_monthly_cents: null,
	first_term: null,
	founders_cap: null
};
export const PAYG = {
	...PREPAID,
	id: 'payg-1m',
	label: 'Metered',
	setting: 'STRIPE_PRICE_PAYG_1M',
	product: 'payg',
	months: 1,
	capacity_tb: null,
	cents: 600,
	minimum_monthly_cents: 1000
};

const usage = (day) => {
	const n = (day - FIRST_DAY) / DAY;
	return {
		stored_bytes: 3_000_000_000_000 + n * 17_000_345_678,
		downloaded_bytes: 6_000_000_000_000 + n * n * 1_000_234_567,
		uploaded_bytes: 5_000_000_000_000 + n,
		requests_approx: 7_000_000_000_000 + n
	};
};
export const withIds = (one, i) => ({
	...one,
	tenant: `t_${String(i + 1).padStart(16, '0')}`,
	workspace: `ws_${String(i + 1).padStart(26, '0')}`
});
const NO_USAGE = { stored_bytes: 0, downloaded_bytes: 0, uploaded_bytes: 0, requests_approx: 0 };

// Worked out from the daily figures above, in MB, for 1 to 27 February and then 28 February to
// 30 March. The opening day is not billed, because it only started at 13:37. Storage is the
// daily average. Downloads beyond twice the stored or included amount are charged.
const ACCOUNTS = [
	{
		name: 'payg',
		plan: PAYG,
		usage,
		bill: [
			{ storage: 3_238_005, download: 162_455_616 },
			{ storage: 3_731_015, download: 238_350_997 }
		]
	},
	{
		name: 'idle',
		plan: PAYG,
		usage: () => NO_USAGE,
		bill: [
			{ storage: 1_666_667, download: 0 },
			{ storage: 1_666_667, download: 0 }
		]
	},
	{
		name: 'prepaid',
		plan: PREPAID,
		usage,
		bill: [{ download: 166_931_626 }, { download: 243_813_027 }]
	},
	{
		name: 'operations',
		plan: PAYG,
		usage: operationUsage,
		// 9 TB then 5 TB downloaded, with 4 TB included in each cycle.
		bill: [
			{ storage: 2_000_000, download: 5_000_000 },
			{ storage: 2_000_000, download: 1_000_000 }
		]
	}
].map(withIds);

export const sum = (values) => values.reduce((total, value) => total + value, 0);
export const sorted = (rows) => rows.map((row) => JSON.stringify(row)).sort();

export const closed = (day, at) => (at >= day + DAY + FINAL_AFTER ? 'final' : 'provisional');

// An account can be `down`, and its `status` leaves out a day by returning nothing.
export function fakeStorage(accounts, clock) {
	return (request) => {
		const url = new URL(request.url);
		const [, tenant, route] = /^\/v1\/tenants\/(t_[0-9a-f]{16})(\/.*)$/.exec(url.pathname);
		const { usage, status = closed, down } = accounts.find((one) => one.tenant === tenant);
		const now = clock();
		const today = now - (now % DAY);
		if (down?.(now)) return new Response(null, { status: 503 });
		if (route === '/usage')
			return Response.json({
				as_of_ms: now * 1000,
				stored_bytes: usage(today).stored_bytes,
				object_count: 0,
				storage_limit_bytes: 1e15,
				upload_24h: null,
				downloads: null,
				open_uploads: null
			});
		assert.equal(route, '/usage/days');
		const items = [];
		let day = Date.parse(url.searchParams.get('after_day')) / 1000 + DAY;
		for (; day <= today && items.length < 32; day += DAY) {
			if (!status(day, now)) continue;
			const { stored_bytes: peak_stored_bytes, ...rest } = usage(day);
			items.push({
				day: new Date(day * 1000).toISOString().slice(0, 10),
				status: status(day, now),
				peak_stored_bytes,
				...rest
			});
		}
		return Response.json({ items, next: null });
	};
}

export function fakeSubscription({ name, plan }, start, period) {
	const item = (price, meter, quantity, [current_period_start, current_period_end]) => ({
		price: { id: price, unit_amount: null, recurring: { meter } },
		quantity,
		current_period_start,
		current_period_end
	});
	const base =
		plan === PAYG
			? item(STORAGE_PRICE, METERS.storage, undefined, period)
			: item(PLAN_PRICE, null, 1, [start, start + 365 * DAY]);
	return {
		id: `sub_${name}`,
		customer: `cus_${name}`,
		livemode: false,
		status: 'active',
		default_payment_method: { type: 'card', customer: `cus_${name}` },
		collection_method: 'charge_automatically',
		ended_at: null,
		cancel_at: null,
		start_date: start,
		cancel_at_period_end: true,
		latest_invoice: null,
		items: {
			has_more: false,
			data: [base, item(DOWNLOAD_PRICE, METERS.download, undefined, period)]
		}
	};
}

// Meters, their events and their summaries. An event whose answer is lost was still recorded.
export function fakeMeters(subscription, loseAnswer) {
	const events = [];
	const keys = new Map();
	const unexpected = [];
	const total = (customer, meter, start, end) =>
		sum(
			events
				.filter((one) => one.customer === customer && one.meter === meter)
				.filter(({ at }) => at >= start && at < end)
				.map(({ quantity }) => quantity)
		);
	const handler = async (request) => {
		const { origin, pathname, searchParams } = new URL(request.url);
		const call = `${request.method} ${pathname}`;
		if (origin === 'https://api.stripe.com') {
			const [, id] = /^GET \/v1\/subscriptions\/(sub_\w+)$/.exec(call) ?? [];
			if (id) return Response.json(subscription(id));
			const [, meterId, summaries] =
				/^GET \/v1\/billing\/meters\/(\w+)(\/event_summaries)?$/.exec(call) ?? [];
			const meter = Object.keys(METERS).find((name) => METERS[name] === meterId);
			if (summaries) {
				const [start, end] = ['start_time', 'end_time'].map((name) =>
					Number(searchParams.get(name))
				);
				const data = [
					{
						meter: meterId,
						livemode: false,
						start_time: start,
						end_time: end,
						aggregated_value: total(searchParams.get('customer'), meter, start, end)
					}
				];
				return Response.json({ data, has_more: false });
			}
			if (meter)
				return Response.json({
					id: meterId,
					livemode: false,
					status: 'active',
					event_name: `${meter}_event`,
					default_aggregation: { formula: 'sum' },
					customer_mapping: { type: 'by_id', event_payload_key: 'stripe_customer_id' },
					value_settings: { event_payload_key: 'value' }
				});
			if (call === 'POST /v1/billing/meter_events') {
				const body = await request.text();
				const form = new URLSearchParams(body);
				const key = request.headers.get('Idempotency-Key');
				if (!keys.has(key)) {
					keys.set(key, body);
					events.push({
						customer: form.get('payload[stripe_customer_id]'),
						meter: form.get('event_name').replace('_event', ''),
						quantity: Number(form.get('payload[value]')),
						at: Number(form.get('timestamp'))
					});
				} else if (keys.get(key) !== body) unexpected.push(`${key} was reused`);
				if (loseAnswer(key)) return new Response(null, { status: 500 });
				return Response.json({ identifier: form.get('identifier'), livemode: false });
			}
		}
		unexpected.push(`${request.method} ${origin}${pathname}`);
		return new Response(null, { status: 500 });
	};
	return { events, unexpected, total, handler };
}

export function accountRows(db, accounts, start) {
	return accounts.flatMap(({ name, plan, tenant, workspace }) => [
		db
			.prepare(
				"INSERT INTO api_workspaces (id, tenant_id, state, created_at) VALUES (?1, ?2, 'active', 1)"
			)
			.bind(workspace, tenant),
		db
			.prepare(
				`INSERT INTO billing_accounts (workspace_id, customer_id, subscription_id, status, plan,
				   plan_snapshot, base_price_id, overage_price_id, contract_started_at, funded_through)
				 VALUES (?1, ?2, ?3, 'active', ?4, ?5, ?6, ?7, ?8, ?9)`
			)
			.bind(
				workspace,
				`cus_${name}`,
				`sub_${name}`,
				plan.id,
				JSON.stringify(plan),
				plan === PAYG ? STORAGE_PRICE : PLAN_PRICE,
				DOWNLOAD_PRICE,
				start,
				plan === PAYG ? null : start + 365 * DAY
			)
	]);
}

export const WEBHOOK_URL = 'http://console.invalid/billing/v1/webhook';

export function webhook(at, event) {
	const body = JSON.stringify({ livemode: false, ...event });
	const tag = createHmac('sha256', billingSettings.STRIPE_WEBHOOK_SECRET)
		.update(`${at}.${body}`)
		.digest('hex');
	return {
		method: 'POST',
		headers: { [FIXTURE_TIME]: String(at * 1000), 'Stripe-Signature': `t=${at},v1=${tag}` },
		body
	};
}

export async function compareWithStripe(api, token, workspace, start) {
	const response = await api.fetch('http://api.invalid/operator/v1/billing/meter-reconciliation', {
		method: 'POST',
		headers: { Authorization: `Bearer ${token}` },
		body: JSON.stringify({ workspace_id: workspace, period_start: start })
	});
	return { status: response.status, json: await response.json() };
}

export function dailyBill(options) {
	test('two months of daily usage match the bill', options, async (t) => {
		await t.test('reports unmatched requests and bytes by UTC day and operation', checkOperations);
		let clock = START;
		let loseNextAnswer = true;

		const subscription = (id) =>
			fakeSubscription(
				ACCOUNTS.find((one) => id === `sub_${one.name}`),
				START,
				CYCLES.find(([, close]) => clock < close) ?? [END, END + 30 * DAY]
			);
		const { events, unexpected, total, handler } = fakeMeters(subscription, () => {
			const lost = loseNextAnswer;
			loseNextAnswer = false;
			return lost;
		});

		const token = randomBytes(32).toString('base64url');
		await withBillingWorker(
			{
				outbound: { handler },
				plane: fakeStorage(ACCOUNTS, () => clock),
				settings: {
					BILLING_METER_EVENTS_ENABLED: 'true',
					OPERATOR_TOKEN_SHA256: createHash('sha256').update(token).digest('hex')
				},
				fixtureClock: true
			},
			async ({ mf, db }) => {
				const statement = (sql, ...values) => db.prepare(sql).bind(...values);
				const { workspace } = ACCOUNTS.find(({ name }) => name === 'operations');
				await db.batch([
					...accountRows(db, ACCOUNTS, START),
					statement(
						`INSERT INTO account_users
						   (id, email, email_key, name, password_hash, email_verified_at, created_at, updated_at)
						 VALUES ('usr_owner', ?1, ?1, 'Fixture', 'x', 1, 1, 1)`,
						`owner${'@'}example.com`
					),
					statement(
						`INSERT INTO api_members (workspace_id, user_id, role, status, created_at)
						 VALUES (?1, 'usr_owner', 'owner', 'active', 1)`,
						workspace
					)
				]);

				const api = await mf.getWorker('api');
				const run = async (at) => {
					clock = at;
					const { outcome } = await api.scheduled({
						scheduledTime: new Date(at * 1000),
						cron: '* * * * *'
					});
					assert.equal(outcome, 'ok');
				};
				const renew = async (at) => {
					clock = at;
					for (const { name } of ACCOUNTS) {
						const response = await mf.dispatchFetch(
							WEBHOOK_URL,
							webhook(at, {
								id: `evt_${name}_${at}`,
								created: at,
								type: 'customer.subscription.updated',
								data: { object: { id: `sub_${name}`, customer: `cus_${name}` } }
							})
						);
						assert.equal(response.status, 204, `${name}: ${await response.text()}`);
					}
				};

				const checkRequests = async (at) => {
					clock = at;
					const date = new Date(at * 1000);
					const iso = date.toISOString();
					const expected = MONTH_REQUESTS[iso.slice(0, 7)][date.getUTCDate() - 1];
					await t.test(`operations customer request total at ${iso}`, async () => {
						const response = await mf.dispatchFetch('http://console.invalid/billing/v1/state', {
							headers: {
								[FIXTURE_TIME]: String(at * 1000),
								Authorization: `Bearer ${assertion(workspace, 'usr_owner', at * 1000)}`
							}
						});
						assert.equal(response.status, 200);
						const { usage } = await response.json();
						assert.equal(usage.requests, expected, iso);
					});
				};

				await renew(START + MINUTE);
				await run(FIRST_DAY + 14 * HOUR);
				for (let day = FIRST_DAY + DAY; day <= CLOSING_DAYS[1] + 2 * DAY; day += DAY) {
					const closing = CLOSING_DAYS.includes(day);
					const hours = closing ? 13 : 1;
					for (let hour = 0; hour < hours; hour++) await run(day + hour * HOUR);
					await checkRequests(day + 12 * HOUR);
					if (closing) {
						await renew(day + TIME_OF_DAY + MINUTE);
						await checkRequests(day + 14 * HOUR);
					}
				}

				await t.test('each day has the storage that was recorded that day', async () => {
					const { results } = await db.prepare('SELECT * FROM billing_storage_daily').all();
					const days = [];
					for (let day = FIRST_DAY; day <= CLOSING_DAYS[1] + 2 * DAY; day += DAY) days.push(day);
					assert.deepEqual(
						sorted(results),
						sorted(
							ACCOUNTS.flatMap((account) =>
								days.map((day) => ({
									workspace_id: account.workspace,
									day,
									stored_bytes: account.usage(day).stored_bytes
								}))
							)
						)
					);
				});

				const billed = ACCOUNTS.flatMap(({ name, workspace, bill }) =>
					bill.flatMap((lines, cycle) =>
						Object.entries(lines).map(([meter, quantity]) => ({
							name,
							workspace,
							cycle,
							meter,
							quantity
						}))
					)
				);
				await t.test('the bill has each day once and charges nothing else', async () => {
					assert.equal(loseNextAnswer, false, 'one answer was lost and its event sent again');
					assert.deepEqual(
						sorted(events),
						sorted(
							billed.map(({ name, cycle, meter, quantity }) => ({
								customer: `cus_${name}`,
								meter,
								quantity,
								at: REPORTED[cycle]
							}))
						)
					);
					const { results } = await db
						.prepare('SELECT workspace_id, start_at, meter, quantity FROM billing_meter_reports')
						.all();
					assert.deepEqual(
						sorted(results),
						sorted(
							billed.map(({ workspace, cycle, meter, quantity }) => ({
								workspace_id: workspace,
								start_at: CYCLES[cycle][0],
								meter,
								quantity
							}))
						)
					);
				});

				const compare = (name, cycle) => {
					const { workspace } = ACCOUNTS.find((one) => one.name === name);
					return compareWithStripe(api, token, workspace, CYCLES[cycle][0]);
				};
				const readback = (name, cycle, period) => {
					const [start, end] = CYCLES[cycle];
					const customer = `cus_${name}`;
					const id = `in_${name}${cycle}`;
					const prices = { storage: STORAGE_PRICE, download: DOWNLOAD_PRICE };
					const line = (meter) => ({
						object: 'line_item',
						invoice: id,
						currency: 'usd',
						pricing: {
							type: 'price_details',
							price_details: { price: prices[meter] },
							unit_amount_decimal: UNIT_CENTS[meter]
						},
						parent: {
							type: 'subscription_item_details',
							subscription_item_details: { subscription: `sub_${name}`, proration: false }
						},
						period: { start, end },
						quantity_decimal: String(total(customer, meter, start, end))
					});
					const invoice = {
						object: 'invoice',
						id,
						livemode: false,
						customer,
						status: 'paid',
						currency: 'usd',
						billing_reason: 'subscription_cycle',
						status_transitions: { finalized_at: end + HOUR },
						parent: {
							type: 'subscription_details',
							subscription_details: { subscription: `sub_${name}` }
						}
					};
					const input = {
						invoice: id,
						customer,
						subscription: `sub_${name}`,
						prices,
						unitCents: UNIT_CENTS,
						period
					};
					return meterInvoiceReadback(input, false, async (path) =>
						path.endsWith('/lines')
							? { object: 'list', has_more: false, data: Object.keys(METERS).map(line) }
							: invoice
					);
				};
				const outcomes = async (name, cycle) => {
					const { status, json } = await compare(name, cycle);
					assert.deepEqual([status, json.status], [200, 'compared'], JSON.stringify(json));
					const { status: invoice } = await readback(name, cycle, json);
					return [json.storage.outcome, json.download.outcome, invoice];
				};

				await t.test('every metered period matches Stripe and its invoice', async () => {
					for (const { name, plan, bill } of ACCOUNTS)
						for (const [cycle, { storage, download }] of bill.entries()) {
							const { status, json } = await compare(name, cycle);
							if (plan === PREPAID) {
								assert.equal(status, 404, 'a prepaid period has no storage meter to compare');
								continue;
							}
							assert.deepEqual(
								[json.storage.report_mb, json.download.report_mb],
								[storage, download]
							);
							assert.deepEqual(await outcomes(name, cycle), [
								'summary_match',
								'summary_match',
								'invoice_match'
							]);
						}
				});

				const report = `kofra-${ACCOUNTS[0].workspace}-${START}-storage`;
				const downloads = () =>
					events.findIndex(
						({ customer, meter, at }) =>
							customer === 'cus_payg' && meter === 'download' && at === REPORTED[0]
					);
				const mismatches = [
					{
						name: 'an event Stripe never counted',
						change: () => events.splice(downloads(), 1),
						found: ['summary_match', 'quantity_mismatch', 'review_required']
					},
					{
						name: 'an event Stripe counted twice',
						change: () => events.push(events[downloads()]),
						found: ['summary_match', 'quantity_mismatch', 'review_required']
					},
					{
						name: 'usage inside the minute of the renewal',
						change: () =>
							events.push({ customer: 'cus_payg', meter: 'storage', quantity: 1, at: RENEWAL + 1 }),
						found: ['boundary_usage', 'summary_match', 'review_required']
					},
					{
						name: 'a delivery Stripe never confirmed',
						change: () =>
							statement(
								'UPDATE billing_meter_delivery SET accepted_at = NULL WHERE identifier = ?1',
								report
							).run(),
						found: ['delivery_unconfirmed', 'summary_match', 'review_required']
					},
					{
						name: 'a missing report',
						change: () =>
							db.batch(
								['billing_meter_delivery', 'billing_meter_reports'].map((table) =>
									statement(`DELETE FROM ${table} WHERE identifier = ?1`, report)
								)
							),
						found: ['report_missing', 'summary_match', 'review_required']
					}
				];
				for (const { name, change, found } of mismatches)
					await t.test(`flags ${name}`, async () => {
						const before = [...events];
						await change();
						try {
							assert.deepEqual(await outcomes('payg', 0), found);
							assert.deepEqual(await outcomes('idle', 0), [
								'summary_match',
								'summary_match',
								'invoice_match'
							]);
						} finally {
							events.splice(0, events.length, ...before);
						}
					});
				assert.deepEqual(unexpected, []);
			}
		);
	});
}
