import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync, readdirSync } from 'node:fs';
import { DatabaseSync } from 'node:sqlite';
import { billingConfig, billingMigrations, migrationName } from '../tools/release/billing.mjs';

test('billing release configuration is default off and disallows a production switch', () => {
	assert.deepEqual(billingConfig('production', {}), {
		enabled: false,
		api: { BILLING_ENABLED: 'false', BILLING_METER_EVENTS_ENABLED: 'false' },
		console: { BILLING_ENABLED: 'false' },
		secrets: {}
	});
	assert.throws(
		() => billingConfig('production', { BILLING_ENABLED: 'true' }),
		/restricted to staging/
	);
	assert.throws(
		() => billingConfig('staging', { BILLING_METER_EVENTS_ENABLED: 'true' }),
		/require billing/
	);
	assert.throws(
		() => billingConfig('staging', { BILLING_ENABLED: 'true' }),
		/STRIPE_PRICE_BLOCK_10_MONTHLY/
	);
	assert.equal(billingMigrations('migrations', false), 'migrations');
});

test('pending billing schema applies after the release schema and isolates billing records', () => {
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
