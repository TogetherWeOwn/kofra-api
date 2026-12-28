import { test } from 'node:test';
import assert from 'node:assert/strict';
import { createHash, randomBytes } from 'node:crypto';
import { startBillingWorker } from './checkout-guard.mjs';

const PATH = '/operator/v1/fixtures/journey-teardown';
const token = randomBytes(32).toString('base64url');
const at = (local, domain = 'fixtures.kofra.invalid') => `${local}${'@'}${domain}`;
const target = at('journey-target');
const UNBILLED = 'ws_j1';
const BILLED = ['ws_j2', 'ws_j3'];
const TARGETS = [UNBILLED, ...BILLED];
const NEIGHBOURS = {
	ws_near: ['usr_near', at('journey-near')],
	ws_smoke: ['usr_smoke', at('smoke-near')],
	ws_person: ['usr_person', at('person', 'example.com')]
};
const BILLING_TABLES = [
	'billing_meter_delivery',
	'billing_meter_reports',
	'billing_usage_periods',
	'billing_storage_daily',
	'billing_lifecycle_jobs',
	'billing_customer_actions',
	'billing_checkout_consent',
	'billing_accounts'
];
const TABLES = [...BILLING_TABLES, 'api_members', 'api_workspaces', 'account_users'];
const ROWS_DELETED = BILLED.length * BILLING_TABLES.length;

const owned = (ws, column = 'workspace_id') => `${column} LIKE '%${ws}'`;

function seedWorkspace(ws, user, billed) {
	const sql = [
		`INSERT INTO api_workspaces (id, tenant_id, state, created_at) VALUES ('${ws}', 'tenant_${ws}', 'active', 1)`,
		`INSERT INTO api_members (workspace_id, user_id, role, status, created_at) VALUES ('${ws}', '${user}', 'owner', 'active', 1)`
	];
	if (billed)
		sql.push(
			`INSERT INTO billing_accounts (workspace_id, customer_id, subscription_id, checkout_id)
			 VALUES ('${ws}', 'cus_${ws}', 'sub_${ws}', 'cs_test_${ws}')`,
			`INSERT INTO billing_checkout_consent VALUES ('att_${ws}', '${ws}', '${user}', 'plan', 'r', '{}', 0, 'other', 1)`,
			`INSERT INTO billing_storage_daily VALUES ('${ws}', 86400, 1)`,
			`INSERT INTO billing_lifecycle_jobs (workspace_id, subscription_id, kind, due_at)
			 VALUES ('${ws}', 'sub_${ws}', 'notice', 1)`,
			`INSERT INTO billing_usage_periods
			   (workspace_id, start_at, end_at, customer_id, subscription_id, plan, plan_snapshot, download_meter_id)
			 VALUES ('${ws}', 0, 86400, 'cus_${ws}', 'sub_${ws}', 'plan', '{}', 'mtr')`,
			`INSERT INTO billing_meter_reports VALUES ('mr_${ws}', '${ws}', 0, 'download', 'e', 1, 1, 'cus_${ws}')`,
			`INSERT INTO billing_meter_delivery VALUES ('mr_${ws}', 1, 1, NULL)`,
			`INSERT INTO billing_customer_actions (workspace_id, subscription_id, owner_id, kind, requested_at) VALUES ('${ws}', 'sub_${ws}', '${user}', 'cancel', 1)`
		);
	return sql;
}

function seed() {
	const user = (id, email) =>
		`INSERT INTO account_users (id, email, email_key, name, password_hash, email_verified_at, created_at, updated_at)
		 VALUES ('${id}', '${email}', '${email}', 'Fixture', 'x', 1, 1, 1)`;
	return [
		...[...TABLES, 'api_audit'].map((table) => `DELETE FROM ${table}`),
		user('usr_target', target),
		...TARGETS.flatMap((ws) => seedWorkspace(ws, 'usr_target', ws !== UNBILLED)),
		...Object.entries(NEIGHBOURS).flatMap(([ws, [id, email]]) => [
			user(id, email),
			...seedWorkspace(ws, id, true)
		]),
		`UPDATE billing_accounts SET lease_token = 'neighbour', lease_until = 4102444800
		 WHERE workspace_id = 'ws_near'`
	];
}

function fakeStripe() {
	const stripe = { before: async () => {}, fault: undefined, calls: [], state: {} };
	const list = (data) => ({ data, has_more: false });
	const checkout = (ws) => ({
		id: `cs_test_${ws}`,
		livemode: false,
		status: stripe.state[ws].checkout,
		customer: `cus_${ws}`,
		subscription: null,
		client_reference_id: ws,
		metadata: {},
		url: null
	});
	const subscription = (ws) => ({ id: `sub_${ws}`, status: stripe.state[ws].subscription });
	stripe.reset = () => {
		stripe.before = async () => {};
		stripe.fault = undefined;
		stripe.calls = [];
		stripe.state = Object.fromEntries(
			[...BILLED, ...Object.keys(NEIGHBOURS)].map((ws) => [
				ws,
				{ checkout: 'open', subscription: 'active' }
			])
		);
	};
	stripe.answers = (ws) => ({
		[`GET /v1/checkout/sessions?customer=cus_${ws}&limit=100`]: () => list([checkout(ws)]),
		[`POST /v1/checkout/sessions/cs_test_${ws}/expire`]: () => {
			stripe.state[ws].checkout = 'expired';
			return checkout(ws);
		},
		[`GET /v1/subscriptions?customer=cus_${ws}&status=all&limit=100`]: () =>
			list([subscription(ws)]),
		[`GET /v1/subscriptions/sub_${ws}`]: () => subscription(ws),
		[`DELETE /v1/subscriptions/sub_${ws}`]: () => {
			stripe.state[ws].subscription = 'canceled';
			return subscription(ws);
		}
	});
	stripe.handler = async (request) => {
		const { origin, pathname, search } = new URL(request.url);
		const call = `${request.method} ${pathname}${search}`;
		const ws = BILLED.find((id) => stripe.answers(id)[call]);
		stripe.calls.push(call);
		if (origin !== 'https://api.stripe.com' || !ws) return new Response(null, { status: 500 });
		await stripe.before(ws, call);
		const broken = stripe.fault?.call === call && stripe.fault;
		if (broken && !broken.answerLost) return new Response(null, { status: 500 });
		const answer = stripe.answers(ws)[call]();
		return broken ? new Response(null, { status: 500 }) : Response.json(answer);
	};
	return stripe;
}

const UNAVAILABLE = [503, { error: 'service_unavailable' }];
const CHANGED = [409, { error: 'fixture_changed' }];

function failures(stripe) {
	const write = (name, trigger, more) => ({ name, trigger, answer: UNAVAILABLE, ...more });
	const calls = (ws) =>
		Object.keys(stripe.answers(ws)).flatMap((call) =>
			[false, true].map((answerLost) => ({
				name: `Stripe ${answerLost ? 'loses the answer to' : 'refuses'} ${call}`,
				fault: { call, answerLost },
				answer: UNAVAILABLE
			}))
		);
	const audit = (write, outcome) =>
		`BEFORE ${write} ON api_audit WHEN NEW.outcome = '${outcome}' AND NEW.id LIKE 'aud_%'`;
	const lease = (ws, held) =>
		`BEFORE UPDATE OF lease_token ON billing_accounts
		 WHEN NEW.workspace_id = '${ws}' AND NEW.lease_token IS ${held ? 'NOT NULL' : 'NULL'}`;
	const lastCall = `DELETE /v1/subscriptions/sub_${BILLED.at(-1)}`;
	const changed = (name, sql, undo) => ({
		name,
		change: { call: lastCall, sql },
		undo,
		answer: CHANGED,
		audited: ['refused']
	});
	return [
		write('the opening audit record', audit('INSERT', 'pending'), { audited: [] }),
		...BILLED.flatMap((ws) => [
			write(`the billing reservation of ${ws}`, lease(ws, true)),
			...calls(ws)
		]),
		{
			...write('releasing a reservation after a Stripe failure', lease(BILLED[0], false)),
			fault: { call: lastCall },
			stuck: BILLED[0]
		},
		changed(
			'a person joins the workspace during Stripe cleanup',
			`INSERT INTO api_members (workspace_id, user_id, role, status, created_at)
			 VALUES ('${BILLED[0]}', 'usr_person', 'viewer', 'active', 1)`,
			`DELETE FROM api_members WHERE workspace_id = '${BILLED[0]}' AND user_id = 'usr_person'`
		),
		changed(
			'an unbilled workspace gets a billing account during Stripe cleanup',
			`INSERT INTO billing_accounts (workspace_id) VALUES ('${UNBILLED}')`,
			`DELETE FROM billing_accounts WHERE workspace_id = '${UNBILLED}'`
		),
		changed(
			'another holder takes the reservation during Stripe cleanup',
			`UPDATE billing_accounts SET lease_token = 'other', lease_until = 4102444800
			 WHERE workspace_id = '${BILLED[0]}'`,
			`UPDATE billing_accounts SET lease_token = NULL, lease_until = 0
			 WHERE workspace_id = '${BILLED[0]}' AND lease_token = 'other'`
		),
		...TARGETS.map((ws) =>
			write(`closing ${ws}`, `BEFORE UPDATE OF state ON api_workspaces WHEN NEW.id = '${ws}'`)
		),
		...BILLING_TABLES.map((table) => {
			const column = table === 'billing_meter_delivery' ? 'identifier' : 'workspace_id';
			return write(
				`deleting from ${table}`,
				`BEFORE DELETE ON ${table} WHEN ${owned(BILLED.at(-1), `OLD.${column}`)}`
			);
		}),
		write('the closing audit record', audit('UPDATE', 'succeeded'), {
			audited: ['pending'],
			finished: true
		})
	];
}

export function journeyTeardown(options) {
	test('journey teardown closes nothing until its final cleanup', options, async (t) => {
		const stripe = fakeStripe();
		const { mf, db } = await startBillingWorker(t, {
			outbound: stripe,
			settings: { OPERATOR_TOKEN_SHA256: createHash('sha256').update(token).digest('hex') }
		});
		const api = await mf.getWorker('api');
		const run = (...sql) => db.batch(sql.map((statement) => db.prepare(statement)));
		const dump = async () => {
			const results = await run(...TABLES.map((table) => `SELECT * FROM ${table}`));
			return Object.fromEntries(
				TABLES.map((table, i) => [
					table,
					results[i].results.map((row) => JSON.stringify(row)).sort()
				])
			);
		};
		const teardown = async () => {
			const response = await api.fetch(`http://api.invalid${PATH}`, {
				method: 'POST',
				headers: { Authorization: `Bearer ${token}` },
				body: JSON.stringify({ email: target })
			});
			return [response.status, await response.json()];
		};
		const audited = async () =>
			(await db.prepare('SELECT outcome FROM api_audit ORDER BY rowid').all()).results.map(
				(row) => row.outcome
			);

		await run(
			...seed(),
			...TARGETS.flatMap((ws) => [
				...BILLING_TABLES.map((table) => {
					const column = table === 'billing_meter_delivery' ? 'identifier' : 'workspace_id';
					return `DELETE FROM ${table} WHERE ${owned(ws, column)}`;
				}),
				`UPDATE api_workspaces SET state = 'closed' WHERE id = '${ws}'`
			])
		);
		const finished = await dump();
		await run(...seed());
		const seeded = await dump();
		const activeTargets = () =>
			BILLED.filter((ws) => stripe.state[ws].subscription === 'active').length;

		const withLease = (rows, workspaces, lease) => ({
			...rows,
			billing_accounts: rows.billing_accounts
				.map((row) => {
					const account = JSON.parse(row);
					if (workspaces.includes(account.workspace_id)) Object.assign(account, lease);
					return JSON.stringify(account);
				})
				.sort()
		});
		const reservedOnly = async (ws) => {
			const held = await db
				.prepare(
					'SELECT COUNT(*) AS n FROM billing_accounts WHERE workspace_id = ?1 AND lease_token IS NOT NULL AND lease_until > unixepoch()'
				)
				.bind(ws)
				.first('n');
			assert.equal(held, 1, `${ws} is reserved before its first Stripe call`);
			assert.deepEqual(
				withLease(await dump(), BILLED, { lease_token: null, lease_until: 0 }),
				seeded
			);
		};
		const reset = async () => {
			stripe.reset();
			await run(...seed());
		};
		const succeeds = async () => {
			const ended = activeTargets();
			const rows =
				(await dump()).billing_accounts.length > Object.keys(NEIGHBOURS).length ? ROWS_DELETED : 0;
			assert.deepEqual(await teardown(), [
				200,
				{ subscriptions_ended: ended, billing_rows_deleted: rows }
			]);
			assert.deepEqual(await dump(), finished);
			for (const [ws, state] of Object.entries(stripe.state))
				assert.deepEqual(
					state,
					BILLED.includes(ws)
						? { checkout: 'expired', subscription: 'canceled' }
						: { checkout: 'open', subscription: 'active' },
					ws
				);
		};

		await t.test('without a failure, and again after it finished', async () => {
			await reset();
			const seen = [];
			let broken;
			stripe.before = async (ws) => {
				seen.push(ws);
				await reservedOnly(ws).catch((error) => (broken ??= error));
			};
			await succeeds();
			if (broken) throw broken;
			assert.deepEqual([...new Set(seen)], BILLED);
			await succeeds();
		});

		for (const failure of failures(stripe))
			await t.test(`retries after: ${failure.name}`, async () => {
				await reset();
				stripe.fault = failure.fault;
				let changes = 0;
				stripe.before = async (_, call) => {
					if (call !== failure.change?.call) return;
					await run(failure.change.sql);
					changes += 1;
				};
				if (failure.trigger)
					await run(
						`CREATE TRIGGER injected ${failure.trigger} BEGIN SELECT RAISE(ABORT, 'injected'); END`
					);
				try {
					assert.deepEqual(await teardown(), failure.answer);
				} finally {
					await run('DROP TRIGGER IF EXISTS injected');
				}
				assert.deepEqual(await audited(), failure.audited ?? ['failed']);
				if (failure.fault) assert.ok(stripe.calls.includes(failure.fault.call));
				if (failure.undo) {
					assert.equal(changes, 1);
					const [undone] = await run(failure.undo);
					assert.equal(undone.meta.changes, 1, 'teardown leaves the other change alone');
				}
				stripe.fault = undefined;
				stripe.before = async () => {};
				let expected = failure.finished ? finished : seeded;
				if (failure.stuck) {
					assert.deepEqual(await teardown(), UNAVAILABLE, 'the reservation still holds');
					const lease = () =>
						db
							.prepare(
								'SELECT lease_token, lease_until FROM billing_accounts WHERE workspace_id = ?1'
							)
							.bind(failure.stuck)
							.first();
					const held = await lease();
					assert.ok(held.lease_token, 'the stuck workspace still holds a token');
					await run(
						`UPDATE billing_accounts SET lease_until = unixepoch() - 1
						 WHERE workspace_id = '${failure.stuck}'`
					);
					const expired = await lease();
					assert.equal(expired.lease_token, held.lease_token);
					assert.ok(expired.lease_until < held.lease_until);
					expected = withLease(seeded, [failure.stuck], expired);
				}
				assert.deepEqual(await dump(), expected);
				await succeeds();
			});
	});
}
