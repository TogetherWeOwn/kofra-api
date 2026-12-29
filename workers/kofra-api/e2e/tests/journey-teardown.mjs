import { test } from 'node:test';
import assert from 'node:assert/strict';
import { execFile } from 'node:child_process';
import { createHash, randomBytes } from 'node:crypto';
import { writeFileSync } from 'node:fs';
import path from 'node:path';
import { withJourneyFixture, withLifecycle, withTempDir } from '../lifecycle.mjs';
import { withBillingWorker } from './checkout-guard.mjs';

const PATH = '/operator/v1/fixtures/journey-teardown';
const ERASE_PATH = '/operator/v1/fixtures/erase';
const token = randomBytes(32).toString('base64url');
const at = (local, domain = 'fixtures.kofra.invalid') => `${local}${'@'}${domain}`;
const target = at('journey-target');
const UNBILLED = 'ws_j1';
const BILLED = ['ws_j2', 'ws_j3'];
const TARGETS = [UNBILLED, ...BILLED];
const PARTIAL_UNBILLED = 'ws_00000000000000000000000001';
const PARTIAL_BILLED = 'ws_00000000000000000000000002';
const PARTIAL_SETTING_UP = 'ws_00000000000000000000000003';
const STRIPE_WORKSPACES = [...BILLED, PARTIAL_BILLED];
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

const userSql = (id, email) =>
	`INSERT INTO account_users (id, email, email_key, name, password_hash, email_verified_at, created_at, updated_at)
	 VALUES ('${id}', '${email}', '${email}', 'Fixture', 'x', 1, 1, 1)`;

function seedWorkspace(ws, user, billed, { tenant = `tenant_${ws}`, state = 'active' } = {}) {
	const tenantSql = tenant === null ? 'NULL' : `'${tenant}'`;
	const sql = [
		`INSERT INTO api_workspaces (id, tenant_id, state, created_at) VALUES ('${ws}', ${tenantSql}, '${state}', 1)`,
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

function seedNeighboursOnly() {
	return [
		...[...TABLES, 'api_audit'].map((table) => `DELETE FROM ${table}`),
		...Object.entries(NEIGHBOURS).flatMap(([ws, [id, email]]) => [
			userSql(id, email),
			...seedWorkspace(ws, id, true)
		]),
		`UPDATE billing_accounts SET lease_token = 'neighbour', lease_until = 4102444800
		 WHERE workspace_id = 'ws_near'`
	];
}

function seed() {
	return [
		...seedNeighboursOnly(),
		userSql('usr_target', target),
		...TARGETS.flatMap((ws) => seedWorkspace(ws, 'usr_target', ws !== UNBILLED))
	];
}

function fakeStorage(request) {
	const url = new URL(request.url);
	if (request.method === 'POST' && url.pathname === '/v1/smoke-tenants/erase') {
		return Response.json({ before: 0, after: 0 });
	}
	if (request.method === 'GET' && /^\/v1\/tenants\/[^/]+\/(buckets|keys)$/.test(url.pathname)) {
		return Response.json({ items: [], next: null });
	}
	return Response.json({ code: 'not_found' }, { status: 404 });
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
	stripe.clearHooks = () => {
		stripe.before = async () => {};
		stripe.fault = undefined;
	};
	stripe.reset = (overrides = {}) => {
		stripe.clearHooks();
		stripe.calls = [];
		stripe.state = Object.fromEntries(
			[...STRIPE_WORKSPACES, ...Object.keys(NEIGHBOURS)].map((ws) => [
				ws,
				overrides[ws] ?? { checkout: 'open', subscription: 'active' }
			])
		);
	};
	stripe.answers = (ws) => {
		const current = stripe.state[ws];
		return {
			[`GET /v1/checkout/sessions?customer=cus_${ws}&limit=100`]: () =>
				list(current.checkout ? [checkout(ws)] : []),
			[`POST /v1/checkout/sessions/cs_test_${ws}/expire`]: () => {
				stripe.state[ws].checkout = 'expired';
				return checkout(ws);
			},
			[`GET /v1/subscriptions?customer=cus_${ws}&status=all&limit=100`]: () =>
				list(current.subscription ? [subscription(ws)] : []),
			[`GET /v1/subscriptions/sub_${ws}`]: () => subscription(ws),
			[`DELETE /v1/subscriptions/sub_${ws}`]: () => {
				stripe.state[ws].subscription = 'canceled';
				return subscription(ws);
			}
		};
	};
	stripe.handler = async (request) => {
		const { origin, pathname, search } = new URL(request.url);
		const call = `${request.method} ${pathname}${search}`;
		const ws = STRIPE_WORKSPACES.find((id) => stripe.answers(id)[call]);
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
		await withBillingWorker(
			{
				outbound: stripe,
				storage: fakeStorage,
				settings: { OPERATOR_TOKEN_SHA256: createHash('sha256').update(token).digest('hex') }
			},
			async ({ mf, db }) => {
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
				const postOperator = async (route, email = target) => {
					const response = await api.fetch(`http://api.invalid${route}`, {
						method: 'POST',
						headers: { Authorization: `Bearer ${token}` },
						body: JSON.stringify({ email })
					});
					return [response.status, await response.json()];
				};
				const teardown = (email = target) => postOperator(PATH, email);
				const erase = (email = target) => postOperator(ERASE_PATH, email);
				const audited = async () =>
					(await db.prepare('SELECT outcome FROM api_audit ORDER BY rowid').all()).results.map(
						(row) => row.outcome
					);
				await run(...seedNeighboursOnly());
				const neighboursOnly = await dump();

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
				const reset = async (overrides) => {
					stripe.reset(overrides);
					await run(...seed());
				};
				const succeeds = async () => {
					const ended = activeTargets();
					const rows =
						(await dump()).billing_accounts.length > Object.keys(NEIGHBOURS).length
							? ROWS_DELETED
							: 0;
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
				const eraseAfterTeardown = async () => {
					const [firstStatus, firstBody] = await erase();
					assert.equal(firstStatus, 202, JSON.stringify(firstBody));
					assert.equal(firstBody.status, 'draining');
					await run(
						`UPDATE api_audit SET created_at = created_at - 120000
						 WHERE operation = 'operator.fixtures.reserve'`
					);
					const [secondStatus, secondBody] = await erase();
					assert.equal(secondStatus, 200, JSON.stringify(secondBody));
					assert.equal(secondBody.complete, true);
					for (const table of secondBody.tables) assert.equal(table.after, 0, table.table);
					const [afterStatus, afterBody] = await erase();
					assert.deepEqual([afterStatus, afterBody], [404, { error: 'fixture_not_found' }]);
					assert.deepEqual(await dump(), neighboursOnly);
				};
				const assertNeighboursIntact = async () => {
					const current = await dump();
					for (const table of TABLES) {
						for (const row of neighboursOnly[table]) {
							assert.ok(current[table].includes(row), `${table} neighbour intact: ${row}`);
						}
					}
					for (const ws of Object.keys(NEIGHBOURS)) {
						assert.deepEqual(stripe.state[ws], { checkout: 'open', subscription: 'active' }, ws);
					}
				};

				await t.test('without a failure, and again after it finished', async () => {
					await withLifecycle(async (scope) => {
						scope.defer('stripe.clearHooks', stripe.clearHooks);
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
				});

				for (const failure of failures(stripe))
					await t.test(`retries after: ${failure.name}`, async () => {
						await withLifecycle(async (scope) => {
							scope.defer('stripe.clearHooks', stripe.clearHooks);
							await reset();
							stripe.fault = failure.fault;
							let changes = 0;
							stripe.before = async (_, call) => {
								if (call !== failure.change?.call) return;
								await run(failure.change.sql);
								changes += 1;
							};
							await withLifecycle(async (attempt) => {
								if (failure.trigger) await attempt.trigger(db, 'injected', failure.trigger);
								assert.deepEqual(await teardown(), failure.answer);
							});
							assert.deepEqual(await audited(), failure.audited ?? ['failed']);
							if (failure.fault) assert.ok(stripe.calls.includes(failure.fault.call));
							if (failure.undo) {
								assert.equal(changes, 1);
								const [undone] = await run(failure.undo);
								assert.equal(undone.meta.changes, 1, 'teardown leaves the other change alone');
							}
							stripe.clearHooks();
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

				const seedPartialStage = async (stage) => {
					const stripeOverrides =
						stage === 'checkout_only'
							? { [PARTIAL_BILLED]: { checkout: 'open', subscription: null } }
							: stage === 'reserved_no_customer' || stage === 'inconsistent_no_customer'
								? { [PARTIAL_BILLED]: { checkout: null, subscription: null } }
								: {};
					stripe.reset(stripeOverrides);
					const statements = [...seedNeighboursOnly()];
					if (stage !== 'missing') statements.push(userSql('usr_target', target));
					if (stage === 'setting_up') {
						statements.push(
							...seedWorkspace(PARTIAL_SETTING_UP, 'usr_target', false, {
								tenant: null,
								state: 'setting_up'
							})
						);
					} else if (stage === 'unbilled') {
						statements.push(
							...seedWorkspace(PARTIAL_UNBILLED, 'usr_target', false, {
								tenant: 't_0000000000000001'
							})
						);
					} else if (stage === 'reserved_no_customer') {
						statements.push(
							...seedWorkspace(PARTIAL_BILLED, 'usr_target', false, {
								tenant: 't_0000000000000002'
							}),
							`INSERT INTO billing_accounts (workspace_id) VALUES ('${PARTIAL_BILLED}')`,
							`INSERT INTO billing_checkout_consent VALUES ('att_${PARTIAL_BILLED}', '${PARTIAL_BILLED}', 'usr_target', 'plan', 'r', '{}', 0, 'other', 1)`
						);
					} else if (stage === 'checkout_only') {
						statements.push(
							...seedWorkspace(PARTIAL_BILLED, 'usr_target', false, {
								tenant: 't_0000000000000002'
							}),
							`INSERT INTO billing_accounts (workspace_id, customer_id, checkout_id)
							 VALUES ('${PARTIAL_BILLED}', 'cus_${PARTIAL_BILLED}', 'cs_test_${PARTIAL_BILLED}')`,
							`INSERT INTO billing_checkout_consent VALUES ('att_${PARTIAL_BILLED}', '${PARTIAL_BILLED}', 'usr_target', 'plan', 'r', '{}', 0, 'other', 1)`
						);
					} else if (stage === 'inconsistent_no_customer') {
						statements.push(
							...seedWorkspace(PARTIAL_BILLED, 'usr_target', false, {
								tenant: 't_0000000000000002'
							}),
							`INSERT INTO billing_accounts (workspace_id, checkout_id)
							 VALUES ('${PARTIAL_BILLED}', 'cs_test_${PARTIAL_BILLED}')`
						);
					} else if (stage === 'full_billed') {
						statements.push(
							...seedWorkspace(PARTIAL_UNBILLED, 'usr_target', false, {
								tenant: 't_0000000000000001'
							}),
							...seedWorkspace(PARTIAL_BILLED, 'usr_target', true, {
								tenant: 't_0000000000000002'
							})
						);
					}
					await run(...statements);
				};

				await t.test('restores partial setup stages across failures and retries', async (st) => {
					await st.test('missing fixture returns zeros with zero Stripe calls', async () => {
						await seedPartialStage('missing');
						assert.deepEqual(await teardown(), [
							200,
							{ subscriptions_ended: 0, billing_rows_deleted: 0 }
						]);
						assert.deepEqual(stripe.calls, []);
						assert.deepEqual(await dump(), neighboursOnly);
					});

					await st.test(
						'user-only fixture leaves neighbours intact and erases cleanly',
						async () => {
							await seedPartialStage('user_only');
							assert.deepEqual(await teardown(), [
								200,
								{ subscriptions_ended: 0, billing_rows_deleted: 0 }
							]);
							assert.deepEqual(stripe.calls, []);
							await assertNeighboursIntact();
							await eraseAfterTeardown();
						}
					);

					await st.test(
						'setting_up workspace without tenant closes and erases cleanly',
						async () => {
							await seedPartialStage('setting_up');
							assert.deepEqual(await teardown(), [
								200,
								{ subscriptions_ended: 0, billing_rows_deleted: 0 }
							]);
							assert.deepEqual(stripe.calls, []);
							const ws = await db
								.prepare(`SELECT state FROM api_workspaces WHERE id = '${PARTIAL_SETTING_UP}'`)
								.first();
							assert.equal(ws.state, 'closed');
							await assertNeighboursIntact();
							await eraseAfterTeardown();
						}
					);

					await st.test('unbilled-only fixture retries cleanly after close failure', async () => {
						await withLifecycle(async (scope) => {
							scope.defer('stripe.clearHooks', stripe.clearHooks);
							await seedPartialStage('unbilled');
							const before = await dump();
							await withLifecycle(async (attempt) => {
								await attempt.trigger(
									db,
									'injected',
									`BEFORE UPDATE OF state ON api_workspaces WHEN NEW.id = '${PARTIAL_UNBILLED}'`
								);
								assert.deepEqual(await teardown(), UNAVAILABLE);
							});
							assert.deepEqual(await dump(), before);
							assert.deepEqual(stripe.calls, []);
							assert.deepEqual(await teardown(), [
								200,
								{ subscriptions_ended: 0, billing_rows_deleted: 0 }
							]);
							assert.deepEqual(await teardown(), [
								200,
								{ subscriptions_ended: 0, billing_rows_deleted: 0 }
							]);
							assert.deepEqual(stripe.calls, []);
							const ws = await db
								.prepare(`SELECT state FROM api_workspaces WHERE id = '${PARTIAL_UNBILLED}'`)
								.first();
							assert.equal(ws.state, 'closed');
							await assertNeighboursIntact();
							await eraseAfterTeardown();
						});
					});

					await st.test(
						'reserved checkout without Stripe customer retries across lease, close, and delete faults',
						async () => {
							const faults = [
								`BEFORE UPDATE OF lease_token ON billing_accounts WHEN NEW.workspace_id = '${PARTIAL_BILLED}' AND NEW.lease_token IS NOT NULL`,
								`BEFORE UPDATE OF state ON api_workspaces WHEN NEW.id = '${PARTIAL_BILLED}'`,
								`BEFORE DELETE ON billing_accounts WHEN OLD.workspace_id = '${PARTIAL_BILLED}'`
							];
							for (const trigger of faults) {
								await withLifecycle(async (scope) => {
									scope.defer('stripe.clearHooks', stripe.clearHooks);
									await seedPartialStage('reserved_no_customer');
									const before = await dump();
									await withLifecycle(async (attempt) => {
										await attempt.trigger(db, 'injected', trigger);
										assert.deepEqual(await teardown(), UNAVAILABLE);
									});
									assert.deepEqual(await dump(), before);
									assert.deepEqual(stripe.calls, []);
									assert.deepEqual(await teardown(), [
										200,
										{ subscriptions_ended: 0, billing_rows_deleted: 2 }
									]);
									assert.deepEqual(await teardown(), [
										200,
										{ subscriptions_ended: 0, billing_rows_deleted: 0 }
									]);
									assert.deepEqual(stripe.calls, []);
									await assertNeighboursIntact();
									await eraseAfterTeardown();
								});
							}
						}
					);

					await st.test(
						'open checkout without subscription expires session and retries refused and lost answers',
						async () => {
							const expireCall = `POST /v1/checkout/sessions/cs_test_${PARTIAL_BILLED}/expire`;
							for (const answerLost of [false, true]) {
								await withLifecycle(async (scope) => {
									scope.defer('stripe.clearHooks', stripe.clearHooks);
									await seedPartialStage('checkout_only');
									const before = await dump();
									stripe.fault = { call: expireCall, answerLost };
									assert.deepEqual(await teardown(), UNAVAILABLE);
									assert.ok(stripe.calls.includes(expireCall));
									assert.deepEqual(await dump(), before);
									stripe.clearHooks();
									assert.deepEqual(await teardown(), [
										200,
										{ subscriptions_ended: 0, billing_rows_deleted: 2 }
									]);
									assert.equal(stripe.state[PARTIAL_BILLED].checkout, 'expired');
									assert.deepEqual(await teardown(), [
										200,
										{ subscriptions_ended: 0, billing_rows_deleted: 0 }
									]);
									await assertNeighboursIntact();
									await eraseAfterTeardown();
								});
							}
						}
					);

					await st.test(
						'inconsistent partial billing row without customer_id fails closed and succeeds once repaired',
						async () => {
							await withLifecycle(async (scope) => {
								scope.defer('stripe.clearHooks', stripe.clearHooks);
								await seedPartialStage('inconsistent_no_customer');
								const before = await dump();
								assert.deepEqual(await teardown(), UNAVAILABLE);
								assert.deepEqual(stripe.calls, []);
								assert.deepEqual(await dump(), before);
								stripe.state[PARTIAL_BILLED] = { checkout: 'open', subscription: null };
								await run(
									`UPDATE billing_accounts SET customer_id = 'cus_${PARTIAL_BILLED}' WHERE workspace_id = '${PARTIAL_BILLED}'`
								);
								assert.deepEqual(await teardown(), [
									200,
									{ subscriptions_ended: 0, billing_rows_deleted: 1 }
								]);
								assert.equal(stripe.state[PARTIAL_BILLED].checkout, 'expired');
								await assertNeighboursIntact();
								await eraseAfterTeardown();
							});
						}
					);
				});

				await t.test(
					'lifecycle boundary unavoidably runs journey teardown on partial setup and body failures',
					async (st) => {
						const stages = [
							{ name: 'user_only', deleted: 0, ended: 0, closed: [] },
							{ name: 'setting_up', deleted: 0, ended: 0, closed: [PARTIAL_SETTING_UP] },
							{ name: 'unbilled', deleted: 0, ended: 0, closed: [PARTIAL_UNBILLED] },
							{ name: 'reserved_no_customer', deleted: 2, ended: 0, closed: [PARTIAL_BILLED] },
							{ name: 'checkout_only', deleted: 2, ended: 0, closed: [PARTIAL_BILLED] },
							{
								name: 'full_billed',
								deleted: BILLING_TABLES.length,
								ended: 1,
								closed: [PARTIAL_UNBILLED, PARTIAL_BILLED]
							}
						];
						for (const stage of stages) {
							await st.test(`partial setup abort at ${stage.name} restores state`, async () => {
								let teardownReply;
								await assert.rejects(
									() =>
										withJourneyFixture(
											{
												setup: async () => {
													await seedPartialStage(stage.name);
													throw new Error(`partial setup aborted at ${stage.name}`);
												},
												teardown: async () => {
													teardownReply = await teardown();
													assert.equal(teardownReply[0], 200);
												},
												onReset: stripe.clearHooks
											},
											() => {
												assert.fail('body must not run after partial setup failure');
											}
										),
									new RegExp(`partial setup aborted at ${stage.name}`)
								);
								assert.deepEqual(teardownReply, [
									200,
									{ subscriptions_ended: stage.ended, billing_rows_deleted: stage.deleted }
								]);
								for (const ws of stage.closed) {
									const row = await db
										.prepare('SELECT state FROM api_workspaces WHERE id = ?1')
										.bind(ws)
										.first();
									assert.equal(row.state, 'closed', `${ws} closed`);
								}
								await assertNeighboursIntact();
								await eraseAfterTeardown();
							});
						}

						await st.test(
							'mid-journey failure blocks erase until teardown and then restores baseline',
							async () => {
								await seedPartialStage('full_billed');
								const [blockedStatus, blockedBody] = await erase();
								assert.deepEqual(
									[blockedStatus, blockedBody],
									[409, { error: 'fixture_not_erasable' }]
								);

								let teardownReply;
								await assert.rejects(
									() =>
										withJourneyFixture(
											{
												setup: async () => {
													await seedPartialStage('full_billed');
													return { email: target };
												},
												teardown: async () => {
													teardownReply = await teardown();
													assert.equal(teardownReply[0], 200);
												},
												onReset: stripe.clearHooks
											},
											async () => {
												throw new Error('journey step failed after checkout');
											}
										),
									/journey step failed after checkout/
								);
								assert.deepEqual(teardownReply, [
									200,
									{ subscriptions_ended: 1, billing_rows_deleted: BILLING_TABLES.length }
								]);
								assert.deepEqual(stripe.state[PARTIAL_BILLED], {
									checkout: 'expired',
									subscription: 'canceled'
								});
								await assertNeighboursIntact();
								await eraseAfterTeardown();
							}
						);

						await st.test(
							'transient teardown failure surfaces alongside body error, clears local hooks, and stays retryable',
							async () => {
								const faultCall = `DELETE /v1/subscriptions/sub_${PARTIAL_BILLED}`;
								await seedPartialStage('full_billed');
								const before = await dump();
								let caught;
								try {
									await withJourneyFixture(
										{
											setup: async () => ({ email: target }),
											teardown: async () => {
												const [status] = await teardown();
												if (status !== 200) throw new Error(`teardown returned ${status}`);
											},
											onReset: stripe.clearHooks
										},
										async () => {
											stripe.fault = { call: faultCall, answerLost: false };
											throw new Error('journey body failed');
										}
									);
								} catch (error) {
									caught = error;
								}
								assert.ok(
									caught instanceof AggregateError,
									'preserves primary and teardown errors'
								);
								assert.equal(caught.errors.length, 2);
								assert.match(caught.errors[0].message, /journey body failed/);
								assert.match(caught.errors[1].message, /teardown returned 503/);
								assert.equal(
									stripe.fault,
									undefined,
									'onReset clears Stripe fault even after teardown error'
								);
								assert.deepEqual(await dump(), before, 'fixture remains open and intact for retry');
								assert.deepEqual(await teardown(), [
									200,
									{ subscriptions_ended: 1, billing_rows_deleted: BILLING_TABLES.length }
								]);
								await assertNeighboursIntact();
								await eraseAfterTeardown();
							}
						);
					}
				);

				await t.test(
					'withBillingWorker disposes Miniflare immediately on partial migration failure and exits naturally',
					async () => {
						await withTempDir('kofra-bad-migrations-', async (dir) => {
							const badMigrations = path.join(dir, 'migrations');
							writeFileSync(path.join(dir, '0001_ok.sql'), 'CREATE TABLE t_ok (id INTEGER);');
							writeFileSync(path.join(dir, '0002_bad.sql'), 'THIS IS NOT VALID SQL;');
							await assert.rejects(
								() => withBillingWorker({ migrationsDir: dir }, () => assert.fail('must not run')),
								/SQLITE_ERROR|syntax error/i
							);
							const probe = path.join(dir, 'probe-dispose.mjs');
							const guardUrl = new URL('./checkout-guard.mjs', import.meta.url).href;
							writeFileSync(
								probe,
								[
									`import { withBillingWorker } from ${JSON.stringify(guardUrl)};`,
									`try {`,
									`\tawait withBillingWorker({ migrationsDir: ${JSON.stringify(dir)} }, () => { throw new Error('unexpected'); });`,
									`\tprocess.exitCode = 2;`,
									`} catch (error) {`,
									`\tif (!/SQLITE_ERROR|syntax error/i.test(String(error))) throw error;`,
									`\tconsole.log('DISPOSED_AND_EXITED');`,
									`}`
								].join('\n')
							);
							const { error, stdout, stderr } = await new Promise((resolve) =>
								execFile(
									process.execPath,
									[probe],
									{ timeout: 10_000, cwd: path.dirname(badMigrations) },
									(err, out, errOut) => resolve({ error: err, stdout: out, stderr: errOut })
								)
							);
							assert.equal(error, null, `child must exit naturally without hanging: ${stderr}`);
							assert.equal(stdout.trim(), 'DISPOSED_AND_EXITED');
						});
					}
				);
			}
		);
	});
}
