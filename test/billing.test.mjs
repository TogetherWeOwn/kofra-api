import { test } from 'node:test';
import assert from 'node:assert/strict';
import { mkdtempSync, readFileSync, readdirSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { DatabaseSync } from 'node:sqlite';
import {
	approvedCatalog,
	billingConfig,
	billingMigrations,
	legalConfig,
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

test('billing release configuration is default off and disallows a production switch', () => {
	assert.deepEqual(billingConfig('production', {}), {
		enabled: false,
		api: {
			BILLING_ENABLED: 'false',
			BILLING_METER_EVENTS_ENABLED: 'false',
			BILLING_DATA_DELETE_ENABLED: 'true'
		},
		console: { BILLING_ENABLED: 'false' },
		secrets: {}
	});
	assert.throws(
		() => billingConfig('production', { BILLING_ENABLED: 'true', ...legal }),
		/restricted to staging/
	);
	assert.throws(
		() => billingConfig('staging', { BILLING_METER_EVENTS_ENABLED: 'true' }),
		/require billing/
	);
	assert.throws(() => billingConfig('staging', { BILLING_ENABLED: 'true' }), /SELLER_LEGAL_NAME/);
	assert.equal(billingMigrations('migrations', false), 'migrations');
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
			billingConfig('staging', {
				...legal,
				BILLING_ENABLED: 'true',
				STORAGE_SERVICE: 'fixture',
				BILLING_METER_EVENTS_ENABLED: 'true'
			}),
		/invoice hold/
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

	const table = db.prepare("SELECT name FROM sqlite_schema WHERE name = 'billing_accounts'");
	assert.equal(table.get(), undefined);
	db.exec(readFileSync('migrations/pending/0006_billing.sql', 'utf8'));
	assert.equal(table.get().name, 'billing_accounts');

	db.exec(`
		INSERT INTO api_workspaces (id, tenant_id, state, created_at)
		VALUES ('ws_one', 'tenant_one', 'active', 1), ('ws_two', 'tenant_two', 'active', 1);
		INSERT INTO billing_accounts (workspace_id, customer_id)
		VALUES ('ws_one', 'cus_fixture');
	`);
	return db;
}

test('pending billing schema applies after the release schema and isolates billing records', () => {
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

test('a paid workspace is marked with its first upload once', () => {
	const db = database();
	db.exec(readFileSync('migrations/pending/0010_funnel_first_put.sql', 'utf8'));
	// The statement in src/billing/mod.rs (`first_put`).
	const mark = db.prepare(`UPDATE billing_accounts SET first_put_at = ?2
		WHERE workspace_id = ?1 AND first_put_at IS NULL AND subscription_id IS NOT NULL`);
	assert.equal(mark.run('ws_one', 10).changes, 0, 'not paid: nothing to count');
	db.exec(
		"UPDATE billing_accounts SET subscription_id = 'sub_fixture' WHERE workspace_id = 'ws_one'"
	);
	assert.equal(mark.run('ws_one', 11).changes, 1);
	assert.equal(mark.run('ws_one', 12).changes, 0, 'counted once');
	const row = db.prepare("SELECT first_put_at FROM billing_accounts WHERE workspace_id = 'ws_one'");
	assert.equal(row.get().first_put_at, 11);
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
	const reserve = (id) =>
		hold.run(
			id,
			'lease',
			200,
			'vault-36m',
			'price_base',
			'price_overage',
			id,
			200,
			1,
			50,
			null,
			'vault',
			'{"id":"vault-36m"}'
		).changes;
	for (const id of ids) {
		workspaces.run(id, id);
		accounts.run(id);
	}
	for (const id of ids.slice(0, 50)) assert.equal(reserve(id), 1);
	const active = db.prepare(
		readFileSync('workers/kofra-api/src/billing/founders-count.sql', 'utf8')
	);
	assert.equal(active.get('vault').active, 0);
	db.exec(
		"UPDATE billing_accounts SET founding_state = 2, status = 'active', subscription_id = 'sub_' || workspace_id WHERE founder_group = 'vault'"
	);
	assert.equal(active.get('vault').active, 50);
	assert.equal(reserve(ids[50]), 0);
	db.prepare("UPDATE billing_accounts SET status = 'canceled' WHERE workspace_id = ?").run(ids[0]);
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
