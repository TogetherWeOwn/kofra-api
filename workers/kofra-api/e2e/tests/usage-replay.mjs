import { test } from 'node:test';
import assert from 'node:assert/strict';
import { createHash, randomBytes } from 'node:crypto';
import { assertion, FIXTURE_ERRORS, FIXTURE_TIME, withBillingWorker } from './checkout-guard.mjs';
import {
	accountRows,
	closed,
	compareWithStripe,
	fakeMeters,
	fakeStorage,
	fakeSubscription,
	PAYG,
	PREPAID,
	sorted,
	webhook,
	WEBHOOK_URL,
	withIds
} from './daily-bill.mjs';

const MINUTE = 60;
const HOUR = 60 * MINUTE;
const DAY = 24 * HOUR;
const date = (month, day, hour = 0, minute = 0) =>
	Date.UTC(2027, month - 1, day, hour, minute) / 1000;
const [START, RENEWAL, END] = [date(1, 10, 9, 20), date(2, 10, 9, 20), date(3, 10, 9, 20)];
const CYCLES = [
	[START, RENEWAL],
	[RENEWAL, END]
];
const LAST_RUN = date(3, 14, 7);
const CHECKED = [date(2, 12, 7, 30), date(2, 26, 7, 30), date(3, 13, 7, 30)];

const GB = 1_000_000_000;
const usage = (day) => {
	const n = (day - date(1, 10)) / DAY;
	return {
		stored_bytes: (3000 + n) * GB,
		downloaded_bytes: (500 + n) * GB,
		uploaded_bytes: 7 * GB,
		requests_approx: 1000 + n
	};
};

// Worked out by hand from the daily figures above, in MB. The first cycle bills 11 January to
// 9 February: 3,015.5 GB stored on average and 15,465 GB downloaded. The second bills
// 10 February to 9 March: 3,044.5 GB and 15,246 GB. Twice the stored amount is free to
// download, or 2,000 GB on the prepaid plan.
const METERED = [
	{ storage: 3_015_500, download: 9_434_000 },
	{ storage: 3_044_500, download: 9_157_000 }
];
const OVERAGE = [{ download: 13_465_000 }, { download: 13_246_000 }];

const MISSING_USAGE = 'cron: billing usage report is missing daily usage';
const MISSING_PERIOD = 'cron: billing usage period is missing';
const FAILED = RENEWAL + HOUR + 10 * MINUTE;
const RECOVERED = date(3, 12, 12);
const RESENT = date(2, 20, 12);

// `invoicedIn` is the cycle whose invoice carries each cycle's usage. `gap` holds the message
// and the time in which every run logs it, and `months` what the customer sees on each of the
// CHECKED days: whole GB stored on average and requests, both since the start of the month.
const MONTHS = [
	[3027, 11_297],
	[3034, 25_850],
	[3055, 12_666]
];
const PAID = ['paid', 'paid', 'paid'];
const MATCH = ['summary_match', 'summary_match'];
const ACCOUNTS = [
	{ name: 'steady', invoicedIn: [0, 1], stripe: MATCH },
	{
		name: 'down_every_night',
		down: (at) => at % DAY < 6 * HOUR,
		invoicedIn: [0, 1],
		stripe: MATCH
	},
	{
		name: 'renewed_late',
		renewed: RESENT,
		invoicedIn: [0, 1],
		stripe: MATCH,
		gap: [MISSING_PERIOD, RENEWAL + 2 * DAY, RESENT]
	},
	{
		name: 'payment_failed',
		plan: PREPAID,
		failed: true,
		bill: OVERAGE,
		invoicedIn: [0, 1],
		capacity: ['paid', 'paused', 'paid']
	},
	{
		name: 'day_found_later',
		status: (day, at) => (day !== date(2, 3) || at >= date(2, 15)) && closed(day, at),
		invoicedIn: [1, 1],
		stripe: ['quantity_mismatch', 'quantity_mismatch'],
		gap: [MISSING_USAGE, date(2, 12), date(2, 15)],
		months: [[3027, null], MONTHS[1], MONTHS[2]]
	},
	{
		name: 'storage_never_sampled',
		down: (at) => at >= date(2, 4) && at < date(2, 5),
		invoicedIn: [null, 1],
		stripe: ['report_missing', 'summary_match'],
		gap: [MISSING_USAGE, date(2, 12), Infinity],
		months: [[null, 11_297], [null, 25_850], MONTHS[2]]
	},
	{
		name: 'day_never_final',
		status: (day, at) => (day === date(2, 20) ? 'under_review' : closed(day, at)),
		invoicedIn: [0, null],
		stripe: ['summary_match', 'report_missing'],
		gap: [MISSING_USAGE, date(3, 12), Infinity],
		months: [MONTHS[0], [3034, null], MONTHS[2]]
	}
]
	.map(withIds)
	.map((one) => ({
		plan: PAYG,
		usage,
		bill: METERED,
		renewed: RENEWAL + MINUTE,
		capacity: PAID,
		months: MONTHS,
		...one
	}));

const cronRuns = [];
for (let day = date(1, 10); day <= LAST_RUN; day += DAY)
	for (let hour = 0; hour < 24; hour++) {
		const at = day + hour * HOUR;
		const closing = day === date(2, 10) || day === date(3, 10);
		if (at > START && at <= LAST_RUN && (closing ? hour <= 10 : hour === 1 || hour === 7))
			cronRuns.push(at);
	}

const history = ACCOUNTS.flatMap(({ name, failed, renewed }) => {
	const customer = `cus_${name}`;
	const event = (at, type, object, created = at) => ({
		at,
		event: {
			id: `evt_${name}_${type.replaceAll('.', '_')}_${created}`,
			created,
			type,
			data: { object: { customer, ...object } }
		}
	});
	const updated = (at, created) =>
		event(at, 'customer.subscription.updated', { id: `sub_${name}` }, created);
	const invoice = { id: `in_${name}`, subscription: `sub_${name}` };
	return [
		updated(START + MINUTE),
		updated(renewed, RENEWAL + MINUTE),
		updated(END + MINUTE),
		...(failed
			? [
					event(FAILED, 'invoice.payment_failed', invoice),
					event(RECOVERED, 'invoice.paid', invoice)
				]
			: [])
	];
}).sort((a, b) => a.at - b.at);

// The same history, delivered either once or as Stripe and Cron can also deliver it: every run
// and webhook twice at the same time and then again, each webhook under a second event ID as
// well, and every answer lost in the hour in which a meter event first arrives.
async function replay(repeats) {
	let clock = START;
	const subscription = (id) => {
		const account = ACCOUNTS.find(({ name }) => id === `sub_${name}`);
		const period = CYCLES.find(([, close]) => clock < close) ?? [END, END + 31 * DAY];
		const unpaid = account.failed && clock >= FAILED && clock < RECOVERED;
		return {
			...fakeSubscription(account, START, period),
			...(unpaid && {
				status: 'past_due',
				latest_invoice: {
					id: `in_${account.name}`,
					status: 'open',
					amount_paid: 0,
					collection_method: 'charge_automatically',
					lines: { data: [], has_more: false },
					total_taxes: null
				}
			})
		};
	};
	const arrived = new Map();
	const { events, unexpected, handler } = fakeMeters(subscription, (key) => {
		if (!arrived.has(key)) arrived.set(key, clock);
		return repeats && arrived.get(key) === clock;
	});
	const token = randomBytes(32).toString('base64url');
	return await withBillingWorker(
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
			const owner = `owner${'@'}example.com`;
			await db.batch([
				db
					.prepare(
						`INSERT INTO account_users
				   (id, email, email_key, name, password_hash, email_verified_at, created_at, updated_at)
				 VALUES ('usr_owner', ?1, ?1, 'Fixture', 'x', 1, 1, 1)`
					)
					.bind(owner),
				...accountRows(db, ACCOUNTS, START),
				db.prepare('UPDATE billing_accounts SET ever_billed = 1, payment_verified = 1'),
				db.prepare(
					`INSERT INTO api_members (workspace_id, user_id, role, status, created_at)
			 SELECT id, 'usr_owner', 'owner', 'active', 1 FROM api_workspaces`
				)
			]);

			const api = await mf.getWorker('api');
			const run = async () => {
				const { outcome } = await api.scheduled({
					scheduledTime: new Date(clock * 1000),
					cron: '* * * * *'
				});
				assert.equal(outcome, 'ok');
			};
			const send = async (event) =>
				(await mf.dispatchFetch(WEBHOOK_URL, webhook(clock, event))).status;
			const deliver = async (event) => assert.equal(await send(event), 204, event.id);
			const summaries = [];
			const steps = [
				...cronRuns.map((at) => ({
					at,
					async take() {
						if (repeats) await Promise.all([run(), run()]);
						await run();
					}
				})),
				...history.map(({ at, event }) => ({
					at,
					async take() {
						// Of two deliveries at once, the account's lease refuses one, and Stripe sends it again.
						if (repeats)
							for (const status of await Promise.all([send(event), send(event)]))
								assert.ok([204, 503].includes(status), `${event.id}: ${status}`);
						await deliver(event);
						if (repeats) await deliver({ ...event, id: `${event.id}_again` });
					}
				})),
				...CHECKED.map((at) => ({
					at,
					async take() {
						for (const { name, workspace } of ACCOUNTS) {
							const response = await mf.dispatchFetch('http://console.invalid/billing/v1/state', {
								headers: {
									[FIXTURE_TIME]: String(clock * 1000),
									Authorization: `Bearer ${assertion(workspace, 'usr_owner', clock * 1000)}`
								}
							});
							const { capacity_status, usage: month } = await response.json();
							assert.equal(response.status, 200, name);
							summaries.push([name, at, capacity_status, month.stored_gb_month, month.requests]);
						}
					}
				}))
			].sort((a, b) => a.at - b.at);
			for (const { at, take } of steps) {
				clock = at;
				await take();
			}

			const cycle = (at) => CYCLES.findIndex(([start, end]) => at >= start && at < end);
			const bill = async () => {
				const { results } = await db
					.prepare(
						`SELECT customer_id, start_at, meter, quantity, event_at, accepted_at IS NOT NULL AS accepted
				 FROM billing_meter_reports LEFT JOIN billing_meter_delivery USING (identifier)`
					)
					.all();
				return {
					invoiced: sorted(
						events.map(({ customer, meter, quantity, at }) => [
							customer,
							cycle(at),
							meter,
							quantity
						])
					),
					reports: sorted(
						results.map(({ customer_id, start_at, meter, quantity, event_at, accepted }) => [
							customer_id,
							cycle(start_at),
							cycle(event_at),
							meter,
							quantity,
							accepted
						])
					)
				};
			};
			const result = { ...(await bill()), summaries };
			if (repeats) {
				for (const { event } of history) await deliver(event);
				clock += HOUR;
				await run();
				assert.deepEqual(await bill(), { invoiced: result.invoiced, reports: result.reports });
			}

			result.comparisons = [];
			for (const { name, workspace } of ACCOUNTS.filter(({ stripe }) => stripe))
				for (const [i, [start]] of CYCLES.entries()) {
					const { status, json } = await compareWithStripe(api, token, workspace, start);
					assert.equal(status, 200, name);
					result.comparisons.push([name, i, json.storage?.outcome, json.download?.outcome]);
				}
			const errors = await mf.dispatchFetch(`http://console.invalid${FIXTURE_ERRORS}`);
			result.errors = (await errors.json()).filter(({ at }) => at <= LAST_RUN);
			assert.deepEqual(unexpected, []);
			return result;
		}
	);
}

export function usageReplay(options) {
	test('a replayed usage history gives the same bill and reports every gap', options, async (t) => {
		const replays = [
			['delivered once', true, await replay(false)],
			['repeated, overlapping and with lost answers', false, await replay(true)]
		];
		const open = (message, at) =>
			ACCOUNTS.filter(({ gap }) => gap?.[0] === message && at > gap[1] && at < gap[2]).length;
		const lines = ACCOUNTS.flatMap(({ name, bill, invoicedIn }) =>
			invoicedIn.flatMap((invoice, used) =>
				invoice === null
					? []
					: Object.entries(bill[used]).map(([meter, quantity]) => ({
							customer: `cus_${name}`,
							used,
							invoice,
							meter,
							quantity
						}))
			)
		);
		for (const [how, exact, replayed] of replays) {
			await t.test(`${how}: the bill matches the recorded usage`, () => {
				assert.deepEqual(
					replayed.invoiced,
					sorted(
						lines.map(({ customer, invoice, meter, quantity }) => [
							customer,
							invoice,
							meter,
							quantity
						])
					)
				);
				assert.deepEqual(
					replayed.reports,
					sorted(
						lines.map(({ customer, used, invoice, meter, quantity }) => [
							customer,
							used,
							invoice,
							meter,
							quantity,
							1
						])
					)
				);
			});

			await t.test(`${how}: customers see their capacity, and a gap instead of a zero`, () => {
				assert.deepEqual(
					replayed.summaries,
					CHECKED.flatMap((at, i) =>
						ACCOUNTS.map(({ name, capacity, months }) => [name, at, capacity[i], ...months[i]])
					)
				);
			});

			await t.test(`${how}: the comparison with Stripe names each period with a gap`, () => {
				assert.deepEqual(
					replayed.comparisons,
					ACCOUNTS.filter(({ stripe }) => stripe).flatMap(({ name, stripe }) =>
						stripe.map((outcome, i) => [name, i, outcome, outcome])
					)
				);
			});

			await t.test(`${how}: every hourly run reports each open gap`, () => {
				for (const message of [MISSING_USAGE, MISSING_PERIOD])
					assert.deepEqual(
						cronRuns.map((at) => {
							const reports = replayed.errors.filter(
								(one) => one.at === at && one.message === message
							).length;
							return [at, exact ? reports : Math.min(reports, open(message, at))];
						}),
						cronRuns.map((at) => [at, open(message, at)]),
						message
					);
			});
		}
	});
}
