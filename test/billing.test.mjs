import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync, readdirSync } from 'node:fs';
import { DatabaseSync } from 'node:sqlite';
import {
	approvedCatalog,
	billingConfig,
	billingMigrations,
	legalConfig,
	migrationName
} from '../tools/release/billing.mjs';

const legal = {
	SELLER_LEGAL_NAME: 'Test Seller',
	SELLER_ADDRESS: 'Temporary Fixture Address',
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

test('founding capacity admits at most the configured number of holds or sold blocks', () => {
	const db = database();
	db.exec(`
		UPDATE billing_accounts SET lease_token = 'lease' WHERE workspace_id = 'ws_one';
		UPDATE billing_accounts SET lease_until = 300 WHERE workspace_id = 'ws_one';
		INSERT INTO billing_accounts (workspace_id, lease_token, lease_until)
		VALUES ('ws_two', 'lease', 300);
	`);
	const reserve = db.prepare(
		readFileSync('workers/kofra-api/src/billing/reserve-checkout.sql', 'utf8')
	);
	const hold = (id, attempt) =>
		reserve.run(
			id,
			'lease',
			200,
			'block_10_1y',
			'price_base',
			'price_overage',
			attempt,
			200,
			1,
			1,
			null
		).changes;
	assert.equal(hold('ws_one', 'attempt_one'), 1);
	assert.equal(hold('ws_two', 'attempt_two'), 0);
	db.exec("UPDATE billing_accounts SET founding_state = 2 WHERE workspace_id = 'ws_one'");
	assert.equal(hold('ws_two', 'attempt_two'), 0);
});

test('requires the approved catalog and accepts distinct one, two and three-year fixed offers', () => {
	assert.throws(() => approvedCatalog(undefined), /Invalid setting KOFRA_BILLING_CATALOG/);
	const catalog = {
		PRICE_STORAGE_PER_TB: 12,
		PRICE_TEAM_PER_TB: 16,
		PRICE_EXTRA_PER_GB: 0.02,
		MINIMUM_MONTHLY: 2,
		DOWNLOAD_MULTIPLE: 2,
		FOUNDING_OFFERS: [1, 2, 3].map((term_years) => ({
			capacity_tb: 20,
			term_years,
			amount_usd: term_years * 850
		}))
	};
	assert.deepEqual(approvedCatalog(JSON.stringify(catalog)), catalog);
	assert.throws(
		() =>
			approvedCatalog(
				JSON.stringify({
					...catalog,
					FOUNDING_OFFERS: [catalog.FOUNDING_OFFERS[0], catalog.FOUNDING_OFFERS[0]]
				})
			),
		/Duplicate Founding offer/
	);
});
