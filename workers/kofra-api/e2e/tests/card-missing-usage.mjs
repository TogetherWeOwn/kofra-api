import { test } from 'node:test';
import assert from 'node:assert/strict';
import { assertion, FIXTURE_TIME, withBillingWorker } from './checkout-guard.mjs';
import {
	accountRows,
	fakeMeters,
	fakeStorage,
	fakeSubscription,
	PAYG,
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
const REPORTED = date(2, 10, 2);
const STORED_MB = 2_000_000;

const ACCOUNT = withIds(
	{
		name: 'metered',
		plan: PAYG,
		usage: () => ({
			stored_bytes: STORED_MB * 1_000_000,
			downloaded_bytes: 0,
			uploaded_bytes: 0,
			requests_approx: 0
		})
	},
	0
);
const CUSTOMER = `cus_${ACCOUNT.name}`;
const SUBSCRIPTION = `sub_${ACCOUNT.name}`;
const CARD = { type: 'card', customer: CUSTOMER };

// The card belongs to the customer or, with `own`, to the subscription. The first month's usage
// is ready to send at REPORTED, and its first period closes at RENEWAL.
async function withMeteredMonth({ own = false } = {}, steps) {
	let clock = START;
	const stripe = {
		card: true,
		source: null,
		status: 'active',
		readsFail: false,
		loseAnswers: false
	};
	const method = (here) => (stripe.card && here ? CARD : null);
	const { events, unexpected, handler } = fakeMeters(
		() => ({
			...fakeSubscription(
				ACCOUNT,
				START,
				clock < RENEWAL ? [START, RENEWAL] : clock < END ? [RENEWAL, END] : [END, END + 31 * DAY]
			),
			status: stripe.status,
			default_payment_method: method(own)
		}),
		() => stripe.loseAnswers
	);
	const outbound = {
		async handler(request) {
			const { pathname, searchParams } = new URL(request.url);
			if (request.method === 'GET' && pathname === `/v1/customers/${CUSTOMER}`)
				return Response.json({
					id: CUSTOMER,
					livemode: false,
					default_source: stripe.source,
					invoice_settings: { default_payment_method: method(!own) }
				});
			const delivers = pathname === `/v1/subscriptions/${SUBSCRIPTION}` && !searchParams.size;
			if (delivers && stripe.readsFail) return new Response(null, { status: 503 });
			return await handler(request);
		}
	};
	await withBillingWorker(
		{
			outbound,
			plane: fakeStorage([ACCOUNT], () => clock),
			settings: { BILLING_METER_EVENTS_ENABLED: 'true' },
			fixtureClock: true
		},
		async ({ mf, db }) => {
			const days = [];
			for (let day = date(1, 10); day < date(2, 10); day += DAY)
				days.push(
					db
						.prepare('INSERT INTO billing_storage_daily VALUES (?1, ?2, ?3)')
						.bind(ACCOUNT.workspace, day, STORED_MB * 1_000_000)
				);
			await db.batch([
				db
					.prepare(
						`INSERT INTO account_users
						   (id, email, email_key, name, password_hash, email_verified_at, created_at, updated_at)
						 VALUES ('usr_owner', ?1, ?1, 'Fixture', 'x', 1, 1, 1)`
					)
					.bind(`owner${'@'}example.com`),
				...accountRows(db, [ACCOUNT], START),
				db.prepare('UPDATE billing_accounts SET ever_billed = 1, payment_verified = 1'),
				db.prepare(
					`INSERT INTO api_members (workspace_id, user_id, role, status, created_at)
					 SELECT id, 'usr_owner', 'owner', 'active', 1 FROM api_workspaces`
				),
				...days
			]);
			const api = await mf.getWorker('api');
			let sent = 0;
			const event = async (type) => {
				const object = type.startsWith('customer.subscription.')
					? { id: SUBSCRIPTION, customer: CUSTOMER }
					: { id: CUSTOMER };
				const response = await mf.dispatchFetch(
					WEBHOOK_URL,
					webhook(clock, { id: `evt_${++sent}`, created: clock, type, data: { object } })
				);
				assert.equal(response.status, 204, `${type}: ${await response.text()}`);
			};
			const world = {
				db,
				stripe,
				event,
				async cron(at) {
					clock = at;
					const { outcome } = await api.scheduled({
						scheduledTime: new Date(at * 1000),
						cron: '* * * * *'
					});
					assert.equal(outcome, 'ok');
				},
				async setCard(at, card) {
					clock = at;
					stripe.card = card;
					await event(own ? 'customer.subscription.updated' : 'customer.updated');
					const response = await mf.dispatchFetch('http://console.invalid/billing/v1/state', {
						headers: {
							[FIXTURE_TIME]: String(clock * 1000),
							Authorization: `Bearer ${assertion(ACCOUNT.workspace, 'usr_owner', clock * 1000)}`
						}
					});
					const { capacity_status, card_missing } = await response.json();
					assert.deepEqual(
						{ capacity_status, card_missing },
						{
							capacity_status: card || stripe.source ? 'paid' : 'paused',
							card_missing: !card && !stripe.source
						}
					);
				},
				// What Stripe counted, and what Kofra knows that Stripe accepted.
				async expectSent(at) {
					const bill = [
						{ meter: 'download', quantity: 0 },
						{ meter: 'storage', quantity: STORED_MB }
					];
					const byMeter = (a, b) => (a.meter < b.meter ? -1 : 1);
					assert.deepEqual(
						events.toSorted(byMeter),
						at ? bill.map((line) => ({ customer: CUSTOMER, ...line, at })) : []
					);
					const { results } = await db
						.prepare(
							`SELECT meter, quantity, accepted_at IS NOT NULL AS accepted
							 FROM billing_meter_reports LEFT JOIN billing_meter_delivery USING (identifier)
							 ORDER BY meter`
						)
						.all();
					assert.deepEqual(
						results,
						bill.map((line) => ({ ...line, accepted: Number(at !== null) }))
					);
				}
			};
			clock = START + MINUTE;
			await event('customer.subscription.updated');
			await steps(world);
			assert.deepEqual(unexpected, []);
		}
	);
}

export function cardMissingUsage(options) {
	test('usage from before a card was removed is billed once', options, async (t) => {
		for (const [whose, own] of [
			["the customer's default", false],
			["the subscription's own", true]
		]) {
			await t.test(`${whose} card is removed before the first attempt`, () =>
				withMeteredMonth({ own }, async ({ cron, setCard, expectSent }) => {
					await setCard(REPORTED - 30 * MINUTE, false);
					await cron(REPORTED);
					await expectSent(REPORTED);
					await cron(REPORTED + HOUR);
					await setCard(REPORTED + 90 * MINUTE, true);
					await cron(REPORTED + 2 * HOUR);
					await expectSent(REPORTED);
				})
			);

			await t.test(`${whose} card is removed after Stripe failed once`, () =>
				withMeteredMonth({ own }, async ({ stripe, cron, setCard, expectSent }) => {
					stripe.readsFail = true;
					await cron(REPORTED);
					await expectSent(null);
					await setCard(REPORTED + 30 * MINUTE, false);
					stripe.readsFail = false;
					await cron(REPORTED + HOUR);
					await setCard(REPORTED + 90 * MINUTE, true);
					await cron(REPORTED + 2 * HOUR);
					await expectSent(REPORTED);
				})
			);
		}

		await t.test('Stripe fails until the card is back, after the renewal', () =>
			withMeteredMonth({}, async ({ stripe, cron, setCard, expectSent }) => {
				stripe.readsFail = true;
				await cron(REPORTED);
				await setCard(REPORTED + 30 * MINUTE, false);
				for (let at = REPORTED + HOUR; at < RENEWAL + HOUR; at += HOUR) await cron(at);
				await expectSent(null);
				stripe.readsFail = false;
				await setCard(RENEWAL + HOUR, true);
				const next = date(2, 10, 11);
				await cron(next);
				await cron(next + HOUR);
				await expectSent(next);
			})
		);

		await t.test('a legacy source is left after the card is removed', () =>
			withMeteredMonth({}, async ({ stripe, cron, setCard, expectSent }) => {
				stripe.source = { id: 'card_fixture', object: 'card', customer: CUSTOMER };
				await setCard(REPORTED - 30 * MINUTE, false);
				await cron(REPORTED);
				await cron(REPORTED + HOUR);
				await expectSent(REPORTED);
			})
		);

		await t.test('the card is removed after an answer was lost', () =>
			withMeteredMonth({}, async ({ stripe, cron, setCard, expectSent }) => {
				stripe.loseAnswers = true;
				await cron(REPORTED);
				await setCard(REPORTED + 30 * MINUTE, false);
				stripe.loseAnswers = false;
				await cron(REPORTED + HOUR);
				await expectSent(REPORTED);
				await setCard(REPORTED + 90 * MINUTE, true);
				await cron(REPORTED + 2 * HOUR);
				await expectSent(REPORTED);
			})
		);

		await t.test('nothing is sent once the retry window has passed', () =>
			withMeteredMonth({}, async ({ stripe, cron, setCard, expectSent }) => {
				stripe.readsFail = true;
				await cron(REPORTED);
				await setCard(REPORTED + 30 * MINUTE, false);
				await cron(REPORTED + 22 * HOUR);
				stripe.readsFail = false;
				await cron(REPORTED + 23 * HOUR);
				await setCard(REPORTED + 23.5 * HOUR, true);
				await cron(REPORTED + 24 * HOUR);
				await expectSent(null);
			})
		);

		await t.test('nothing is sent once the subscription has ended', () =>
			withMeteredMonth({}, async ({ stripe, event, cron, setCard, expectSent }) => {
				await setCard(REPORTED - 30 * MINUTE, false);
				stripe.status = 'canceled';
				await event('customer.subscription.deleted');
				await cron(REPORTED);
				await cron(REPORTED + HOUR);
				await expectSent(null);
			})
		);

		await t.test('nothing is sent for a subscription that was replaced', () =>
			withMeteredMonth({}, async ({ db, cron, setCard, expectSent }) => {
				await setCard(REPORTED - 30 * MINUTE, false);
				await db.prepare("UPDATE billing_accounts SET subscription_id = 'sub_other'").run();
				await cron(REPORTED);
				await cron(REPORTED + HOUR);
				await expectSent(null);
			})
		);
	});
}
