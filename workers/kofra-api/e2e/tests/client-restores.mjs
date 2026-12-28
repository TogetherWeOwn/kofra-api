import { test } from 'node:test';
import assert from 'node:assert/strict';
import { createHash, randomBytes, randomUUID } from 'node:crypto';
import { billingSettings } from '../../../../test/fixtures/billing.mjs';
import { assertion, FIXTURE_TIME, withBillingWorker } from './checkout-guard.mjs';

const MINUTE = 60;
const HOUR = 60 * MINUTE;
const DAY = 24 * HOUR;
const MB = 1_000_000;
const TIME_OF_DAY = 13 * HOUR + 37 * MINUTE + 21;
const FIRST_DAY = Date.UTC(2027, 2, 1) / 1000;
const RESTORE_DAY = Date.UTC(2027, 2, 10) / 1000;
const CLOSING_DAY = Date.UTC(2027, 3, 1) / 1000;
const NEXT_CLOSING_DAY = Date.UTC(2027, 4, 1) / 1000;
const [START, RENEWAL, END] = [FIRST_DAY, CLOSING_DAY, NEXT_CLOSING_DAY].map(
	(day) => day + TIME_OF_DAY
);

const PRICES = JSON.parse(billingSettings.STRIPE_PRICE_IDS);
const METERS = { storage: 'mtr_storage', download: billingSettings.STRIPE_METER_DOWNLOAD };
const PLAN = {
	id: 'payg-1m',
	label: 'Metered',
	setting: 'STRIPE_PRICE_PAYG_1M',
	product: 'payg',
	months: 1,
	capacity_tb: null,
	cents: 600,
	minimum_monthly_cents: 1000,
	first_term: null,
	founders_cap: null
};

// Every account uses the same bucket name and object keys, so only the sizes and contents show
// whose data an answer holds. The bill is worked out by hand, in MB: each client downloads
// everything once, and downloads beyond twice the stored amount are charged.
const KEYS = [1, 2, 3, 4, 5].map((n) => `backup/part-${n}`);
const ACCOUNTS = [
	{ name: 'alpha', partMb: 400_000, clients: 3, bill: { storage: 2_000_015, download: 2_000_015 } },
	{ name: 'bravo', partMb: 500_000, clients: 4, bill: { storage: 2_500_015, download: 5_000_030 } },
	{ name: 'delta', partMb: 600_000, clients: 3, bill: { storage: 3_000_015, download: 3_000_015 } },
	{ name: 'quiet', partMb: 700_000, clients: 0, bill: { storage: 3_500_015, download: 0 } }
].map((one, i) => {
	const id = String(i + 1);
	const objects = KEYS.map((key, n) => ({ key, size_bytes: (one.partMb + n + 1) * MB }));
	return {
		...one,
		tenant: `t_${id.padStart(16, '0')}`,
		workspace: `ws_${id.padStart(26, '0')}`,
		user: `usr_${id.padStart(26, '0')}`,
		buckets: ['backups', `only-${one.name}`].map((name, n) => ({
			id: `b_${id}${n}${'0'.repeat(14)}`,
			name
		})),
		objects,
		stored: objects.reduce((total, { size_bytes }) => total + size_bytes, 0),
		downloaded: new Map()
	};
});
const [alpha, bravo, delta] = ACCOUNTS;
const RESTORING = ACCOUNTS.filter(({ clients }) => clients);
const sorted = (rows) => rows.map((row) => JSON.stringify(row)).sort();
const day = (at) => at - (at % DAY);

export function clientRestores(options) {
	test('clients of several accounts restore at once', options, async (t) => {
		let clock = START;
		let hidden = true;
		const outage = new Set();
		const wrong = [];
		const urls = new Map();

		// Hold the first presign from each tenant until all three overlap. Release
		// outstanding requests even if a client fails before reaching storage.
		const arrivals = new Set();
		const gate = Promise.withResolvers();
		let overlapped = false;
		const together = async (account) => {
			if (arrivals.has(account)) return;
			arrivals.add(account);
			if (arrivals.size === RESTORING.length) gate.resolve(true);
			overlapped = await gate.promise;
		};

		const usageDays = (account, after) => {
			const items = [];
			for (let at = after + DAY; at <= day(clock) && items.length < 33; at += DAY) {
				if (hidden && account === delta && at === RESTORE_DAY) continue;
				items.push({
					day: new Date(at * 1000).toISOString().slice(0, 10),
					status: clock >= at + DAY + 2 * HOUR ? 'final' : 'provisional',
					requests_approx: 1,
					peak_stored_bytes: account.stored,
					uploaded_bytes: 0,
					downloaded_bytes: account.downloaded.get(at) ?? 0
				});
			}
			return Response.json({ items, next: null });
		};
		const plane = async (request) => {
			const url = new URL(request.url);
			const [, tenant, route = ''] =
				/^\/v1\/tenants\/(t_[0-9a-f]{16})(\/.*)?$/.exec(url.pathname) ?? [];
			const account = ACCOUNTS.find((one) => one.tenant === tenant);
			const call = `${request.method} ${route}`;
			if (call === 'GET ')
				return Response.json({
					id: tenant,
					state: 'active',
					access: 'full',
					created_at_ms: FIRST_DAY * 1000,
					limits: {
						storage_bytes: 1e15,
						upload_24h_bytes: null,
						download_allowance_bytes: null,
						active_keys: 20
					},
					suspension: null,
					deletion: null
				});
			if (call === 'GET /usage')
				return Response.json({
					as_of_ms: clock * 1000,
					stored_bytes: account.stored,
					object_count: KEYS.length,
					storage_limit_bytes: 1e15,
					upload_24h: null,
					downloads: {
						period_start_ms: START * 1000,
						allowance_bytes: null,
						used_bytes: [...account.downloaded.values()].reduce((a, b) => a + b, 0)
					},
					open_uploads: null
				});
			if (call === 'GET /usage/days')
				return usageDays(account, Date.parse(url.searchParams.get('after_day')) / 1000);
			if (call === 'GET /buckets') {
				const names = url.searchParams.getAll('name');
				const items = account.buckets
					.filter(({ name }) => names.includes(name))
					.map((bucket) => ({
						...bucket,
						created_at_ms: FIRST_DAY * 1000,
						stored_bytes: account.stored,
						object_count: KEYS.length
					}));
				return Response.json({ items, next: null });
			}
			const body = await request.json();
			if (request.headers.get('Kofra-Acting-Owner-Ref') !== account.user)
				wrong.push(`${account.name} was read for another member`);
			if (body.bucket_id !== account.buckets[0].id)
				wrong.push(`${account.name} was asked for ${body.bucket_id}`);
			if (call === 'POST /objects/list') {
				const from = body.after ? KEYS.indexOf(body.after) + 1 : 0;
				const objects = account.objects
					.slice(from, from + body.limit)
					.map((one) => ({ ...one, last_modified_ms: FIRST_DAY * 1000 }));
				const next = from + body.limit < KEYS.length ? objects.at(-1).key : null;
				return Response.json({ objects, prefixes: [], next });
			}
			assert.equal(call, 'POST /objects/presign');
			await together(account);
			if (outage.has(account) && body.key !== KEYS[0])
				return new Response(null, { status: 503, headers: { 'Retry-After': '7' } });
			const signature = randomUUID();
			urls.set(signature, { account, key: body.key });
			return Response.json({
				url: `https://s3.example.com/backups/${body.key}?X-Amz-Signature=${signature}`,
				expires_at_ms: (clock + body.expires_s) * 1000
			});
		};
		// The storage server: whoever holds a URL gets the object that was signed, and its bytes
		// count for the account that signed it.
		const download = (url) => {
			const { account, key } = urls.get(new URL(url).searchParams.get('X-Amz-Signature'));
			const { size_bytes } = account.objects.find((one) => one.key === key);
			const today = day(clock);
			account.downloaded.set(today, (account.downloaded.get(today) ?? 0) + size_bytes);
			return `${account.name} ${key}`;
		};

		const events = [];
		const sent = new Set();
		const stripe = async (request) => {
			const { origin, pathname, searchParams } = new URL(request.url);
			const call = `${request.method} ${origin}${pathname}`;
			const [, name] =
				/^GET https:\/\/api\.stripe\.com\/v1\/subscriptions\/sub_(\w+)$/.exec(call) ?? [];
			if (name) {
				const [start, end] = clock < RENEWAL ? [START, RENEWAL] : [RENEWAL, END];
				return Response.json({
					id: `sub_${name}`,
					customer: `cus_${name}`,
					livemode: false,
					status: 'active',
					cancel_at: null,
					items: {
						has_more: false,
						data: Object.values(METERS).map((meter) => ({
							price: { id: `price_${meter}`, unit_amount: null, recurring: { meter } },
							current_period_start: start,
							current_period_end: end
						}))
					}
				});
			}
			const [, meterId, summaries] =
				/^GET https:\/\/api\.stripe\.com\/v1\/billing\/meters\/(\w+)(\/event_summaries)?$/.exec(
					call
				) ?? [];
			const meter = Object.keys(METERS).find((one) => METERS[one] === meterId);
			if (meter && summaries) {
				const customer = searchParams.get('customer');
				const start = Number(searchParams.get('start_time'));
				const end = Number(searchParams.get('end_time'));
				const total = events
					.filter((event) => event.customer === customer && event.meter === meter)
					.filter(({ at }) => at >= start && at < end)
					.reduce((sum, { quantity }) => sum + quantity, 0);
				return Response.json({
					has_more: false,
					data: [
						{
							meter: METERS[meter],
							livemode: false,
							start_time: start,
							end_time: end,
							aggregated_value: total
						}
					]
				});
			}
			if (meter)
				return Response.json({
					id: METERS[meter],
					livemode: false,
					status: 'active',
					event_name: `${meter}_event`,
					default_aggregation: { formula: 'sum' },
					customer_mapping: { type: 'by_id', event_payload_key: 'stripe_customer_id' },
					value_settings: { event_payload_key: 'value' }
				});
			if (call === 'POST https://api.stripe.com/v1/billing/meter_events') {
				const form = new URLSearchParams(await request.text());
				const key = request.headers.get('Idempotency-Key');
				if (!sent.has(key))
					events.push({
						customer: form.get('payload[stripe_customer_id]'),
						meter: form.get('event_name').replace('_event', ''),
						quantity: Number(form.get('payload[value]')),
						at: Number(form.get('timestamp'))
					});
				sent.add(key);
				return Response.json({ identifier: form.get('identifier'), livemode: false });
			}
			wrong.push(call);
			return new Response(null, { status: 500 });
		};

		const operator = randomBytes(32).toString('base64url');
		await withBillingWorker(
			{
				outbound: { handler: stripe },
				plane,
				settings: {
					BILLING_METER_EVENTS_ENABLED: 'true',
					OPERATOR_TOKEN_SHA256: createHash('sha256').update(operator).digest('hex')
				},
				fixtureClock: true
			},
			async ({ mf, db }) => {
				const statement = (sql, ...values) => db.prepare(sql).bind(...values);
				await db.batch(
					ACCOUNTS.flatMap(({ name, tenant, workspace, user }) => [
						statement(
							`INSERT INTO account_users
					   (id, email, email_key, name, password_hash, email_verified_at, created_at, updated_at)
					 VALUES (?1, ?2, ?2, 'Fixture', 'x', 1, 1, 1)`,
							user,
							`${name}${'@'}example.com`
						),
						statement(
							"INSERT INTO api_workspaces (id, tenant_id, state, created_at) VALUES (?1, ?2, 'active', 1)",
							workspace,
							tenant
						),
						statement(
							`INSERT INTO api_members (workspace_id, user_id, role, status, created_at)
					 VALUES (?1, ?2, 'owner', 'active', 1)`,
							workspace,
							user
						),
						statement(
							`INSERT INTO billing_accounts (workspace_id, customer_id, subscription_id, status, plan,
					   plan_snapshot, base_price_id, overage_price_id, contract_started_at)
					 VALUES (?1, ?2, ?3, 'active', ?4, ?5, 'price_storage', ?6, ?7)`,
							workspace,
							`cus_${name}`,
							`sub_${name}`,
							PLAN.id,
							JSON.stringify(PLAN),
							PRICES.STRIPE_PRICE_DOWNLOAD_OVERAGE,
							START
						),
						...[
							[START, RENEWAL],
							[RENEWAL, END]
						].map(([start, end]) =>
							statement(
								`INSERT INTO billing_usage_periods (workspace_id, start_at, end_at, customer_id,
						   subscription_id, plan, plan_snapshot, download_meter_id, storage_meter_id)
						 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)`,
								workspace,
								start,
								end,
								`cus_${name}`,
								`sub_${name}`,
								PLAN.id,
								JSON.stringify(PLAN),
								METERS.download,
								METERS.storage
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
				const call = async (token, method, path, body) => {
					const response = await api.fetch(`http://api.invalid${path}`, {
						method,
						headers: {
							Authorization: `Bearer ${token}`,
							...(body && { 'Content-Type': 'application/json' })
						},
						body: body && JSON.stringify(body)
					});
					const json = await response.json();
					return { status: response.status, wait: response.headers.get('Retry-After'), json };
				};
				const issue = async ({ workspace, user }, name, buckets) => {
					const response = await mf.dispatchFetch('http://console.invalid/v1/tokens', {
						method: 'POST',
						headers: {
							[FIXTURE_TIME]: String(clock * 1000),
							Authorization: `Bearer ${assertion(workspace, user, clock * 1000)}`,
							'Content-Type': 'application/json'
						},
						body: JSON.stringify({
							name,
							scopes: ['objects:read', 'usage:read'],
							expires_in_days: 60,
							...(buckets && { buckets })
						})
					});
					const json = await response.json();
					assert.equal(response.status, 201, JSON.stringify(json));
					return json;
				};
				const presign = (token, key, bucket = 'backups') =>
					call(token, 'POST', '/v1/objects/presign', { bucket, key, method: 'GET' });
				const listing = async (token) => {
					const objects = [];
					let cursor = '';
					do {
						const { status, json } = await call(
							token,
							'GET',
							`/v1/buckets/backups/objects?limit=2${cursor && `&cursor=${cursor}`}`
						);
						assert.equal(status, 200, JSON.stringify(json));
						objects.push(...json.data.map(({ key, size_bytes }) => ({ key, size_bytes })));
						cursor = json.next_cursor;
					} while (cursor);
					return objects;
				};

				for (let at = FIRST_DAY; at < RESTORE_DAY; at += DAY) await run(at + 14 * HOUR);
				await run(RESTORE_DAY + 9 * HOUR);
				const clients = [];
				for (const account of RESTORING)
					for (let n = 0; n < account.clients; n++) {
						const { id, token } = await issue(account, `client-${n}`);
						clients.push({ account, id, token, restored: new Map() });
					}
				const restore = async (client) => {
					const { account, token, restored } = client;
					const objects = await listing(token);
					assert.deepEqual(objects, account.objects, `${account.name} lists its own objects`);
					return Promise.all(
						objects
							.filter(({ key }) => !restored.has(key))
							.map(async ({ key }) => {
								const { status, wait, json } = await presign(token, key);
								if (status === 200) restored.set(key, download(json.url));
								return { account: account.name, status, wait };
							})
					);
				};
				const complete = ({ account, restored }) =>
					assert.deepEqual(
						Object.fromEntries(restored),
						Object.fromEntries(KEYS.map((key) => [key, `${account.name} ${key}`])),
						`${account.name} restored its own data`
					);

				await t.test('each client gets its own data while another account fails', async () => {
					outage.add(delta);
					const timer = setTimeout(() => gate.resolve(false), 15_000);
					let answers;
					try {
						answers = (await Promise.all(clients.map(restore))).flat();
						assert.equal(overlapped, true, 'all restoring accounts overlapped');
					} finally {
						clearTimeout(timer);
						gate.resolve();
					}
					assert.deepEqual(wrong, []);
					assert.deepEqual(
						answers.filter(({ status }) => status !== 200),
						Array.from({ length: delta.clients * (KEYS.length - 1) }, () => ({
							account: 'delta',
							status: 503,
							wait: '7'
						}))
					);
					for (const client of clients)
						if (client.account !== delta) complete(client);
						else assert.deepEqual([...client.restored], [[KEYS[0], `delta ${KEYS[0]}`]]);
				});

				await t.test('the failed account finishes without touching the others', async () => {
					const others = () => [alpha, bravo].map(({ downloaded }) => [...downloaded]);
					const before = others();
					outage.clear();
					await run(clock + MINUTE);
					const answers = await Promise.all(
						clients.filter(({ account }) => account === delta).map(restore)
					);
					assert.deepEqual(
						answers.map((one) => one.map(({ status }) => status)),
						Array.from({ length: delta.clients }, () => Array(KEYS.length - 1).fill(200)),
						'only the missing objects are fetched again'
					);
					clients.forEach(complete);
					assert.deepEqual(others(), before);
				});

				await t.test('no client reaches another account or bucket', async () => {
					await run(clock + MINUTE);
					const [own, other] = [alpha, bravo].map((one) =>
						clients.find(({ account }) => account === one)
					);
					const limited = await issue(alpha, 'limited', ['backups']);
					const page = await call(own.token, 'GET', '/v1/buckets/backups/objects?limit=2');
					const signed = urls.size;
					const answers = await Promise.all([
						presign(own.token, KEYS[0], 'only-bravo'),
						presign(other.token, KEYS[0], 'only-alpha'),
						presign(limited.token, KEYS[0], 'only-alpha'),
						call(
							other.token,
							'GET',
							`/v1/buckets/backups/objects?limit=2&cursor=${page.json.next_cursor}`
						)
					]);
					assert.deepEqual(
						answers.map(({ status, json }) => [status, json.code]),
						[
							[404, 'bucket_not_found'],
							[404, 'bucket_not_found'],
							[403, 'bucket_not_allowed'],
							[400, 'invalid_cursor']
						]
					);
					assert.equal(urls.size, signed);
					assert.deepEqual(wrong, []);
				});

				await t.test('usage and the audit log hold only what each account did', async () => {
					const usage = await Promise.all(
						clients.map(async ({ account, token }) => {
							const { status, json } = await call(token, 'GET', '/v1/usage');
							return [account.name, status, json.stored_bytes, json.downloads?.used_bytes];
						})
					);
					assert.deepEqual(
						usage,
						clients.map(({ account }) => [
							account.name,
							200,
							account.stored,
							account.stored * account.clients
						])
					);
					const { results } = await db
						.prepare(
							`SELECT workspace_id, credential_id, outcome, count(*) AS n FROM api_audit
					 WHERE operation = 'objects.presign' AND status IN (200, 503)
					 GROUP BY workspace_id, credential_id, outcome`
						)
						.all();
					assert.deepEqual(
						sorted(results),
						sorted(
							clients.flatMap(({ account, id }) => {
								const row = (outcome, n) => ({
									workspace_id: account.workspace,
									credential_id: id,
									outcome,
									n
								});
								return account === delta
									? [row('succeeded', KEYS.length), row('failed', KEYS.length - 1)]
									: [row('succeeded', KEYS.length)];
							})
						)
					);
				});

				const charges = () =>
					events.map(({ at, ...event }) => ({ ...event, month: at < RENEWAL ? 1 : 2 }));
				const billed = (accounts, month) =>
					accounts.flatMap(({ name, bill }) =>
						Object.entries(bill).map(([meter, quantity]) => ({
							customer: `cus_${name}`,
							meter,
							quantity,
							month
						}))
					);
				const compare = async ({ workspace }) => {
					const { status, json } = await call(
						operator,
						'POST',
						'/operator/v1/billing/meter-reconciliation',
						{ workspace_id: workspace, period_start: START }
					);
					assert.deepEqual([status, json.status], [200, 'compared'], JSON.stringify(json));
					return [json.storage.outcome, json.download.outcome];
				};
				const onTime = ACCOUNTS.filter((account) => account !== delta);

				await t.test('a missing restore day holds back and flags only its own bill', async () => {
					for (let at = RESTORE_DAY + DAY; at < CLOSING_DAY; at += DAY) await run(at + HOUR);
					for (let hour = 0; hour < 13; hour++) await run(CLOSING_DAY + hour * HOUR);
					await run(RENEWAL + DAY + HOUR);
					assert.deepEqual(sorted(charges()), sorted(billed(onTime, 1)));
					assert.deepEqual(await compare(delta), ['report_missing', 'report_missing']);
					for (const account of onTime)
						assert.deepEqual(
							await compare(account),
							['summary_match', 'summary_match'],
							account.name
						);
				});

				await t.test('the late day is billed once and nothing else changes', async () => {
					hidden = false;
					for (let hour = 2; hour < 6; hour++) await run(RENEWAL + DAY + hour * HOUR);
					for (let n = 3; n < 6; n++) await run(CLOSING_DAY + n * DAY + HOUR);
					assert.deepEqual(
						sorted(charges()),
						sorted([...billed(onTime, 1), ...billed([delta], 2)])
					);
				});
				assert.deepEqual(wrong, []);
			}
		);
	});
}
