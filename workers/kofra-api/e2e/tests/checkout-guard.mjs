import { test } from 'node:test';
import assert from 'node:assert/strict';
import { createHmac, randomBytes } from 'node:crypto';
import { readdirSync, readFileSync, writeFileSync } from 'node:fs';
import { createRequire } from 'node:module';
import path from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';
import { unstable_splitSqlQuery as splitSql } from 'wrangler';
import {
	billingDefaults,
	billingSettings,
	billingTerms
} from '../../../../test/fixtures/billing.mjs';
import { billingConfig } from '../../../../tools/release/billing.mjs';
import { withLifecycle, withTempDirSync } from '../lifecycle.mjs';
import { storageBindingVariables } from './storage-tokens.mjs';

const root = fileURLToPath(new URL('../../', import.meta.url));
const migrations = path.join(root, '../../migrations');
const compatibilityDate = /^compatibility_date = "(.+)"$/m.exec(
	readFileSync(path.join(root, 'wrangler.toml'), 'utf8')
)[1];
const assertionKey = randomBytes(32).toString('hex');
const text = (values) =>
	Object.fromEntries(
		Object.entries(values).map(([name, value]) => [name, { type: 'text', value }])
	);

export const FIXTURE_TIME = 'X-Fixture-Time-Ms';
export const FIXTURE_ERRORS = '/fixture-errors';
const clockModule = `import Entry, { Console as ConsoleEntry } from './entry.mjs';
export * from './entry.mjs';
let now = 0;
const errors = [];
Date.now = () => now;
console.error = (message) => errors.push({ at: now / 1000, message });
export default class extends Entry {
	scheduled(event) {
		now = Number(event.scheduledTime);
		return super.scheduled(event);
	}
}
export class Console extends ConsoleEntry {
	fetch(request) {
		if (new URL(request.url).pathname === '${FIXTURE_ERRORS}') return Response.json(errors);
		now = Number(request.headers.get('${FIXTURE_TIME}'));
		return super.fetch(request);
	}
}`;

function modules() {
	const types = { '.js': 'esm', '.mjs': 'esm', '.json': 'json', '.wasm': 'wasm' };
	const nested = ['build', 'cost-telemetry'].flatMap((dir) =>
		readdirSync(path.join(root, dir), { recursive: true }).map((file) => path.join(dir, file))
	);
	return Object.fromEntries(
		['entry.mjs', 'private-fetch.mjs', 'request-log.mjs', ...nested]
			.filter((file) => types[path.extname(file)])
			.map((file) => {
				const type = types[path.extname(file)];
				const contents = readFileSync(path.join(root, file), type === 'wasm' ? undefined : 'utf8');
				return [file, { type, contents }];
			})
	);
}

export function billingVariables() {
	return withTempDirSync('kofra-checkout-guard-', (dir) => {
		writeFileSync(path.join(dir, 'defaults.json'), JSON.stringify(billingDefaults));
		writeFileSync(path.join(dir, 'terms.json'), JSON.stringify(billingTerms));
		const { api, secrets } = billingConfig(
			'staging',
			{
				...billingSettings,
				STORAGE_SERVICE: 'fixture',
				STRIPE_SECRET_KEY: `rk_test_${'x'.repeat(12)}`,
				SELLER_LEGAL_NAME: 'Test Seller',
				SELLER_ADDRESS: 'Temporary Fixture Address',
				SELLER_JURISDICTION: 'Fixture Jurisdiction',
				SUPPORT_EMAIL: `support${'@'}example.com`,
				BACKUP_PURGE_DAYS: '30'
			},
			dir
		);
		return { ...api, ...secrets };
	});
}

// Every tenant is open, limited and measured, so only the guard can refuse a checkout.
function storage(request) {
	const url = new URL(request.url);
	const [, tenant, route = ''] = /^\/v1\/tenants\/(t_[0-9a-f]{16})(\/.*)?$/.exec(url.pathname);
	const limit = 1_000_000_000_000;
	if (route === '/usage')
		return Response.json({
			as_of_ms: Date.now(),
			stored_bytes: 0,
			object_count: 0,
			storage_limit_bytes: limit,
			upload_24h: null,
			downloads: null,
			open_uploads: null
		});
	if (route === '/usage/days') {
		const after = Date.parse(url.searchParams.get('after_day'));
		const measured = { peak_stored_bytes: 0, uploaded_bytes: 0, downloaded_bytes: 0 };
		const items = [];
		for (let at = after + 86_400_000; at + 86_400_000 <= Date.now(); at += 86_400_000) {
			const day = new Date(at).toISOString().slice(0, 10);
			items.push({ day, status: 'final', requests_approx: 0, ...measured });
		}
		return Response.json({
			items,
			next: null
		});
	}
	assert.equal(route, '');
	return Response.json({
		id: tenant,
		state: 'active',
		access: 'full',
		created_at_ms: 1763800000000,
		limits: {
			storage_bytes: limit,
			upload_24h_bytes: null,
			download_allowance_bytes: null,
			active_keys: 20
		},
		suspension: null,
		deletion: null
	});
}

export const checkoutUrl = 'https://checkout.stripe.com/c/pay/fixture';

export function stripe(variables) {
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
	const plan = price(variables.STRIPE_PRICE_PLAN_12M, '6000', {
		interval: 'year',
		usage_type: 'licensed'
	});
	const overage = price(variables.STRIPE_PRICE_DOWNLOAD_OVERAGE, '0.001', {
		interval: 'month',
		usage_type: 'metered',
		meter: variables.STRIPE_METER_DOWNLOAD
	});
	const customer = { id: 'cus_fixture', livemode: false };
	const answers = {
		[`GET /v1/prices/${plan.id}`]: () => plan,
		[`GET /v1/prices/${overage.id}`]: () => overage,
		'POST /v1/customers': () => customer,
		'POST /v1/customers/cus_fixture': (form) => ({
			...customer,
			invoice_settings: { footer: form.get('invoice_settings[footer]') }
		}),
		'POST /v1/checkout/sessions': (form) => ({
			id: 'cs_test_fixture',
			livemode: false,
			status: 'open',
			customer: form.get('customer'),
			subscription: null,
			client_reference_id: form.get('client_reference_id'),
			metadata: { kofra_attempt: form.get('metadata[kofra_attempt]') },
			url: checkoutUrl
		})
	};
	const calls = [];
	const checkoutForms = [];
	return {
		calls,
		checkoutForms,
		async handler(request) {
			const { origin, pathname } = new URL(request.url);
			calls.push(`${request.method} ${origin}${pathname}`);
			const answer =
				origin === 'https://api.stripe.com' && answers[`${request.method} ${pathname}`];
			if (!answer) return new Response(null, { status: 500 });
			const body = await request.text();
			if (request.method === 'POST' && pathname === '/v1/checkout/sessions') {
				checkoutForms.push(body);
			}
			return Response.json(answer(new URLSearchParams(body)));
		}
	};
}

export async function withBillingWorker(
	{
		outbound,
		settings,
		plane,
		storage: storageHandler = storage,
		fixtureClock = false,
		migrationsDir = migrations
	} = {},
	run
) {
	const wrangler = createRequire(import.meta.url).resolve('wrangler');
	const { Miniflare } = await import(pathToFileURL(createRequire(wrangler).resolve('miniflare')));
	const variables = {
		KOFRA_ENV: 'local',
		CONSOLE_ORIGIN: 'http://localhost:4176',
		S3_ENDPOINT: 'http://localhost:4178',
		SIGNUP_MODE: 'invite',
		MAIL_MODE: 'outbox',
		MAIL_FROM: 'noreply@example.com',
		ACCOUNT_SECRET_KEY: randomBytes(32).toString('hex'),
		ASSERTION_KEY: assertionKey,
		CURSOR_KEY: randomBytes(32).toString('hex'),
		...storageBindingVariables,
		...billingVariables(),
		...settings
	};
	outbound ??= stripe(variables);
	const dev = { outboundService: { type: 'fetcher', handler: outbound.handler } };
	return await withLifecycle(async (scope) => {
		const mf = new Miniflare({
			workers: [
				{
					config: {
						name: 'caller',
						compatibilityDate,
						manifest: {
							mainModule: 'caller.mjs',
							modulesRoot: '/',
							modules: {
								'caller.mjs': {
									type: 'esm',
									contents: readFileSync(path.join(root, 'e2e/caller.mjs'), 'utf8')
								}
							}
						},
						env: { CONSOLE: { type: 'worker', worker: 'api', exportName: 'Console' } }
					},
					dev
				},
				{
					config: {
						name: 'api',
						compatibilityDate,
						manifest: {
							mainModule: fixtureClock ? 'clock.mjs' : 'entry.mjs',
							modulesRoot: '/',
							modules: { ...modules(), 'clock.mjs': { type: 'esm', contents: clockModule } }
						},
						env: {
							DB: { type: 'd1', id: 'DB' },
							STORAGE_MGMT: { type: 'fetcher', handler: plane ?? storageHandler },
							...text(variables)
						}
					},
					dev
				}
			],
			cf: false,
			logRequests: false,
			handleStructuredLogs() {}
		});
		scope.defer('miniflare.dispose', () => mf.dispose());
		const db = await mf.getD1Database('DB', 'api');
		for (const file of readdirSync(migrationsDir)
			.filter((file) => file.endsWith('.sql'))
			.sort())
			await db.batch(
				splitSql(readFileSync(path.join(migrationsDir, file), 'utf8')).map((sql) => db.prepare(sql))
			);
		if (scope.closed) {
			throw new Error('billing worker cancelled before body');
		}
		return await run({
			mf,
			db,
			calls: outbound.calls,
			checkoutForms: outbound.checkoutForms,
			scope
		});
	});
}

export function assertion(workspace, user, now = Date.now()) {
	const exp = Math.floor(now / 1000) + 50;
	const payload = Buffer.from(`v1|${workspace}|${user}|ses_fixture|${exp}`).toString('base64url');
	const tag = createHmac('sha256', Buffer.from(assertionKey, 'hex'))
		.update(`kofra-console-assertion-v1\n${payload}`)
		.digest('base64url');
	return `kofra_cs_${payload}.${tag}`;
}

export function assertCheckoutRefusalRequestId({ headers, json }, previousRequestId) {
	const requestId = headers.get('Kofra-Request-Id');
	assert.ok(requestId, 'checkout refusal has a Kofra-Request-Id header');
	assert.equal(json.request_id, requestId, 'checkout refusal request_id matches Kofra-Request-Id');
	assert.notEqual(
		requestId,
		previousRequestId,
		'checkout retry request_id differs from the previous refusal'
	);
	return requestId;
}

export function checkoutGuard(options) {
	test('a release smoke fixture never reaches Stripe through checkout', options, async (t) => {
		const [publishedPlan] = JSON.parse(billingSettings.KOFRA_BILLING_CATALOG).PLANS;
		const [{ months }] = publishedPlan.terms;
		const fixturePlan = `${publishedPlan.id}-${months}m`;
		const fixtureCents = publishedPlan.monthly_cents * months;
		const fixturePrice = JSON.parse(billingSettings.STRIPE_PRICE_IDS).STRIPE_PRICE_PLAN_12M;
		await withBillingWorker({ fixtureClock: true }, async ({ mf, db, calls, checkoutForms }) => {
			const now = Date.UTC(2026, 8, 1);
			let clock = now;
			const user = (id, email) =>
				db
					.prepare(
						`INSERT INTO account_users
						   (id, email, email_key, name, password_hash, email_verified_at, created_at, updated_at)
						 VALUES (?1, ?2, ?2, 'Fixture', 'x', ?3, ?3, ?3)`
					)
					.bind(id, email, now)
					.run();
			const workspace = (id, tenant) =>
				db
					.prepare(
						`INSERT INTO api_workspaces (id, tenant_id, state, created_at)
						 VALUES (?1, ?2, 'active', ?3)`
					)
					.bind(id, tenant, now)
					.run();
			const member = (id, userId, role) =>
				db
					.prepare(
						`INSERT INTO api_members (workspace_id, user_id, role, status, created_at)
						 VALUES (?1, ?2, ?3, 'active', ?4)`
					)
					.bind(id, userId, role, now)
					.run();
			await user('usr_person', `person${'@'}example.com`);
			await user('usr_smoke', `smoke-1${'@'}fixtures.kofra.invalid`);
			await workspace('ws_person', `t_${'1'.repeat(16)}`);
			await workspace('ws_smoke', `t_${'2'.repeat(16)}`);
			await member('ws_person', 'usr_person', 'owner');
			await member('ws_smoke', 'usr_smoke', 'owner');
			const memberships = () =>
				db
					.prepare(
						'SELECT workspace_id, user_id, role, status, created_at FROM api_members ORDER BY rowid'
					)
					.raw();
			const owners = await memberships();
			assert.deepEqual(owners, [
				['ws_person', 'usr_person', 'owner', 'active', now],
				['ws_smoke', 'usr_smoke', 'owner', 'active', now]
			]);
			const withViewer = (status) => [...owners, ['ws_person', 'usr_smoke', 'viewer', status, now]];

			const call = async (method, route, id, userId, body) => {
				const response = await mf.dispatchFetch(`http://console.invalid/billing/v1/${route}`, {
					method,
					headers: {
						[FIXTURE_TIME]: String(clock),
						Authorization: `Bearer ${assertion(id, userId, clock)}`
					},
					body: body && JSON.stringify(body)
				});
				return { status: response.status, headers: response.headers, json: await response.json() };
			};
			const state = await call('GET', 'state', 'ws_person', 'usr_person');
			assert.equal(state.status, 200, JSON.stringify(state.json));
			const checkout = (id, userId) =>
				call('POST', 'checkout', id, userId, {
					plan: state.json.preferred_plan,
					auto_renew_consent: true,
					terms_revision: state.json.terms.revision,
					start_now: true,
					tax_region: 'other'
				});
			const refused = async (id, userId, previousRequestId) => {
				const response = await checkout(id, userId);
				assert.deepEqual(
					[response.status, response.json.code, calls],
					[403, 'account_read_only', []]
				);
				const requestId = assertCheckoutRefusalRequestId(response, previousRequestId);
				const rows = await db
					.prepare(
						`SELECT (SELECT COUNT(*) FROM billing_accounts) AS accounts,
						        (SELECT COUNT(*) FROM billing_checkout_consent) AS consent`
					)
					.first();
				assert.deepEqual(rows, { accounts: 0, consent: 0 });
				return requestId;
			};

			await t.test('refused when the fixture owns the workspace', () =>
				refused('ws_smoke', 'usr_smoke')
			);
			const expectedTimes = [now, now, now + 52_000].map(String);
			const expectedBody = JSON.stringify({
				plan: fixturePlan,
				auto_renew_consent: true,
				terms_revision: state.json.terms.revision,
				start_now: true,
				tax_region: 'other'
			});
			// Capture strings at dispatch. The mock's call records retain mutable request options.
			const attempts = [];
			const dispatchFetch = mf.dispatchFetch.bind(mf);
			t.mock.method(mf, 'dispatchFetch', (url, init) => {
				const { method, headers, body } = init;
				attempts.push({ url, method, body });
				assert.equal(url, 'http://console.invalid/billing/v1/checkout', 'personal checkout URL');
				assert.equal(method, 'POST', 'personal checkout method');
				assert.equal(body, expectedBody, 'personal checkout body');
				const owner = `Bearer ${assertion('ws_person', 'usr_person', clock)}`;
				assert.ok(headers.Authorization === owner, 'personal workspace and owner');
				assert.equal(
					headers[FIXTURE_TIME],
					expectedTimes[attempts.length - 1],
					'personal checkout fixture time'
				);
				return dispatchFetch(url, init);
			});
			let originalRequestId;
			await t.test('refused when the fixture is one member of a real workspace', async () => {
				await member('ws_person', 'usr_smoke', 'viewer');
				assert.deepEqual(await memberships(), withViewer('active'));
				originalRequestId = await refused('ws_person', 'usr_person');
				assert.equal(attempts.length, 1);
				assert.deepEqual(await memberships(), withViewer('active'));
			});
			await t.test('still refused on retry after disabling the fixture viewer', async () => {
				const { meta } = await db
					.prepare(
						`UPDATE api_members SET status = 'disabled'
						 WHERE workspace_id = 'ws_person' AND user_id = 'usr_smoke'`
					)
					.run();
				assert.equal(meta.changes, 1);
				assert.deepEqual(await memberships(), withViewer('disabled'));
				await refused('ws_person', 'usr_person', originalRequestId);
				assert.deepEqual(await memberships(), withViewer('disabled'));
				assert.equal(attempts.length, 2);
			});
			await t.test('allowed for the same workspace and request without the fixture', async () => {
				await db
					.prepare(
						"DELETE FROM api_members WHERE workspace_id = 'ws_person' AND user_id = 'usr_smoke'"
					)
					.run();
				assert.deepEqual(await memberships(), owners);
				// Simulate setup outlasting the original 50-second assertion.
				clock += 52_000;
				const { status, json } = await checkout('ws_person', 'usr_person');
				assert.equal(attempts.length, 3);
				assert.deepEqual([status, json], [200, { url: checkoutUrl }], calls.join('\n'));
				assert.equal(calls.at(-1), 'POST https://api.stripe.com/v1/checkout/sessions');
				assert.deepEqual(await memberships(), owners);
			});
			await t.test('all three checkouts send the same URL, method and body', () => {
				const [original, retry, allowed] = attempts;
				assert.deepEqual(retry, original, 'retry after disabling the viewer');
				assert.deepEqual(allowed, original, 'checkout after removing the viewer');
			});
			await t.test('checkout reserves the published fixture plan and amount', async () => {
				const { results } = await db
					.prepare(
						`SELECT workspace_id, plan, json_extract(plan_snapshot, '$.cents') AS cents
						 FROM billing_accounts`
					)
					.all();
				assert.deepEqual(results, [
					{ workspace_id: 'ws_person', plan: fixturePlan, cents: fixtureCents }
				]);
			});
			await t.test('the Stripe request uses the fixture price for the personal workspace', () => {
				assert.equal(checkoutForms.length, 1, 'one checkout session request');
				const form = new URLSearchParams(checkoutForms[0]);
				assert.deepEqual(form.getAll('client_reference_id'), ['ws_person']);
				assert.deepEqual([...form].filter(([key]) => key.startsWith('line_items[')).sort(), [
					['line_items[0][price]', fixturePrice],
					['line_items[0][quantity]', '1']
				]);
			});
		});
	});
}
