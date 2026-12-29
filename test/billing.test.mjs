import { billingDefaults, billingSettings, billingTerms } from './fixtures/billing.mjs';
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { mkdtempSync, readFileSync, readdirSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { DatabaseSync } from 'node:sqlite';
import { matchFailure } from '../.agents/skills/verify-usage-totals/self-test.mjs';
import {
	approvedCatalog,
	billingConfig,
	legalConfig,
	selfServeConfig,
	sellerSettings,
	migrationName
} from '../tools/release/billing.mjs';

const legal = {
	SELLER_LEGAL_NAME: 'Test Seller',
	SELLER_ADDRESS: 'Temporary Fixture Address',
	SELLER_JURISDICTION: 'Fixture Jurisdiction',
	SUPPORT_EMAIL: `support${'@'}example.com`,
	BACKUP_PURGE_DAYS: '30'
};

test('billing release configuration is off by default in production', () => {
	assert.deepEqual(billingConfig('production', {}), {
		enabled: false,
		api: {
			BILLING_ENABLED: 'false',
			BILLING_METER_EVENTS_ENABLED: 'false',
			BILLING_DATA_DELETE_ENABLED: 'false'
		},
		console: { BILLING_ENABLED: 'false' },
		secrets: {}
	});
	assert.throws(
		() => billingConfig('staging', { BILLING_METER_EVENTS_ENABLED: 'true' }),
		/require billing/
	);
	assert.throws(() => billingConfig('staging', { BILLING_ENABLED: 'true' }), /SELLER_LEGAL_NAME/);
});

test('billing releases isolate Stripe modes and validate the owner rollout', (t) => {
	const dir = mkdtempSync(join(tmpdir(), 'kofra-billing-config-'));
	t.after(() => rmSync(dir, { recursive: true }));
	writeFileSync(join(dir, 'defaults.json'), JSON.stringify(billingDefaults));
	writeFileSync(join(dir, 'terms.json'), JSON.stringify(billingTerms));
	const env = { ...legal, ...billingSettings, STORAGE_SERVICE: 'fixture' };
	const config = (target, keyMode, settings = {}, keyClass = 'rk') =>
		billingConfig(
			target,
			{ ...env, STRIPE_SECRET_KEY: `${keyClass}_${keyMode}_${'x'.repeat(12)}`, ...settings },
			dir
		);
	assert.equal(config('staging', 'test').enabled, true);
	const metered = { BILLING_METER_EVENTS_ENABLED: 'true' };
	assert.equal(config('staging', 'test', metered).api.BILLING_METER_EVENTS_ENABLED, 'true');
	assert.throws(() => config('production', 'live', metered, 'sk'), /usage reconciliation/);
	assert.throws(() => config('staging', 'live'), /STRIPE_SECRET_KEY/);
	assert.throws(() => config('production', 'test'), /STRIPE_SECRET_KEY/);
	assert.equal(config('production', 'live', {}, 'sk').enabled, true);
	const workspace = `ws_${'a'.repeat(26)}`;
	const restricted = config('production', 'live', { BILLING_ALLOWED_ACCOUNTS: workspace });
	assert.equal(restricted.secrets.BILLING_ALLOWED_ACCOUNTS, workspace);
	assert.equal(restricted.api.BILLING_ALLOWED_ACCOUNTS, undefined);
	assert.equal(restricted.console.BILLING_ALLOWED_ACCOUNTS, undefined);
	assert.equal(restricted.api.BILLING_DATA_DELETE_ENABLED, 'false');
	assert.equal(config('production', 'live').secrets.BILLING_ALLOWED_ACCOUNTS, 'off');
	for (const allowed of [`${workspace},${workspace}`, `${workspace},`, 'ws_abc']) {
		assert.throws(
			() => config('production', 'live', { BILLING_ALLOWED_ACCOUNTS: allowed }),
			/BILLING_ALLOWED_ACCOUNTS/
		);
	}
	assert.throws(
		() => config('production', 'live', { STRIPE_WEBHOOK_SECRET: 'invalid' }),
		/STRIPE_WEBHOOK_SECRET/
	);
});

test('a billing release refuses bundled terms and policy that the Worker refuses', (t) => {
	const dir = mkdtempSync(join(tmpdir(), 'kofra-billing-bundle-'));
	t.after(() => rmSync(dir, { recursive: true }));
	const env = {
		...legal,
		...billingSettings,
		STORAGE_SERVICE: 'fixture',
		STRIPE_SECRET_KEY: `rk_test_${'x'.repeat(12)}`
	};
	const config = ({ terms = billingTerms, defaults }) => {
		writeFileSync(join(dir, 'terms.json'), JSON.stringify(terms));
		writeFileSync(join(dir, 'defaults.json'), JSON.stringify({ ...billingDefaults, ...defaults }));
		return billingConfig('staging', env, dir);
	};
	assert.equal(config({}).enabled, true);

	const [backups, other] = billingTerms;
	for (const terms of [
		{ clauses: billingTerms },
		[],
		[other],
		[backups, backups],
		[backups, { ...other, title: ' ' }],
		[backups, { title: other.title, body: other.text }],
		[backups, { ...other, '\ud800': 'x' }]
	]) {
		assert.throws(() => config({ terms }), /terms\.json/, JSON.stringify(terms));
	}
	for (const field of ['title', 'text']) {
		const withValue = (value) => [backups, { ...other, [field]: value }];
		for (const value of ['', '\u0085', ' \u0085\u3000', '\ud800', 'Half a \udc00 pair']) {
			const terms = withValue(value);
			assert.throws(() => config({ terms }), /terms\.json/, JSON.stringify(terms));
		}
		for (const value of ['\ufeff', '\u0085Mixed\ufeff', '\u{1f600}']) {
			const terms = withValue(value);
			assert.equal(config({ terms }).api.KOFRA_BILLING_TERMS, JSON.stringify(terms));
		}
	}

	const [, fields] = readFileSync('workers/kofra-api/src/billing/policy.rs', 'utf8').match(
		/struct Policy \{(.*?)\n\}/s
	);
	const fromTheCatalog = ['PRICE_EXTRA_PER_GB', 'PLANS', 'COSTS', 'DOWNLOAD_MULTIPLE'];
	const required = [...fields.matchAll(/pub (\w+):/g)]
		.map(([, name]) => name.toUpperCase())
		.filter((key) => !fromTheCatalog.includes(key));
	assert.ok(required.includes('REFUND_WINDOW_DAYS'));
	for (const key of required) {
		assert.throws(() => config({ defaults: { [key]: undefined } }), new RegExp(key), key);
	}
	for (const [key, value] of [
		['ANNUAL_AUTO_RENEW', 'true'],
		['TAX_INCLUSIVE_DISPLAY_REGIONS', 'EU'],
		['DELETION_WARNING_DAYS', []]
	]) {
		assert.throws(() => config({ defaults: { [key]: value } }), new RegExp(key), key);
	}
	for (const defaults of [
		{ TAX_INCLUSIVE_DISPLAY_REGIONS: ['EU', '\ud800'] },
		{ UNUSED: { nested: '\udc00' } },
		{ '\ud800': 'x' }
	]) {
		assert.throws(() => config({ defaults }), /Unicode/, JSON.stringify(defaults));
	}
	assert.equal(config({ defaults: { UNUSED: '\u{1f600}' } }).enabled, true);
});

test('a billing release checks and sends one effective data deletion setting', (t) => {
	const dir = mkdtempSync(join(tmpdir(), 'kofra-billing-deletion-'));
	t.after(() => rmSync(dir, { recursive: true }));
	writeFileSync(join(dir, 'terms.json'), JSON.stringify(billingTerms));
	const sent = (target, bundled, setting) => {
		const defaults = { ...billingDefaults, BILLING_DATA_DELETE_ENABLED: bundled };
		writeFileSync(join(dir, 'defaults.json'), JSON.stringify(defaults));
		const mode = target === 'production' ? 'live' : 'test';
		const env = {
			...legal,
			...billingSettings,
			STORAGE_SERVICE: 'fixture',
			STRIPE_SECRET_KEY: `rk_${mode}_${'x'.repeat(12)}`,
			BILLING_DATA_DELETE_ENABLED: setting
		};
		const { api } = billingConfig(target, env, dir);
		const policy = JSON.parse(api.KOFRA_BILLING_POLICY);
		assert.equal(api.BILLING_DATA_DELETE_ENABLED, String(policy.BILLING_DATA_DELETE_ENABLED));
		return policy.BILLING_DATA_DELETE_ENABLED;
	};
	for (const bundled of [undefined, 'yes', true, false]) {
		assert.equal(sent('production', bundled), false);
		for (const target of ['staging', 'production']) {
			assert.equal(sent(target, bundled, 'true'), true);
			assert.equal(sent(target, bundled, 'false'), false);
			assert.throws(() => sent(target, bundled, 'yes'), /BILLING_DATA_DELETE_ENABLED/);
		}
	}
	assert.equal(sent('staging', true), true);
	for (const bundled of [undefined, 'yes', null]) {
		assert.throws(() => sent('staging', bundled), /BILLING_DATA_DELETE_ENABLED/);
	}
});

test('billing requires each seller detail and a verified positive backup purge window', () => {
	assert.deepEqual(legalConfig(legal), legal);
	for (const setting of Object.keys(legal)) {
		assert.throws(() => legalConfig({ ...legal, [setting]: ' ' }), new RegExp(setting));
	}
	for (const email of ['ops..desk@example.com', `ops${'@'}-example.com`, 'ops@example..com']) {
		assert.throws(() => legalConfig({ ...legal, SUPPORT_EMAIL: email }), /SUPPORT_EMAIL/);
	}
	assert.throws(
		() => legalConfig({ ...legal, SELLER_LEGAL_NAME: 'é'.repeat(101) }),
		/SELLER_LEGAL_NAME/
	);
	assert.throws(() => legalConfig({ ...legal, BACKUP_PURGE_DAYS: 'unknown' }), /BACKUP_PURGE_DAYS/);
	assert.throws(
		() => billingConfig('staging', { ...legal, BILLING_ENABLED: 'true' }),
		/STORAGE_SERVICE/
	);
	assert.throws(
		() =>
			billingConfig('production', {
				...legal,
				BILLING_ENABLED: 'true',
				STORAGE_SERVICE: 'fixture',
				BILLING_METER_EVENTS_ENABLED: 'true'
			}),
		/usage reconciliation/
	);
});

test('only a billing-enabled release requires a Stripe statement descriptor', () => {
	const seller = {
		...legal,
		SELLER_LEGAL_NAME: 'Fixture Storage and Trade Limited',
		STORAGE_SERVICE: 'fixture'
	};
	assert.equal(legalConfig(seller).SELLER_LEGAL_NAME, seller.SELLER_LEGAL_NAME);
	assert.equal(billingConfig('staging', seller).enabled, false);
	assert.throws(
		() => billingConfig('staging', { ...seller, BILLING_ENABLED: 'true' }),
		/SELLER_LEGAL_NAME must fit the Stripe subscription statement descriptor/
	);
});

test('billing uses the shared public support address while keeping the seller facts required', (t) => {
	const dir = mkdtempSync(join(tmpdir(), 'kofra-seller-'));
	t.after(() => rmSync(dir, { recursive: true }));
	writeFileSync(
		join(dir, 'seller-defaults.json'),
		JSON.stringify({
			SELLER_LEGAL_NAME: 'Default Name',
			SELLER_ADDRESS: 'Default Address',
			SELLER_JURISDICTION: 'Default Jurisdiction',
			SUPPORT_EMAIL: legal.SUPPORT_EMAIL
		})
	);
	assert.equal(sellerSettings({ SUPPORT_EMAIL: '' }, dir).SUPPORT_EMAIL, legal.SUPPORT_EMAIL);
	assert.equal(
		sellerSettings({ SUPPORT_EMAIL: 'help@example.com' }, dir).SUPPORT_EMAIL,
		'help@example.com'
	);
	for (const key of ['SELLER_LEGAL_NAME', 'SELLER_ADDRESS', 'SELLER_JURISDICTION']) {
		for (const value of [undefined, ' ']) {
			assert.throws(
				() => billingConfig('staging', { ...legal, [key]: value, BILLING_ENABLED: 'true' }, dir),
				new RegExp(key)
			);
		}
	}
});

function database() {
	const db = new DatabaseSync(':memory:');
	db.exec('PRAGMA foreign_keys = ON');
	for (const file of readdirSync('migrations')
		.filter((f) => migrationName.test(f))
		.sort())
		db.exec(readFileSync(`migrations/${file}`, 'utf8'));

	db.exec(`
		INSERT INTO api_workspaces (id, tenant_id, state, created_at)
		VALUES ('ws_one', 'tenant_one', 'active', 1), ('ws_two', 'tenant_two', 'active', 1);
		INSERT INTO billing_accounts (workspace_id, customer_id)
		VALUES ('ws_one', 'cus_fixture');
	`);
	return db;
}

test('the release schema includes billing and isolates billing records', () => {
	const db = database();
	assert.throws(
		() =>
			db.exec(
				"INSERT INTO billing_accounts (workspace_id, customer_id) VALUES ('ws_two', 'cus_fixture')"
			),
		/UNIQUE constraint/
	);

	const event = db.prepare(`
		INSERT INTO billing_webhook_events (id, received_at) VALUES (?, ?)
		ON CONFLICT(id) DO UPDATE SET id = excluded.id RETURNING processed_at
	`);
	assert.equal(event.get('evt_fixture_checkout', 1).processed_at, null);
	db.exec("UPDATE billing_webhook_events SET processed_at = 2 WHERE id = 'evt_fixture_checkout'");
	assert.equal(event.get('evt_fixture_checkout', 3).processed_at, 2);
	assert.equal(db.prepare('SELECT count(*) AS n FROM billing_webhook_events').get().n, 1);
});

test('payment retries share one notice, including out-of-order failures and webhook replays', () => {
	const db = database();
	const queue = db.prepare(
		readFileSync('workers/kofra-api/src/billing/queue-payment-failure.sql', 'utf8')
	);
	const notices = db.prepare('SELECT due_at FROM billing_lifecycle_jobs WHERE message IS NOT NULL');
	db.exec(`UPDATE billing_accounts SET subscription_id = 'sub_fixture', status = 'past_due',
		payment_failed_at = 110, lease_token = 'lease_fixture', lease_until = 300`);
	const enqueue = (at, now = 200) =>
		queue.run('ws_one', 'lease_fixture', now, 'sub_fixture', at, 'Fixture notice').changes;
	assert.equal(enqueue(110, 300), 0);
	assert.equal(enqueue(110), 1);
	assert.equal(enqueue(110), 0);
	assert.equal(enqueue(120), 0);
	db.exec('UPDATE billing_accounts SET payment_failed_at = 100');
	assert.equal(enqueue(100), 0);
	assert.deepEqual(
		notices.all().map((row) => row.due_at),
		[110]
	);

	db.exec("UPDATE billing_accounts SET status = 'active', payment_failed_at = NULL");
	assert.equal(enqueue(130), 0);
	db.exec("UPDATE billing_accounts SET status = 'past_due', payment_failed_at = 150");
	assert.equal(enqueue(150), 1);
	assert.deepEqual(
		notices
			.all()
			.map((row) => row.due_at)
			.sort(),
		[110, 150]
	);
});

test('notice delivery suppresses stale and duplicate dunning jobs already in the database', () => {
	const db = database();
	const current = db.prepare(
		readFileSync('workers/kofra-api/src/billing/payment-failure-notice-current.sql', 'utf8')
	);
	db.exec(`UPDATE billing_accounts SET subscription_id = 'sub_fixture', status = 'past_due',
		payment_failed_at = 100;
		INSERT INTO billing_lifecycle_jobs (workspace_id, subscription_id, kind, due_at, message)
		VALUES ('ws_one', 'sub_fixture', 'payment_failed', 90, 'An older failure'),
		       ('ws_one', 'sub_fixture', 'payment_failed', 100, 'The first failure'),
		       ('ws_one', 'sub_fixture', 'payment_failed', 110, 'A payment retry');`);
	const eligible = (at) => current.get('ws_one', 'sub_fixture', at) !== undefined;
	assert.equal(eligible(90), false);
	assert.equal(eligible(100), true);
	assert.equal(eligible(110), false);
	db.exec('UPDATE billing_lifecycle_jobs SET notified_at = 120 WHERE due_at = 110');
	assert.equal(eligible(100), false);
	db.exec("UPDATE billing_accounts SET status = 'active', payment_failed_at = NULL");
	assert.equal(eligible(110), false);
	db.exec("UPDATE billing_accounts SET status = 'unpaid', payment_failed_at = 130");
	assert.equal(eligible(110), false);
	assert.equal(eligible(130), true);
	assert.equal(current.get('ws_one', 'sub_other', 130), undefined);
});

test('self-serve is off by default and needs billing on', () => {
	assert.equal(selfServeConfig('production', {}, { enabled: false }), false);
	assert.equal(
		selfServeConfig('staging', { SELF_SERVE_ENABLED: 'false' }, { enabled: true }),
		false
	);
	assert.equal(selfServeConfig('staging', { SELF_SERVE_ENABLED: 'true' }, { enabled: true }), true);
	assert.throws(
		() => selfServeConfig('staging', { SELF_SERVE_ENABLED: 'true' }, { enabled: false }),
		/requires billing/
	);
	assert.throws(
		() => selfServeConfig('production', { SELF_SERVE_ENABLED: 'true' }, { enabled: true }),
		/Production self-serve is disabled/
	);
	assert.throws(
		() => selfServeConfig('staging', { SELF_SERVE_ENABLED: 'yes' }, { enabled: true }),
		/Invalid/
	);
});

test('the funnel marks count each step once, fenced to the lease', () => {
	const db = database();
	const sql = (name) => readFileSync(`workers/kofra-api/src/billing/${name}.sql`, 'utf8');
	const firstPut = db.prepare(sql('mark-first-put'));
	const paid = db.prepare(sql('mark-paid'));
	const checkout = db.prepare(sql('mark-checkout'));
	db.exec(`UPDATE billing_accounts SET lease_token = 'lease', lease_until = 100, plan = 'storage',
		base_price_id = 'price_a', overage_price_id = 'price_b', plan_snapshot = '{}'
		WHERE workspace_id = 'ws_one'`);
	assert.equal(firstPut.all('ws_one', 10).length, 0, 'not paid: nothing to count');
	db.exec("UPDATE billing_accounts SET subscription_id = 'sub_one' WHERE workspace_id = 'ws_one'");
	assert.equal(firstPut.all('ws_one', 10).length, 0, 'linked but unpaid: nothing to count');
	db.exec("UPDATE billing_accounts SET payment_verified = 1 WHERE workspace_id = 'ws_one'");
	assert.deepEqual(
		firstPut.all('ws_one', 11).map((r) => r.plan),
		['storage']
	);
	assert.equal(firstPut.all('ws_one', 12).length, 0, 'counted once');
	assert.equal(paid.all('ws_one', 'lease', 50).length, 0, 'not active yet');
	db.exec("UPDATE billing_accounts SET status = 'active' WHERE workspace_id = 'ws_one'");
	assert.equal(paid.all('ws_one', 'other', 50).length, 0, 'another lease token');
	assert.equal(paid.all('ws_one', 'lease', 100).length, 0, 'an expired lease');
	assert.deepEqual(
		paid.all('ws_one', 'lease', 50).map((r) => r.plan),
		['storage']
	);
	assert.equal(paid.all('ws_one', 'lease', 50).length, 0, 'counted once');
	db.exec("UPDATE billing_accounts SET subscription_id = 'sub_two' WHERE workspace_id = 'ws_one'");
	assert.equal(paid.all('ws_one', 'lease', 50).length, 1, 'a new subscription counts again');
	assert.equal(checkout.run('ws_one', 'other', 50, 'cs_test_a').changes, 0, 'another lease token');
	assert.equal(checkout.run('ws_one', 'lease', 100, 'cs_test_a').changes, 0, 'an expired lease');
	assert.equal(checkout.run('ws_one', 'lease', 50, 'cs_test_a').changes, 1);
	assert.equal(checkout.run('ws_one', 'lease', 50, 'cs_test_a').changes, 0, 'recovered: once');
	assert.equal(checkout.run('ws_one', 'lease', 50, 'cs_test_b').changes, 1);
});

test('every billing write is fenced to the lease, and only for the linked subscription', () => {
	const db = database();
	db.exec(`UPDATE billing_accounts SET lease_token = 'lease', lease_until = 100,
		subscription_id = 'sub_one' WHERE workspace_id = 'ws_one'`);
	const statement = (needle, args) => {
		const stmt = db.prepare(rustSql('db.rs', needle).replace('{set}', 'status = ?4'));
		return (token, now, ...rest) => stmt.run('ws_one', token, now, ...(rest.length ? rest : args));
	};
	const writes = {
		update: statement('SET {set}', ['active']),
		period: statement('INSERT INTO billing_usage_periods', [
			0,
			86400,
			'cus_fixture',
			'sub_one',
			'payg',
			'mtr_a',
			'mtr_b',
			'{}'
		]),
		action: statement('INSERT INTO billing_customer_actions', ['sub_one', 'usr_x', 'cancel', 0]),
		job: statement(
			'INSERT OR IGNORE INTO billing_lifecycle_jobs (workspace_id, subscription_id, kind, due_at)',
			['sub_one', 'end_subscription', 10]
		),
		notice: statement('kind, due_at, message)', ['sub_one', 'notice', 10, 'Fixture notice'])
	};
	for (const [name, write] of Object.entries(writes)) {
		assert.equal(write('other', 50).changes, 0, `${name}: another lease token`);
		assert.equal(write('lease', 100).changes, 0, `${name}: an expired lease`);
	}
	for (const name of ['action', 'job', 'notice']) {
		const args = {
			action: ['sub_other', 'usr_x', 'cancel', 0],
			job: ['sub_other', 'end_subscription', 10],
			notice: ['sub_other', 'notice', 10, 'Fixture notice']
		}[name];
		assert.equal(writes[name]('lease', 50, ...args).changes, 0, `${name}: another subscription`);
	}
	for (const [name, write] of Object.entries(writes))
		assert.equal(write('lease', 50).changes, 1, `${name}: the lease holder`);
	assert.equal(writes.period('lease', 50).changes, 1, 'a repeated period is accepted');
	assert.equal(
		writes.period('lease', 50, 0, 90000, 'cus_fixture', 'sub_one', 'payg', 'mtr_a', 'mtr_b', '{}')
			.changes,
		0,
		'a recorded period end is immutable'
	);
	assert.equal(writes.action('lease', 50).changes, 1, 'a repeated instruction is accepted');
	assert.equal(db.prepare('SELECT count(*) AS n FROM billing_customer_actions').get().n, 1);
});

test('legacy cancellations stay pending and automatic writes never downgrade them', () => {
	const db = database();
	db.exec(`UPDATE billing_accounts SET lease_token = 'lease', lease_until = 2000000,
		subscription_id = 'sub_one', status = 'active', contract_started_at = 1
		WHERE workspace_id = 'ws_one'`);
	const pending = db.prepare(rustSql('actions.rs', 'SELECT kind FROM billing_customer_actions'));
	const record = db.prepare(rustSql('db.rs', 'INSERT INTO billing_customer_actions'));
	db.prepare(
		`INSERT INTO billing_customer_actions (workspace_id, subscription_id, owner_id, kind, requested_at)
		 VALUES ('ws_one', 'sub_one', 'usr_x', 'cancel', 864001)`
	).run();
	assert.equal(pending.get('ws_one', 'sub_one')?.kind, 'cancel', 'legacy row stays pending');
	assert.equal(record.run('ws_one', 'lease', 864002, 'sub_one', 'usr_x', 'cancel', 0).changes, 1);
	assert.equal(pending.get('ws_one', 'sub_one')?.kind, 'cancel', 'auto write preserves NULL');
	assert.equal(record.run('ws_one', 'lease', 864003, 'sub_one', 'usr_x', 'cancel', 1).changes, 1);
	assert.equal(pending.get('ws_one', 'sub_one')?.kind, 'cancel', 'manual write stays pending');
	db.exec("DELETE FROM billing_customer_actions WHERE workspace_id = 'ws_one'");
	assert.equal(record.run('ws_one', 'lease', 864004, 'sub_one', 'usr_x', 'cancel', 0).changes, 1);
	assert.equal(pending.get('ws_one', 'sub_one'), undefined, 'auto row clears without end date');
	db.prepare(
		`INSERT INTO billing_customer_actions (workspace_id, subscription_id, owner_id, kind, requested_at)
		 VALUES ('ws_one', 'sub_one', 'usr_x', 'cancel', 864005)
		 ON CONFLICT(workspace_id, subscription_id, kind) DO UPDATE SET kind = excluded.kind`
	).run();
	const row = db
		.prepare("SELECT manual_review FROM billing_customer_actions WHERE workspace_id = 'ws_one'")
		.get();
	assert.equal(row.manual_review, null);
	assert.equal(pending.get('ws_one', 'sub_one')?.kind, 'cancel', 'rollback retry stays pending');
});

test('a closed workspace gets no billing account or lease, and lifecycle work needs a paid invoice', () => {
	const db = database();
	const create = db.prepare(
		rustSql('sessions.rs', 'INSERT OR IGNORE INTO billing_accounts (workspace_id)')
	);
	const claim = db.prepare(rustSql('db.rs', 'AND EXISTS (SELECT 1 FROM api_workspaces'));
	const due = db.prepare(
		rustSql('lifecycle.rs', 'FROM billing_accounts WHERE next_lifecycle_at <= ?1')
	);
	db.exec("UPDATE api_workspaces SET state = 'closed'");
	assert.equal(create.run('ws_two').changes, 0, 'no account for a closed workspace');
	assert.equal(claim.run('lease', 100, 'ws_one', 50).changes, 0, 'no lease on a closed workspace');
	db.exec("UPDATE api_workspaces SET state = 'active'");
	assert.equal(create.run('ws_two').changes, 1);
	assert.equal(claim.run('lease', 100, 'ws_one', 50).changes, 1);

	db.exec(
		"UPDATE billing_accounts SET next_lifecycle_at = 10, subscription_id = 'sub_one' WHERE workspace_id = 'ws_one'"
	);
	assert.equal(due.all(50).length, 0, 'a subscription that never paid');
	db.exec("UPDATE billing_accounts SET ever_billed = 1 WHERE workspace_id = 'ws_one'");
	assert.equal(due.all(50).length, 1);
});

test('journey teardown closes and clears workspaces only if every fixture and lease still matches', () => {
	const db = database();
	const at = (local) => `${local}${'@'}fixtures.kofra.invalid`;
	db.exec(`
		INSERT INTO account_users (id, email, email_key, name, password_hash, email_verified_at, epoch, created_at, updated_at)
		VALUES ('usr_j', '${at('journey-1')}', '${at('journey-1')}', 'J', 'x', 1, 0, 1, 1),
		       ('usr_s', '${at('smoke-1')}', '${at('smoke-1')}', 'S', 'x', 1, 0, 1, 1);
		INSERT INTO api_members (workspace_id, user_id, role, status, created_at)
		VALUES ('ws_one', 'usr_j', 'owner', 'active', 1), ('ws_two', 'usr_j', 'owner', 'active', 1),
		       ('ws_two', 'usr_s', 'viewer', 'active', 1);
		INSERT INTO billing_accounts (workspace_id, customer_id) VALUES ('ws_two', 'cus_two');
	`);
	for (const ws of ['ws_one', 'ws_two'])
		db.exec(`
			INSERT INTO billing_checkout_consent VALUES ('att_${ws}', '${ws}', 'usr_j', 'storage', 'r', '{}', 0, 'other', 1);
			INSERT INTO billing_storage_daily VALUES ('${ws}', 86400, 1);
			INSERT INTO billing_lifecycle_jobs (workspace_id, subscription_id, kind, due_at) VALUES ('${ws}', 'sub_x', 'notice', 1);
			INSERT INTO billing_usage_periods (workspace_id, start_at, end_at, customer_id, subscription_id, plan, plan_snapshot, download_meter_id)
			VALUES ('${ws}', 0, 86400, 'cus', 'sub_x', 'storage', '{}', 'mtr');
			INSERT INTO billing_meter_reports VALUES ('mr_${ws}', '${ws}', 0, 'download', 'e', 1, 1, 'cus');
			INSERT INTO billing_meter_delivery VALUES ('mr_${ws}', 1, 1, NULL);
			INSERT INTO billing_customer_actions (workspace_id, subscription_id, owner_id, kind, requested_at) VALUES ('${ws}', 'sub_x', 'usr_j', 'cancel', 1);
		`);
	db.exec(`
		INSERT INTO api_workspaces (id, tenant_id, state, created_at) VALUES ('ws_three', 'tenant_three', 'active', 1);
		INSERT INTO api_members (workspace_id, user_id, role, status, created_at)
		VALUES ('ws_three', 'usr_j', 'owner', 'active', 1), ('ws_three', 'usr_gone', 'viewer', 'active', 1);
		INSERT INTO billing_accounts (workspace_id, customer_id) VALUES ('ws_three', 'cus_three');
	`);
	const deletes = readFileSync('workers/kofra-api/src/billing/journey-teardown.sql', 'utf8')
		.split(';\n')
		.map((part) =>
			part
				.split('\n')
				.filter((line) => !line.startsWith('--'))
				.join('\n')
		)
		.filter((sql) => sql.trim());
	assert.equal(deletes.length, 8);
	const guard = db.prepare(
		readFileSync('workers/kofra-api/src/billing/journey-teardown-guard.sql', 'utf8')
	);
	const close = db.prepare("UPDATE api_workspaces SET state = 'closed' WHERE id = ?");
	const state = (ws) => db.prepare('SELECT state FROM api_workspaces WHERE id = ?').get(ws).state;
	const pattern = 'journey-_%@fixtures.kofra.invalid';
	const finish = (workspaces, now) => {
		db.exec('BEGIN');
		try {
			for (const [ws, token] of workspaces) guard.run(ws, pattern, token, now);
			for (const [ws] of workspaces) close.run(ws);
			for (const [ws, token] of workspaces)
				if (token !== null) for (const sql of deletes) db.prepare(sql).run(ws);
			db.exec('COMMIT');
		} catch (err) {
			db.exec('ROLLBACK');
			throw err;
		}
	};
	const tables = [
		'billing_meter_reports',
		'billing_usage_periods',
		'billing_storage_daily',
		'billing_lifecycle_jobs',
		'billing_customer_actions',
		'billing_checkout_consent',
		'billing_accounts'
	];
	const left = (ws) =>
		tables.reduce(
			(n, t) => n + db.prepare(`SELECT count(*) AS n FROM ${t} WHERE workspace_id = ?`).get(ws).n,
			0
		) +
		db
			.prepare(
				`SELECT count(*) AS n FROM billing_meter_delivery WHERE identifier IN
				 (SELECT identifier FROM billing_meter_reports WHERE workspace_id = ?)`
			)
			.get(ws).n;
	db.exec("UPDATE billing_accounts SET lease_token = 'lease', lease_until = 100");
	const billed = ['ws_one', 'lease'];
	const conflict = /CHECK constraint failed/;
	assert.throws(() => finish([['ws_one', 'other']], 50), conflict, 'another lease holder');
	assert.throws(() => finish([billed], 100), conflict, 'expired lease');
	assert.throws(() => finish([['ws_one', null]], 50), conflict, 'checkout created a billing row');
	assert.throws(() => finish([billed, ['ws_two', 'lease']], 50), conflict, 'a smoke member');
	assert.throws(
		() => finish([billed, ['ws_three', 'lease']], 50),
		conflict,
		'a missing member account'
	);
	assert.equal(state('ws_one'), 'active', 'a second workspace conflict keeps the first one open');
	assert.equal(state('ws_two'), 'active');
	assert.equal(state('ws_three'), 'active');
	assert.equal(left('ws_one'), 8, 'no billing changes before a successful final transaction');
	db.exec(`
		INSERT INTO api_workspaces (id, tenant_id, state, created_at) VALUES ('ws_empty', 'tenant_empty', 'active', 1);
		INSERT INTO api_members (workspace_id, user_id, role, status, created_at)
		VALUES ('ws_empty', 'usr_j', 'owner', 'active', 1);
	`);
	finish([billed, ['ws_empty', null]], 50);
	assert.equal(state('ws_one'), 'closed');
	assert.equal(state('ws_empty'), 'closed');
	assert.equal(left('ws_three'), 1, 'a member without an account keeps the records');
	assert.equal(left('ws_one'), 0, 'journey-only workspace: every record deleted');
	assert.equal(left('ws_two'), 8, 'a smoke member keeps the records');
	assert.equal(db.prepare('SELECT count(*) AS n FROM billing_meter_delivery').get().n, 1);
});

test('the 51st Founders purchase waits until an active subscription ends', () => {
	const db = database();
	const ids = Array.from({ length: 51 }, (_, i) => `ws_founder${i}`);
	const hold = db.prepare(
		readFileSync('workers/kofra-api/src/billing/reserve-checkout.sql', 'utf8')
	);
	const workspaces = db.prepare(
		"INSERT INTO api_workspaces (id, tenant_id, state, created_at) VALUES (?, ?, 'active', 1)"
	);
	const accounts = db.prepare(
		"INSERT INTO billing_accounts (workspace_id, lease_token, lease_until) VALUES (?, 'lease', 300)"
	);
	const reserve = (id, snapshot = '{"id":"vault-36m"}', founders = 1) =>
		hold.run(
			id,
			'lease',
			200,
			'vault-36m',
			'price_base',
			'price_overage',
			id,
			200,
			founders,
			50,
			null,
			founders ? 'vault' : null,
			snapshot
		).changes;
	for (const id of ids) {
		workspaces.run(id, id);
		accounts.run(id);
	}
	for (const id of ids.slice(0, 50)) assert.equal(reserve(id), 1);
	assert.equal(reserve(ids[0], '{"id":"requoted"}', 0), 0, 'a standing attempt keeps its quote');
	assert.equal(
		db.prepare('SELECT plan_snapshot FROM billing_accounts WHERE workspace_id = ?').get(ids[0])
			.plan_snapshot,
		'{"id":"vault-36m"}'
	);
	const active = db.prepare(
		readFileSync('workers/kofra-api/src/billing/founders-count.sql', 'utf8')
	);
	assert.equal(active.get('vault').active, 0);
	db.exec(
		"UPDATE billing_accounts SET founding_state = 2, status = 'active', subscription_id = 'sub_' || workspace_id WHERE founder_group = 'vault'"
	);
	assert.equal(active.get('vault').active, 50);
	assert.equal(reserve(ids[50]), 0);
	const setStatus = db.prepare('UPDATE billing_accounts SET status = ? WHERE workspace_id = ?');
	setStatus.run('incomplete_expired', ids[0]);
	assert.equal(active.get('vault').active, 49);
	assert.equal(reserve(ids[50]), 1);
	db.prepare(
		`UPDATE billing_accounts SET attempt_id = NULL, attempt_started_at = NULL,
		 founding_state = 0, founder_group = NULL WHERE workspace_id = ?`
	).run(ids[50]);
	setStatus.run('active', ids[0]);
	assert.equal(reserve(ids[50]), 0);
	setStatus.run('canceled', ids[0]);
	assert.equal(active.get('vault').active, 49);
	assert.equal(reserve(ids[50]), 1);
});

test('requires an approved catalog and accepts custom metered and fixed-term products', () => {
	assert.throws(() => approvedCatalog(undefined), /Invalid setting KOFRA_BILLING_CATALOG/);
	const catalog = {
		PRICE_EXTRA_PER_GB: 0.02,
		DOWNLOAD_MULTIPLE: 2,
		PLANS: [
			{
				id: 'archive',
				label: 'Archive',
				monthly_cents: 1200,
				minimum_monthly_cents: 200,
				terms: [{ months: 1 }]
			},
			{
				id: 'vault',
				label: 'Vault',
				monthly_cents: 1000,
				capacity_tb: 20,
				FOUNDERS_LIMIT: 50,
				FOUNDERS_DISCOUNT_PCT: 10,
				terms: [
					{ months: 12 },
					{ months: 24, TERM_DISCOUNT_PCT: 10 },
					{
						months: 36,
						TERM_DISCOUNT_PCT: 20,
						first_term: { FIRST_TERM_DISCOUNT_PCT: 25, coupon_id: 'coupon_fixture' }
					}
				]
			}
		]
	};
	assert.deepEqual(approvedCatalog(JSON.stringify(catalog)), catalog);
	const labeled = (label) => ({ ...catalog, PLANS: [{ ...catalog.PLANS[0], label }] });
	for (const label of ['', ' ', '\u0085', ' \u0085\u3000', '\ufeff']) {
		assert.throws(
			() => approvedCatalog(JSON.stringify(labeled(label))),
			/Invalid plan in/,
			JSON.stringify(label)
		);
	}
	for (const label of ['\u0085Archive', '\u0085\ufeff']) {
		assert.deepEqual(approvedCatalog(JSON.stringify(labeled(label))), labeled(label));
	}
	assert.throws(
		() =>
			approvedCatalog(
				JSON.stringify({
					...catalog,
					PLANS: [catalog.PLANS[0], catalog.PLANS[0]]
				})
			),
		/Duplicate plan/
	);
});

function reporterQuery(marker, end = '",') {
	const source = readFileSync('workers/kofra-api/src/billing/usage.rs', 'utf8');
	const open = source.indexOf('"', source.indexOf(marker));
	return source.slice(open + 1, source.indexOf(end, open));
}

function rustSql(file, needle) {
	const source = readFileSync(`workers/kofra-api/src/billing/${file}`, 'utf8');
	const at = source.indexOf(needle);
	assert.notEqual(at, -1, needle);
	return source.slice(source.lastIndexOf('"', at) + 1, source.indexOf('"', at));
}

test('a cycle reset never bills a day twice, whatever order its webhook arrives in', () => {
	const db = database();
	const bounds = db.prepare(reporterQuery('let bounds = db::one('));
	const pending = db.prepare(reporterQuery('let pending = db::run('));
	const day = 86400;
	const midnight = 20_000 * day;
	const start = midnight + 13 * 3600;
	const reset = midnight + 14 * day + 600;
	db.exec(
		`UPDATE billing_accounts SET subscription_id = 'sub_a', status = 'active' WHERE workspace_id = 'ws_one'`
	);
	const period = db.prepare(
		`INSERT INTO billing_usage_periods (workspace_id, start_at, end_at, customer_id, subscription_id, plan, plan_snapshot, download_meter_id)
		 VALUES ('ws_one', ?, ?, 'cus_fixture', 'sub_a', 'payg', '{}', 'mtr')`
	);
	period.run(start, start + 31 * day);
	assert.deepEqual(
		{ ...bounds.get('ws_one', 'sub_a', start) },
		{ first: 1, next: null, billed: null }
	);
	db.prepare(
		`INSERT INTO billing_meter_reports VALUES ('kofra-a', 'ws_one', ?, 'download', 'e', 1, ?, 'cus_fixture')`
	).run(start, midnight + 31 * day);
	db.prepare(`UPDATE billing_usage_periods SET next_check_at = ? WHERE start_at = ?`).run(
		midnight + 31 * day,
		start
	);
	period.run(reset, reset + 31 * day);
	assert.deepEqual(
		{ ...bounds.get('ws_one', 'sub_a', reset) },
		{ first: 0, next: null, billed: midnight + 31 * day }
	);
	db.prepare(`UPDATE billing_meter_reports SET event_at = ? WHERE identifier = 'kofra-a'`).run(
		midnight + 14 * day
	);
	const now = midnight + 20 * day;
	const [row] = pending.all(0, 0, now);
	assert.equal(row.dated_end, reset);
	assert.equal(row.current_end, reset + 31 * day);
	assert.equal(row.live, 1);
	db.exec(`UPDATE billing_accounts SET subscription_id = 'sub_b' WHERE workspace_id = 'ws_one'`);
	assert.equal(pending.all(0, 0, now)[0].live, 0);
	const guard = reporterQuery('const CAN_ENQUEUE', '";');
	const insert = db.prepare(
		`INSERT INTO billing_meter_reports
		   (identifier, workspace_id, start_at, meter, event_name, quantity, event_at, customer_id)
		 SELECT ?1, ?2, ?3, 'download', 'e', 1, ?4, 'cus_fixture' WHERE ${guard}`
	);
	const params = (from, to) => ({
		1: `kofra-${from}`,
		2: 'ws_one',
		3: reset,
		4: now,
		9: from,
		10: to
	});
	assert.equal(insert.run(params(midnight + 14 * day, midnight + 45 * day)).changes, 0);
	assert.equal(insert.run(params(midnight + 31 * day, midnight + 45 * day)).changes, 1);
	const schedule = db.prepare(
		reporterQuery('"UPDATE billing_usage_periods SET next_check_at = ?3')
	);
	assert.equal(schedule.run('ws_one', reset, -1).changes, 0);
	const watermark = db.prepare(
		rustSql('usage.rs', 'UPDATE billing_usage_periods SET next_check_at = ?1').replace(
			'{CAN_ENQUEUE}',
			guard
		)
	);
	const mark = (period, from, to) =>
		watermark.run({ 1: to, 2: 'ws_one', 3: period, 9: from, 10: to }).changes;
	assert.equal(mark(reset, midnight + 14 * day, midnight + 45 * day), 0, 'days already billed');
	assert.equal(mark(start, midnight, midnight + 31 * day), 0, 'a period that has its report');
	const later = midnight + 46 * day + 3600;
	period.run(later, later + 31 * day);
	assert.equal(mark(later, midnight + 45 * day, midnight + 75 * day), 1);
});

test('meter retries preserve the timestamp used by the acknowledged attempt', () => {
	const db = database();
	db.exec(`
		INSERT INTO billing_usage_periods
		  (workspace_id, start_at, end_at, customer_id, subscription_id, plan, plan_snapshot, download_meter_id)
		VALUES ('ws_one', 100, 200, 'cus_fixture', 'sub_fixture', 'payg', '{}', 'mtr_fixture');
		INSERT INTO billing_meter_reports
		VALUES ('kofra-download', 'ws_one', 100, 'download', 'e', 1, 150, 'cus_fixture'),
		       ('kofra-storage', 'ws_one', 100, 'storage', 'e', 1, 151, 'cus_fixture');
		INSERT INTO billing_meter_delivery
		VALUES ('kofra-download', 155, 201, NULL),
		       ('kofra-storage', 155, 201, NULL);
	`);
	const redate = db.prepare(reporterQuery('"UPDATE billing_meter_reports SET event_at = ?2'));
	const accept = db.prepare(reporterQuery('"UPDATE billing_meter_delivery SET accepted_at = ?2'));
	const read = db.prepare(
		`SELECT event_at, accepted_at FROM billing_meter_reports
		 JOIN billing_meter_delivery USING (identifier) WHERE identifier = ?`
	);

	assert.equal(redate.run('kofra-download', 202, 150).changes, 1);
	assert.equal(redate.run('kofra-download', 203, 150).changes, 0, 'stale rollover loses');
	assert.equal(
		accept.run('kofra-download', 204, 150).changes,
		0,
		'stale response stays unconfirmed'
	);
	assert.deepEqual({ ...read.get('kofra-download') }, { event_at: 202, accepted_at: null });
	assert.equal(accept.run('kofra-download', 205, 202).changes, 1);
	assert.equal(accept.run('kofra-download', 206, 202).changes, 0, 'keep the first acknowledgment');
	assert.deepEqual({ ...read.get('kofra-download') }, { event_at: 202, accepted_at: 205 });

	assert.equal(accept.run('kofra-storage', 199, 151).changes, 1);
	assert.equal(redate.run('kofra-storage', 202, 151).changes, 0, 'acknowledgment wins first');
	assert.deepEqual({ ...read.get('kofra-storage') }, { event_at: 151, accepted_at: 199 });
});

test('a retired window cannot be retried or reported by a stale cron run', () => {
	const db = database();
	const due = db.prepare(reporterQuery('"SELECT w.tenant_id, p.*'));
	const schedule = db.prepare(
		reporterQuery('"UPDATE billing_usage_periods SET next_check_at = ?3')
	);
	const day = 86400;
	const midnight = 20_000 * day;
	const start = midnight - day + 3600;
	const end = start + 3600;
	db.prepare(
		`INSERT INTO billing_usage_periods
		 (workspace_id, start_at, end_at, customer_id, subscription_id, plan, plan_snapshot, download_meter_id)
		 VALUES ('ws_one', ?, ?, 'cus_fixture', 'sub_a', 'payg', '{}', 'mtr')`
	).run(start, end);

	assert.equal(due.all(midnight, midnight - 34 * day, midnight + day).length, 1);
	assert.equal(schedule.run('ws_one', start, -1).changes, 1);
	assert.equal(schedule.run('ws_one', start, midnight + 3600).changes, 0);
	assert.equal(due.all(midnight + day, midnight - 33 * day, midnight + 2 * day).length, 0);
	const guard = db.prepare(`SELECT 1 WHERE ${reporterQuery('const CAN_ENQUEUE', '";')}`);
	assert.equal(guard.get({ 2: 'ws_one', 3: start, 9: midnight - day, 10: midnight }), undefined);
});

test('a subscription without its next billing period is reported until the gap ages out', () => {
	const db = database();
	const sql = readFileSync('workers/kofra-api/src/billing/missing-period.sql', 'utf8');
	const day = 86400;
	const start = 20_000 * day + 3600;
	const end = start + 30 * day;
	const missing = (now) =>
		db
			.prepare(sql)
			.all(now - 34 * day, now - 2 * day)
			.map((row) => ({ ...row }));
	const gap = [{ workspace_id: 'ws_one', end_at: end }];
	const account = db.prepare(
		`UPDATE billing_accounts SET subscription_id = ?, status = ? WHERE workspace_id = 'ws_one'`
	);
	const period = db.prepare(
		`INSERT INTO billing_usage_periods (workspace_id, start_at, end_at, customer_id, subscription_id, plan, plan_snapshot, download_meter_id)
		 VALUES ('ws_one', ?, ?, 'cus_fixture', 'sub_a', 'payg', '{}', 'mtr')`
	);
	const recorded = (from, to) => {
		db.exec('SAVEPOINT gap');
		period.run(from, to);
		const rows = missing(end + 2 * day);
		db.exec('ROLLBACK TO gap');
		return rows;
	};
	account.run('sub_a', 'active');
	period.run(start, end);

	assert.deepEqual(missing(end + 2 * day - 1), [], 'Stripe can still retry');
	assert.deepEqual(missing(end + 2 * day), gap);
	assert.deepEqual(missing(end + 34 * day - 1), gap);
	assert.deepEqual(missing(end + 34 * day), []);
	assert.deepEqual(recorded(end, end + 31 * day), [], 'renewed');
	assert.deepEqual(recorded(end - day, end + 30 * day), [], 'reset before the renewal');
	assert.deepEqual(recorded(end + 31 * day, end + 61 * day), gap, 'only a later renewal arrived');
	for (const [subscription, status, found] of [
		['sub_a', 'past_due', gap],
		['sub_a', 'suspended', gap],
		['sub_a', 'canceled', []],
		['sub_a', 'incomplete_expired', []],
		['sub_b', 'active', []]
	]) {
		account.run(subscription, status);
		assert.deepEqual(missing(end + 2 * day), found, `${subscription} ${status}`);
	}
	const plan = db.prepare(`EXPLAIN QUERY PLAN ${sql}`).all(0, 1);
	assert.ok(plan.some(({ detail }) => detail.includes('billing_usage_periods_close (end_at>')));
	assert.ok(!plan.some(({ detail }) => detail.startsWith('SCAN')));
});

test('a duplicate meter event leaves the queue without confirming delivery', () => {
	const db = database();
	const pending = db.prepare(reporterQuery('let pending = db::run('));
	const retire = db.prepare(reporterQuery('let retired = db::run('));
	const acknowledge = db.prepare(reporterQuery('"UPDATE billing_meter_delivery SET accepted_at'));
	const now = 2_000_000;
	const cutoff = now - 23 * 3600;
	db.exec(`
		INSERT INTO billing_usage_periods
		  (workspace_id, start_at, end_at, customer_id, subscription_id, plan, plan_snapshot, download_meter_id)
		VALUES
		  ('ws_one', ${now - 3600}, ${now + 3600}, 'cus_fixture', 'sub_a', 'payg', '{}', 'mtr'),
		  ('ws_one', ${now - 7200}, ${now + 3600}, 'cus_fixture', 'sub_a', 'payg', '{}', 'mtr');
		INSERT INTO billing_meter_reports VALUES
		  ('kofra-download', 'ws_one', ${now - 3600}, 'download', 'e', 10, ${now}, 'cus_fixture'),
		  ('kofra-storage', 'ws_one', ${now - 3600}, 'storage', 'e', 10, ${now}, 'cus_fixture'),
		  ('kofra-unseen', 'ws_one', ${now - 7200}, 'download', 'e', 10, ${now}, 'cus_fixture');
		INSERT INTO billing_meter_delivery VALUES
		  ('kofra-download', ${now - 100}, ${now}, NULL),
		  ('kofra-storage', ${now - 100}, ${now}, NULL);
	`);
	const delivery = db.prepare(
		'SELECT first_attempt_at, last_attempt_at, accepted_at FROM billing_meter_delivery WHERE identifier = ?'
	);
	assert.equal(pending.all(0, cutoff, now).length, 3);
	assert.equal(retire.run('kofra-unseen', cutoff).changes, 1);
	assert.deepEqual(
		{ ...delivery.get('kofra-unseen') },
		{ first_attempt_at: cutoff, last_attempt_at: cutoff, accepted_at: null }
	);
	assert.equal(pending.all(0, cutoff, now).length, 2);
	assert.equal(retire.run('kofra-download', cutoff).changes, 1);
	assert.deepEqual(
		pending.all(0, cutoff, now).map(({ identifier }) => identifier),
		['kofra-storage']
	);
	assert.equal(pending.all(0, cutoff + 60, now + 60).length, 1);
	assert.deepEqual(
		{ ...delivery.get('kofra-download') },
		{ first_attempt_at: cutoff, last_attempt_at: now, accepted_at: null }
	);
	assert.equal(acknowledge.run('kofra-download', now + 1, now).changes, 1);
	assert.equal(acknowledge.run('kofra-storage', now + 1, now).changes, 1);
	assert.equal(retire.run('kofra-storage', cutoff).changes, 0);
	assert.equal(delivery.get('kofra-download').accepted_at, now + 1);
	assert.equal(delivery.get('kofra-storage').accepted_at, now + 1);
	assert.equal(pending.all(0, cutoff, now).length, 0);
});

test('usage is sent while Stripe still meters the subscription, with or without a card', () => {
	const db = database();
	const pending = db.prepare(reporterQuery('let pending = db::run('));
	db.exec(`
		INSERT INTO billing_usage_periods
		  (workspace_id, start_at, end_at, customer_id, subscription_id, plan, plan_snapshot, download_meter_id)
		VALUES ('ws_one', 100, 200, 'cus_fixture', 'sub_a', 'payg', '{}', 'mtr');
		INSERT INTO billing_meter_reports VALUES
		  ('kofra-download', 'ws_one', 100, 'download', 'e', 10, 150, 'cus_fixture');
	`);
	const account = db.prepare(
		"UPDATE billing_accounts SET status = ?, subscription_id = ? WHERE workspace_id = 'ws_one'"
	);
	const statuses = [
		['active', 1],
		['past_due', 1],
		['card_missing', 1],
		['source_unverified', 1],
		['checkout_pending', 0],
		['unpaid', 0],
		['suspended', 0],
		['canceled', 0],
		['incomplete_expired', 0]
	];
	for (const [status, live] of statuses)
		for (const [subscription, expected] of [
			['sub_a', live],
			['sub_other', 0]
		]) {
			assert.equal(account.run(status, subscription).changes, 1);
			const [report] = pending.all(0, 0, 160);
			assert.equal(report.live, expected, `${status} ${subscription}`);
		}
});

test('retrying a failed payment notice enqueue uses the stored timestamp without duplicates', () => {
	const db = database();
	const queue = db.prepare(
		readFileSync('workers/kofra-api/src/billing/queue-payment-failure.sql', 'utf8')
	);
	const failedAt = 1_795_000_000;
	db.prepare(
		`UPDATE billing_accounts
		 SET lease_token = 'lease_1', lease_until = ?, subscription_id = 'sub_a',
		     status = 'past_due', payment_failed_at = ?
		 WHERE workspace_id = 'ws_one'`
	).run(failedAt + 3600, failedAt);
	// First retry after payment_failed_at was saved queues one notice at the original timestamp.
	assert.equal(
		queue.run('ws_one', 'lease_1', failedAt + 600, 'sub_a', failedAt, 'Payment failed').changes,
		1
	);
	// Re-running with the stored timestamp while still queued inserts zero duplicates.
	assert.equal(
		queue.run('ws_one', 'lease_1', failedAt + 900, 'sub_a', failedAt, 'Payment failed').changes,
		0
	);
	// Once delivered (notified_at set), retrying still inserts zero duplicates and keeps payment_failed_at.
	db.prepare(
		`UPDATE billing_lifecycle_jobs SET notified_at = ? WHERE workspace_id = 'ws_one' AND kind = 'payment_failed'`
	).run(failedAt + 1200);
	assert.equal(
		queue.run('ws_one', 'lease_1', failedAt + 1500, 'sub_a', failedAt, 'Payment failed').changes,
		0
	);
	assert.equal(
		db
			.prepare(`SELECT count(*) AS n FROM billing_lifecycle_jobs WHERE kind = 'payment_failed'`)
			.get().n,
		1
	);
	assert.equal(
		db.prepare(`SELECT payment_failed_at FROM billing_accounts WHERE workspace_id = 'ws_one'`).get()
			.payment_failed_at,
		failedAt
	);
});

test('self-test mutation matcher requires the expected test to fail and rejects unrelated errors', () => {
	const cargo = { cmd: 'cargo' };
	const node = { cmd: 'node' };
	assert.equal(
		matchFailure(
			cargo,
			{
				passed: false,
				text: [
					'test billing::catalog::tests::corrupted_zero_cent_plan_snapshot_is_refused ... ok',
					'test billing::other ... FAILED',
					'failures:',
					'---- billing::other stdout ----',
					'Error: ENOENT',
					'failures:',
					'test result: FAILED. 1 passed; 1 failed; 0 ignored'
				].join('\n')
			},
			'corrupted_zero_cent_plan_snapshot_is_refused'
		),
		null
	);
	assert.equal(
		matchFailure(
			cargo,
			{
				passed: false,
				text: 'error: could not compile `kofra-api-worker`\ncorrupted_zero_cent_plan_snapshot_is_refused'
			},
			'corrupted_zero_cent_plan_snapshot_is_refused'
		),
		null
	);
	assert.ok(
		matchFailure(
			cargo,
			{
				passed: false,
				text: [
					'test billing::catalog::tests::corrupted_zero_cent_plan_snapshot_is_refused ... FAILED',
					'test result: FAILED. 0 passed; 1 failed; 0 ignored'
				].join('\n')
			},
			'corrupted_zero_cent_plan_snapshot_is_refused'
		)
	);
	assert.equal(
		matchFailure(
			node,
			{
				passed: false,
				text: [
					'✔ a shortened cycle-reset period (3ms)',
					'✖ unrelated test (1ms)',
					'ℹ tests 2',
					'ℹ pass 1',
					'ℹ fail 1',
					'✖ failing tests:',
					'✖ unrelated test (1ms)',
					'  Error: ENOENT'
				].join('\n')
			},
			'shortened cycle-reset period'
		),
		null
	);
	assert.equal(
		matchFailure(
			node,
			{ passed: false, text: 'Error: ENOENT: no such file shortened cycle-reset period' },
			'shortened cycle-reset period'
		),
		null
	);
	assert.ok(
		matchFailure(
			node,
			{
				passed: false,
				text: ['✖ a shortened cycle-reset period (3ms)', 'ℹ tests 1', 'ℹ pass 0', 'ℹ fail 1'].join(
					'\n'
				)
			},
			'shortened cycle-reset period'
		)
	);
});

test('eight attempted failing reports yield to an unattempted ninth report and expire after 23h', () => {
	const db = database();
	const pending = db.prepare(reporterQuery('let pending = db::run('));
	const attempt = db.prepare(rustSql('usage.rs', 'RETURNING first_attempt_at, accepted_at'));
	const acknowledge = db.prepare(reporterQuery('"UPDATE billing_meter_delivery SET accepted_at'));
	const day = 86400;
	const t0 = 2_000_000;
	const start = t0 - 5 * day;
	const end = t0 + 25 * day;
	for (let i = 0; i <= 8; i++) {
		const ws = `ws_q${i}`;
		const sub = `sub_q${i}`;
		const cus = `cus_q${i}`;
		db.prepare(
			`INSERT INTO api_workspaces (id, tenant_id, state, created_at) VALUES (?, ?, 'active', 1)`
		).run(ws, ws);
		db.prepare(
			`INSERT INTO billing_accounts (workspace_id, customer_id, subscription_id, status) VALUES (?, ?, ?, 'active')`
		).run(ws, cus, sub);
		db.prepare(
			`INSERT INTO billing_usage_periods
			  (workspace_id, start_at, end_at, customer_id, subscription_id, plan, plan_snapshot, download_meter_id)
			 VALUES (?, ?, ?, ?, ?, 'payg', '{}', 'mtr')`
		).run(ws, start, end, cus, sub);
		db.prepare(
			`INSERT INTO billing_meter_reports VALUES (?, ?, ?, 'download', 'dl', 1000, ?, ?)`
		).run(i === 8 ? 'rep-good' : `rep-bad${i}`, ws, start, t0 - day + i, cus);
	}
	const run1 = pending.all(t0 - 34 * day, t0 - 23 * 3600, t0);
	assert.equal(run1.length, 8);
	assert.ok(!run1.some((row) => row.identifier === 'rep-good'));
	for (const row of run1) {
		const d = attempt.get(row.identifier, t0);
		assert.equal(d.first_attempt_at, t0);
		assert.equal(d.accepted_at, null);
	}
	const t1 = t0 + 3600;
	const run2 = pending.all(t1 - 34 * day, t1 - 23 * 3600, t1);
	assert.equal(run2[0].identifier, 'rep-good');
	attempt.get('rep-good', t1);
	assert.equal(acknowledge.run('rep-good', t1, t0 - day + 8).changes, 1);
	const t23 = t0 + 23 * 3600;
	assert.equal(pending.all(t23 - 34 * day, t23 - 23 * 3600, t23).length, 0);
});

test('checkout consent SQL writes only when the checkout reservation and lease match', () => {
	const db = database();
	const reserve = db.prepare(
		readFileSync('workers/kofra-api/src/billing/reserve-checkout.sql', 'utf8')
	);
	const consent = db.prepare(rustSql('db.rs', 'INSERT INTO billing_checkout_consent'));
	db.exec(
		"UPDATE billing_accounts SET lease_token = 'lease_a', lease_until = 500 WHERE workspace_id = 'ws_one'"
	);
	const attempt = (leaseToken, attemptId, now) => {
		const reserved = reserve.run(
			'ws_one',
			leaseToken,
			now,
			'vault-12m',
			'price_base',
			'price_over',
			attemptId,
			now,
			0,
			50,
			null,
			null,
			'{"id":"vault-12m"}'
		).changes;
		const consented = consent.run(
			'ws_one',
			attemptId,
			'usr_one',
			'vault-12m',
			'rev_1',
			1,
			'US',
			'{"revision":"rev_1"}',
			now,
			leaseToken
		).changes;
		return { reserved, consented };
	};
	assert.deepEqual(attempt('lease_wrong', 'att_wrong', 200), { reserved: 0, consented: 0 });
	assert.deepEqual(attempt('lease_a', 'att_ok', 200), { reserved: 1, consented: 1 });
	assert.deepEqual(attempt('lease_a', 'att_second', 201), { reserved: 0, consented: 0 });
	const rows = db
		.prepare('SELECT attempt_id FROM billing_checkout_consent ORDER BY attempt_id')
		.all()
		.map((r) => r.attempt_id);
	assert.deepEqual(rows, ['att_ok']);
});

test('a shortened cycle-reset period is due at its effective close and out-of-order period 2 is not first', () => {
	const db = database();
	const due = db.prepare(reporterQuery('"SELECT w.tenant_id, p.*'));
	const bounds = db.prepare(reporterQuery('let bounds = db::one('));
	const day = 86400;
	const midnight = 20_000 * day;
	const start1 = midnight + 13 * 3600;
	const reset = midnight + 14 * day + 600;
	db.prepare(
		`UPDATE billing_accounts SET subscription_id = 'sub_a', status = 'active', contract_started_at = ? WHERE workspace_id = 'ws_one'`
	).run(start1);
	const period = db.prepare(
		`INSERT INTO billing_usage_periods (workspace_id, start_at, end_at, customer_id, subscription_id, plan, plan_snapshot, download_meter_id)
		 VALUES ('ws_one', ?, ?, 'cus_fixture', 'sub_a', 'payg', '{}', 'mtr')`
	);
	period.run(reset, reset + 31 * day);
	assert.equal(
		bounds.get('ws_one', 'sub_a', reset).first,
		0,
		'period 2 recorded before period 1 must not be treated as the first period'
	);
	period.run(start1, start1 + 31 * day);
	const day14 = midnight + 14 * day + 1200;
	const ready = due.all(day14, day14 - 34 * day, midnight + 15 * day);
	assert.deepEqual(
		ready.map((row) => row.start_at),
		[start1],
		'shortened period 1 is selected at day 14 instead of waiting until day 31'
	);
});

function endedReservationReleasesSeat(status) {
	const db = database();
	const hold = db.prepare(
		readFileSync('workers/kofra-api/src/billing/reserve-checkout.sql', 'utf8')
	);
	db.exec(`
		INSERT INTO api_workspaces (id, tenant_id, state, created_at) VALUES ('ws_f1', 't_f1', 'active', 1), ('ws_f2', 't_f2', 'active', 1);
		INSERT INTO billing_accounts (workspace_id, lease_token, lease_until) VALUES ('ws_f1', 'l1', 300), ('ws_f2', 'l2', 300);
	`);
	assert.equal(
		hold.run(
			'ws_f1',
			'l1',
			200,
			'vault-12m',
			'price_base',
			'price_overage',
			'att_1',
			200,
			1,
			1,
			null,
			'vault',
			'{"id":"vault-12m"}'
		).changes,
		1
	);
	assert.equal(
		hold.run(
			'ws_f2',
			'l2',
			200,
			'vault-12m',
			'price_base',
			'price_overage',
			'att_2',
			200,
			1,
			1,
			null,
			'vault',
			'{"id":"vault-12m"}'
		).changes,
		0
	);
	const setClause = rustSql('webhook.rs', 'founding_state = CASE WHEN founding_state = 1');
	const apply = db.prepare(
		`UPDATE billing_accounts SET ${setClause} WHERE workspace_id = ?1 AND lease_token = ?2 AND lease_until > ?3`
	);
	assert.equal(
		apply.run('ws_f1', 'l1', 200, status, 0, null, 200, null, null, 1_826_618_400).changes,
		1
	);
	assert.deepEqual(
		{
			...db
				.prepare(
					'SELECT founding_state, founder_group, status, cancellation_scheduled_at FROM billing_accounts WHERE workspace_id = ?'
				)
				.get('ws_f1')
		},
		{
			founding_state: 0,
			founder_group: null,
			status,
			cancellation_scheduled_at: 1_826_618_400
		}
	);
	assert.equal(
		hold.run(
			'ws_f2',
			'l2',
			200,
			'vault-12m',
			'price_base',
			'price_overage',
			'att_2',
			200,
			1,
			1,
			null,
			'vault',
			'{"id":"vault-12m"}'
		).changes,
		1,
		'released seat is immediately available for the next buyer'
	);
}

test('unpaid canceled founders reservation releases its seat and satisfies schema checks', () =>
	endedReservationReleasesSeat('canceled'));

test('expired founders reservation releases its seat and satisfies schema checks', () =>
	endedReservationReleasesSeat('incomplete_expired'));

// Rules of the `verify-usage-totals` catalog that are false today. Each test
// states the rule and passes only while it fails, so a fix turns the test red:
// replace `broken` with `test` then, and mark the rule proven. `message` is the
// failure of the rule itself, so a broken setup cannot pass for it.
function broken(name, message, rule) {
	test(`false today: ${name}`, () =>
		assert.throws(
			rule,
			(error) => error instanceof assert.AssertionError && error.message.startsWith(message)
		));
}

const hoursOf = (day) => Array.from({ length: 24 }, (_, hour) => day + hour * 3600);

broken(
	'B20a (#234) every billed workspace is sampled each day, however many there are',
	'384 of 400 sampled',
	() => {
		const db = database();
		const day = 20_000 * 86400;
		const count = 400;
		for (let i = 0; i < count; i++)
			db.exec(`
			INSERT INTO api_workspaces (id, tenant_id, state, created_at) VALUES ('ws_n${i}', 't_n${i}', 'active', 1);
			INSERT INTO billing_accounts (workspace_id) VALUES ('ws_n${i}');
		`);
		const due = db.prepare(rustSql('usage.rs', 'SELECT a.workspace_id, w.tenant_id FROM'));
		const next = db.prepare(rustSql('usage.rs', 'SET next_sample_at = max(next_sample_at, ?2)'));
		const sampled = new Set();
		for (const time of hoursOf(day))
			for (const row of due.all(time)) {
				sampled.add(row.workspace_id);
				next.run(row.workspace_id, day + 86400);
			}
		assert.ok(sampled.size >= count, `${sampled.size} of ${count} sampled`);
	}
);

broken(
	'B20b (#234) every period that closes on one day is reported that day',
	'192 of 200 reported',
	() => {
		const db = database();
		const day = 20_000 * 86400;
		const count = 200;
		const period = db.prepare(
			`INSERT INTO billing_usage_periods (workspace_id, start_at, end_at, customer_id, subscription_id, plan, plan_snapshot, download_meter_id)
		 VALUES (?, ?, ?, 'cus_fixture', 'sub_a', 'payg', '{}', 'mtr')`
		);
		for (let i = 0; i < count; i++) {
			db.exec(`
			INSERT INTO api_workspaces (id, tenant_id, state, created_at) VALUES ('ws_n${i}', 't_n${i}', 'active', 1);
			INSERT INTO billing_accounts (workspace_id) VALUES ('ws_n${i}');
		`);
			period.run(`ws_n${i}`, day - 30 * 86400, day);
		}
		const due = db.prepare(reporterQuery('"SELECT w.tenant_id, p.*'));
		const report = db.prepare(
			`INSERT INTO billing_meter_reports VALUES ('kofra-' || ?1, ?1, ?2, 'download', 'e', 1, ?3, 'cus_fixture')`
		);
		let reported = 0;
		for (const time of hoursOf(day))
			for (const row of due.all(time, time - 34 * 86400, day + 86400))
				reported += report.run(row.workspace_id, row.start_at, time).changes;
		assert.ok(reported >= count, `${reported} of ${count} reported`);
	}
);

broken(
	'P6a (#234) the daily storage cost sample covers every active workspace',
	'960 of 1000 sampled',
	() => {
		const source = readFileSync('workers/kofra-api/src/cost_samples.rs', 'utf8');
		const pageSize = Number(source.match(/const PAGE_SIZE: usize = (\d+);/)[1]);
		const hours = Number(source.match(/const SAMPLE_WINDOW_MS: u64 = (\d+) \* 3_600_000;/)[1]);
		const cron = readFileSync('workers/kofra-api/wrangler.toml', 'utf8');
		assert.match(cron, /crons = \["\* \* \* \* \*"\]/, 'one run a minute');
		const db = database();
		const count = 1000;
		for (let i = 0; i < count; i++)
			db.exec(
				`INSERT INTO api_workspaces (id, tenant_id, state, created_at) VALUES ('ws_n${i}', 't_n${i}', 'active', 1)`
			);
		db.exec("UPDATE api_workspaces SET state = 'closed' WHERE id NOT LIKE 'ws_n%'");
		const page = db.prepare(rustSql('../cost_samples.rs', 'SELECT id, tenant_id, created_at'));
		let sampled = 0;
		let last = { id: '', created_at: 0 };
		for (let run = 0; run < hours * 60; run++) {
			const rows = page.all(last.created_at, last.id, 86400, pageSize + 1).slice(0, pageSize);
			sampled += rows.length;
			last = rows.at(-1) ?? last;
		}
		assert.ok(sampled >= count, `${sampled} of ${count} sampled`);
	}
);

broken(
	'B22a (#234) something carries out the cancellations and withdrawals customers ask for',
	'only the `pending` flag reads the queue',
	() => {
		const folder = 'workers/kofra-api/src/billing';
		const readers = readdirSync(folder)
			.filter((file) => /\.(rs|sql)$/.test(file))
			.filter((file) =>
				/SELECT(?:(?!DELETE)[^;"])*FROM billing_customer_actions/.test(
					readFileSync(`${folder}/${file}`, 'utf8')
				)
			);
		assert.ok(
			readers.includes('actions.rs'),
			'the check no longer finds the read behind `pending`'
		);
		assert.ok(readers.length > 1, 'only the `pending` flag reads the queue');
	}
);

broken(
	'B22b (#234) a lifecycle job that is due gets picked up',
	'0 of 4 due jobs picked up',
	() => {
		const db = database();
		const job = db.prepare(
			`INSERT INTO billing_lifecycle_jobs (workspace_id, subscription_id, kind, due_at) VALUES ('ws_one', 'sub_a', ?, 100)`
		);
		const kinds = ['read_only', 'end_subscription', 'deletion_warning', 'delete_data'];
		for (const kind of kinds) job.run(kind);
		const due = db.prepare(rustSql('notices.rs', 'SELECT workspace_id, subscription_id, kind'));
		const picked = due.all(10_000, 10_000).length;
		assert.ok(picked === kinds.length, `${picked} of ${kinds.length} due jobs picked up`);
	}
);

broken(
	'B22c (#68) a prepaid period can be reconciled with Stripe',
	'the period is not found',
	() => {
		const db = database();
		db.exec(
			`INSERT INTO billing_usage_periods (workspace_id, start_at, end_at, customer_id, subscription_id, plan, plan_snapshot, download_meter_id)
		 VALUES ('ws_one', 100, 200, 'cus_fixture', 'sub_a', 'vault-12m', '{}', 'mtr')`
		);
		const period = db.prepare(rustSql('reconcile.rs', 'SELECT p.customer_id, p.download_meter_id'));
		assert.equal(period.all('ws_one', 100, 32 * 86400).length, 1, 'the period is not found');
	}
);

broken(
	'A16a (#234) a customer can subscribe again after a subscription ended',
	'the ended subscription blocks a new checkout',
	() => {
		const db = database();
		db.exec(
			`UPDATE billing_accounts SET lease_token = 'l', lease_until = 300, subscription_id = 'sub_a', status = 'active' WHERE workspace_id = 'ws_one'`
		);
		const status = rustSql('webhook.rs', 'founding_state = CASE WHEN founding_state = 1');
		const ended = db.prepare(
			`UPDATE billing_accounts SET ${status} WHERE workspace_id = ?1 AND lease_token = ?2 AND lease_until > ?3`
		);
		assert.equal(ended.run('ws_one', 'l', 200, 'canceled', 1, null, 200, 200, 1, null).changes, 1);
		const reserve = db.prepare(
			readFileSync('workers/kofra-api/src/billing/reserve-checkout.sql', 'utf8')
		);
		const again = [
			'vault-12m',
			'price_base',
			'price_overage',
			'att_2',
			200,
			0,
			1,
			null,
			null,
			'{}'
		];
		const reserved = reserve.run('ws_one', 'l', 200, ...again).changes;
		assert.equal(reserved, 1, 'the ended subscription blocks a new checkout');
	}
);

broken(
	'A16d (#234) a period whose end Stripe moved is recorded again',
	'the moved end is refused',
	() => {
		const db = database();
		db.exec(
			`UPDATE billing_accounts SET lease_token = 'l', lease_until = 300 WHERE workspace_id = 'ws_one'`
		);
		const record = db.prepare(rustSql('db.rs', 'INSERT INTO billing_usage_periods'));
		const save = (end) =>
			record.run('ws_one', 'l', 200, 100, end, 'cus_fixture', 'sub_a', 'payg', 'mtr', null, '{}')
				.changes;
		assert.equal(save(1000), 1);
		assert.equal(save(900), 1, 'the moved end is refused');
	}
);
