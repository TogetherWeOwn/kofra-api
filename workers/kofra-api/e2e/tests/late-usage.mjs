import { test } from 'node:test';
import assert from 'node:assert/strict';
import { createHmac } from 'node:crypto';
import { billingSettings } from '../../../../test/fixtures/billing.mjs';
import { FIXTURE_TIME, withBillingWorker } from './checkout-guard.mjs';

const HOUR = 3600;
const DAY = 24 * HOUR;
const MIDNIGHT = Date.UTC(2027, 0, 15) / 1000;
const START = MIDNIGHT + 13 * HOUR;
const END = START + 20 * HOUR;
const EARLIER = START - 4 * HOUR;
const FIRST_RUN = MIDNIGHT + DAY;
const LAST_RUN = END + 34 * DAY - HOUR;
const WEBHOOK_LEAD = 10 * 60;
const FINAL_AT = MIDNIGHT + 3 * DAY + 40 * HOUR;

const BYTES_PER_MB = 1_000_000;
const DAILY_DOWNLOADS_MB = [5_000_000, 6_000_000, 7_000_000, 0];
const FREE_DOWNLOADS_PER_PERIOD_MB = 2_000_000;
const FIRST_DAY_BILLED_MB = 5_000_000 - FREE_DOWNLOADS_PER_PERIOD_MB;
const NEXT_TWO_DAYS_BILLED_MB = 13_000_000 - FREE_DOWNLOADS_PER_PERIOD_MB;

const PRICES = JSON.parse(billingSettings.STRIPE_PRICE_IDS);
const PLAN = JSON.stringify({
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
});

function cases() {
	const arrivals = [];
	for (let at = FIRST_RUN; at < LAST_RUN; at += DAY) arrivals.push(at);
	return [
		{ name: 'same_day', contract: START, end: START + HOUR },
		{ name: 'opening', contract: START },
		{
			name: 'before_start_date',
			contract: START,
			started: START,
			reportedBy: MIDNIGHT + 5 * DAY,
			report: { at: MIDNIGHT + 5 * DAY, quantity: FIRST_DAY_BILLED_MB }
		},
		{
			name: 'retained_contract_start',
			contract: START,
			started: EARLIER,
			reportedBy: MIDNIGHT + 6 * DAY,
			report: { at: MIDNIGHT + 6 * DAY, quantity: FIRST_DAY_BILLED_MB }
		},
		{
			name: 'unfinished',
			contract: START,
			end: MIDNIGHT + 3 * DAY + HOUR,
			report: { at: FINAL_AT, quantity: NEXT_TWO_DAYS_BILLED_MB }
		},
		...[...arrivals, LAST_RUN].map((at, i) => ({
			name: `late${i}`,
			contract: i % 2 ? EARLIER : null,
			reportedBy: at,
			staggeredStart: at === LAST_RUN ? 0 : at - HOUR,
			report: { at, quantity: FIRST_DAY_BILLED_MB }
		}))
	].map((one, i) => ({
		end: END,
		staggeredStart: 0,
		started: EARLIER,
		...one,
		tenant: `t_${(i + 1).toString(16).padStart(16, '0')}`
	}));
}

export function lateUsage(options) {
	test('usage recorded late is reported once, by the next hourly run', options, async () => {
		const all = cases();
		const named = (id) => all.find(({ name }) => id.slice(4) === name);
		const unfinished = all.find(({ name }) => name === 'unfinished').tenant;
		const sent = [];
		const unexpected = [];
		let clock = 0;

		const plane = (request) => {
			const url = new URL(request.url);
			const [, tenant, route] = /^\/v1\/tenants\/(t_[0-9a-f]{16})(\/.*)$/.exec(url.pathname);
			if (route === '/usage')
				return Response.json({
					as_of_ms: clock * 1000,
					stored_bytes: 0,
					object_count: 0,
					storage_limit_bytes: 1e12,
					upload_24h: null,
					downloads: null,
					open_uploads: null
				});
			assert.equal(route, '/usage/days');
			const after = Date.parse(url.searchParams.get('after_day')) / 1000;
			const items = DAILY_DOWNLOADS_MB.map((mb, i) => ({
				day: MIDNIGHT + i * DAY,
				downloaded_bytes: mb * BYTES_PER_MB
			}))
				.filter(({ day }) => day > after && day <= clock)
				.map(({ day, downloaded_bytes }) => ({
					day: new Date(day * 1000).toISOString().slice(0, 10),
					status:
						clock >= day + DAY && (tenant !== unfinished || clock >= FINAL_AT)
							? 'final'
							: 'provisional',
					requests_approx: 1,
					peak_stored_bytes: 0,
					uploaded_bytes: 0,
					downloaded_bytes
				}));
			return Response.json({ items, next: null });
		};

		const subscription = (id, expanded) => {
			const { started } = named(id);
			const [start, end] = expanded ? [EARLIER, START] : [clock - DAY, clock + 10 * DAY];
			const item = (price, meter, quantity) => ({
				price: { id: price, unit_amount: 6000, recurring: { meter } },
				quantity,
				current_period_start: start,
				current_period_end: end
			});
			return {
				id,
				customer: `cus_${id.slice(4)}`,
				livemode: false,
				status: 'active',
				default_payment_method: null,
				collection_method: 'charge_automatically',
				ended_at: null,
				cancel_at: null,
				start_date: started,
				cancel_at_period_end: true,
				latest_invoice: null,
				items: {
					has_more: false,
					data: [
						item(PRICES.STRIPE_PRICE_PLAN_12M, null, 1),
						item(
							PRICES.STRIPE_PRICE_DOWNLOAD_OVERAGE,
							billingSettings.STRIPE_METER_DOWNLOAD,
							undefined
						)
					]
				}
			};
		};
		const outbound = {
			async handler(request) {
				const { origin, pathname, searchParams } = new URL(request.url);
				const id = /^\/v1\/subscriptions\/(sub_\w+)$/.exec(pathname)?.[1];
				if (origin === 'https://api.stripe.com') {
					if (request.method === 'GET' && id)
						return Response.json(subscription(id, searchParams.has('expand[]')));
					if (pathname === `/v1/billing/meters/${billingSettings.STRIPE_METER_DOWNLOAD}`)
						return Response.json({
							id: billingSettings.STRIPE_METER_DOWNLOAD,
							livemode: false,
							status: 'active',
							event_name: 'download_event',
							default_aggregation: { formula: 'sum' },
							customer_mapping: { type: 'by_id', event_payload_key: 'stripe_customer_id' },
							value_settings: { event_payload_key: 'value' }
						});
					if (pathname === '/v1/billing/meter_events') {
						const arrivedAt = clock;
						const form = new URLSearchParams(await request.text());
						sent.push({
							name: form.get('payload[stripe_customer_id]').slice(4),
							quantity: Number(form.get('payload[value]')),
							at: Number(form.get('timestamp')),
							arrivedAt
						});
						return Response.json({ identifier: form.get('identifier'), livemode: false });
					}
				}
				unexpected.push(`${request.method} ${origin}${pathname}`);
				return new Response(null, { status: 500 });
			}
		};

		await withBillingWorker(
			{
				outbound,
				plane,
				settings: { BILLING_METER_EVENTS_ENABLED: 'true' },
				fixtureClock: true
			},
			async ({ mf, db }) => {
				const statement = (sql, ...values) => db.prepare(sql).bind(...values);
				await db.batch(
					all.flatMap(({ name, tenant, contract, end, staggeredStart }) => [
						statement(
							"INSERT INTO api_workspaces (id, tenant_id, state, created_at) VALUES (?1, ?2, 'active', 1)",
							`ws_${name}`,
							tenant
						),
						statement(
							`INSERT INTO billing_accounts (workspace_id, customer_id, subscription_id, status, plan,
							   plan_snapshot, base_price_id, overage_price_id, contract_started_at, funded_through)
							 VALUES (?1, ?2, ?3, 'active', 'plan-12m', ?4, ?5, ?6, ?7, ?8)`,
							`ws_${name}`,
							`cus_${name}`,
							`sub_${name}`,
							PLAN,
							PRICES.STRIPE_PRICE_PLAN_12M,
							PRICES.STRIPE_PRICE_DOWNLOAD_OVERAGE,
							contract,
							START + 365 * DAY
						),
						statement(
							`INSERT INTO billing_usage_periods (workspace_id, start_at, end_at, customer_id,
							   subscription_id, plan, plan_snapshot, download_meter_id, next_check_at)
							 VALUES (?1, ?2, ?3, ?4, ?5, 'plan-12m', ?6, ?7, ?8)`,
							`ws_${name}`,
							START,
							end,
							`cus_${name}`,
							`sub_${name}`,
							PLAN,
							billingSettings.STRIPE_METER_DOWNLOAD,
							staggeredStart
						),
						...DAILY_DOWNLOADS_MB.map((_, i) =>
							statement(
								'INSERT INTO billing_storage_daily VALUES (?1, ?2, 0)',
								`ws_${name}`,
								MIDNIGHT + i * DAY
							)
						)
					])
				);

				const api = await mf.getWorker('api');
				const run = async (at) => {
					clock = at;
					const { outcome } = await api.scheduled({
						scheduledTime: new Date(at * 1000),
						cron: '* * * * *'
					});
					assert.equal(outcome, 'ok');
				};
				const recordEarlierPeriod = async (name, deliveredAt) => {
					clock = deliveredAt;
					const body = JSON.stringify({
						id: `evt_${name}`,
						created: deliveredAt,
						livemode: false,
						type: 'customer.subscription.updated',
						data: { object: { id: `sub_${name}`, customer: `cus_${name}` } }
					});
					const tag = createHmac('sha256', billingSettings.STRIPE_WEBHOOK_SECRET)
						.update(`${deliveredAt}.${body}`)
						.digest('hex');
					const response = await mf.dispatchFetch('http://console.invalid/billing/v1/webhook', {
						method: 'POST',
						headers: {
							[FIXTURE_TIME]: String(deliveredAt * 1000),
							'Stripe-Signature': `t=${deliveredAt},v1=${tag}`
						},
						body
					});
					assert.equal(response.status, 204, `${name}: ${await response.text()}`);
					const row = await statement(
						'SELECT end_at FROM billing_usage_periods WHERE workspace_id = ?1 AND start_at = ?2',
						`ws_${name}`,
						EARLIER
					).first();
					assert.deepEqual(row, { end_at: START }, `${name}: the earlier period is recorded`);
					const event = await statement(
						'SELECT received_at, processed_at FROM billing_webhook_events WHERE id = ?1',
						`evt_${name}`
					).first();
					assert.deepEqual(event, { received_at: deliveredAt, processed_at: deliveredAt });
				};

				await run(FIRST_RUN - HOUR);
				for (let at = FIRST_RUN; at <= LAST_RUN + HOUR; at += HOUR) {
					for (const { name, reportedBy } of all)
						if (reportedBy === at) await recordEarlierPeriod(name, at - WEBHOOK_LEAD);
					await run(at);
				}

				const byName = (a, b) => (a.name < b.name ? -1 : 1);
				const expected = all
					.filter(({ report }) => report)
					.map(({ name, report }) => ({ name, ...report }))
					.sort(byName);
				const { results } = await db
					.prepare(
						`SELECT substr(workspace_id, 4) AS name, start_at, meter, quantity, event_at, accepted_at
						 FROM billing_meter_reports LEFT JOIN billing_meter_delivery USING (identifier)`
					)
					.all();
				assert.deepEqual(
					results.sort(byName),
					expected.map(({ name, at, quantity }) => ({
						name,
						start_at: START,
						meter: 'download',
						quantity,
						event_at: at,
						accepted_at: at
					}))
				);
				assert.deepEqual(
					sent.sort(byName),
					expected.map(({ name, quantity, at }) => ({ name, quantity, at, arrivedAt: at }))
				);
				assert.deepEqual(unexpected, []);
			}
		);
	});
}
