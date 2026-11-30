import { copyFileSync, mkdirSync, readdirSync } from 'node:fs';
import { resolve } from 'node:path';

const blockPrices = [10, 25, 50].flatMap((tb) =>
	['MONTHLY', 'ANNUAL'].map((term) => `STRIPE_PRICE_BLOCK_${tb}_${term}`)
);
const settings = [
	...blockPrices.map((name) => [name, 'price_']),
	['STRIPE_PRICE_STORAGE_METERED', 'price_'],
	['STRIPE_PRICE_TEAM_METERED', 'price_'],
	['STRIPE_PRICE_DOWNLOAD_OVERAGE', 'price_'],
	['STRIPE_METER_STORAGE', 'mtr_'],
	['STRIPE_METER_TEAM', 'mtr_'],
	['STRIPE_METER_DOWNLOAD', 'mtr_'],
	['STRIPE_PORTAL_CONFIGURATION', 'bpc_']
];

export const migrationName = /^\d{4}_.+\.sql$/;

export function billingConfig(target, env) {
	const enabled = env.BILLING_ENABLED === 'true';
	const meter = env.BILLING_METER_EVENTS_ENABLED === 'true';
	if (meter && !enabled) throw new Error('Meter events require billing.');
	if (enabled && target !== 'staging') throw new Error('Billing is restricted to staging.');
	const api = {
		BILLING_ENABLED: enabled ? 'true' : 'false',
		BILLING_METER_EVENTS_ENABLED: meter ? 'true' : 'false'
	};
	const console = { BILLING_ENABLED: api.BILLING_ENABLED };
	const secrets = {};
	if (!enabled) return { enabled, api, console, secrets };

	for (const [name, prefix] of settings) {
		const value = env[name] ?? '';
		if (!new RegExp(`^${prefix}[a-zA-Z0-9_]{1,100}$`).test(value) || value.includes('placeholder'))
			throw new Error(`Invalid setting ${name}`);
		api[name] = value;
	}
	if (new Set(settings.map(([name]) => api[name])).size !== settings.length)
		throw new Error('Set a distinct Stripe object for each billing slot.');
	const patterns = {
		STRIPE_SECRET_KEY: /^(sk|rk)_test_[a-zA-Z0-9]{10,100}$/,
		STRIPE_WEBHOOK_SECRET: /^whsec_[a-zA-Z0-9]{10,100}$/
	};
	for (const [name, pattern] of Object.entries(patterns)) {
		const value = env[name] ?? '';
		if (!pattern.test(value)) throw new Error(`Invalid setting ${name}`);
		secrets[name] = value;
	}
	return { enabled, api, console, secrets };
}

export function billingMigrations(base, staging) {
	if (!staging) return base;
	// Only an explicitly opted-in staging release sees the pending migration.
	// The production migration guard still reads the normal migration series.
	const temp = resolve('release-bundle/staging-billing-migrations');
	mkdirSync(temp);
	for (const folder of [base, resolve(base, 'pending')])
		for (const file of readdirSync(folder).filter((entry) => migrationName.test(entry)))
			copyFileSync(resolve(folder, file), resolve(temp, file));
	return temp;
}
