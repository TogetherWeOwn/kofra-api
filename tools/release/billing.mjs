import { copyFileSync, mkdirSync, readFileSync, readdirSync } from 'node:fs';
import { resolve } from 'node:path';

const regularPrices = [
	'STRIPE_PRICE_STORAGE_METERED',
	'STRIPE_PRICE_TEAM_METERED',
	'STRIPE_PRICE_DOWNLOAD_OVERAGE'
];
const objectSettings = [
	['STRIPE_METER_STORAGE', 'mtr_'],
	['STRIPE_METER_TEAM', 'mtr_'],
	['STRIPE_METER_DOWNLOAD', 'mtr_'],
	['STRIPE_PORTAL_CONFIGURATION', 'bpc_']
];

export const migrationName = /^\d{4}_.+\.sql$/;

function parseSetting(value, name) {
	try {
		return JSON.parse(value);
	} catch {
		throw new Error(`Invalid setting ${name}`);
	}
}

export function approvedCatalog(value) {
	const catalog = parseSetting(value, 'KOFRA_BILLING_CATALOG');
	const priceKeys = [
		'PRICE_STORAGE_PER_TB',
		'PRICE_TEAM_PER_TB',
		'PRICE_EXTRA_PER_GB',
		'MINIMUM_MONTHLY'
	];
	const allowed = new Set([...priceKeys, 'DOWNLOAD_MULTIPLE', 'FOUNDING_OFFERS']);
	const dollars = (amount) => typeof amount === 'number' && amount > 0 && amount <= 1_000_000;
	if (
		!catalog ||
		typeof catalog !== 'object' ||
		Array.isArray(catalog) ||
		Object.keys(catalog).some((key) => !allowed.has(key)) ||
		priceKeys.some((key) => !dollars(catalog[key])) ||
		!Number.isSafeInteger(catalog.DOWNLOAD_MULTIPLE) ||
		catalog.DOWNLOAD_MULTIPLE < 1 ||
		catalog.DOWNLOAD_MULTIPLE > 100 ||
		!Array.isArray(catalog.FOUNDING_OFFERS) ||
		catalog.FOUNDING_OFFERS.length > 100
	)
		throw new Error('Invalid setting KOFRA_BILLING_CATALOG');
	const seen = new Set();
	for (const offer of catalog.FOUNDING_OFFERS) {
		if (
			!offer ||
			typeof offer !== 'object' ||
			Object.keys(offer).some(
				(key) => !['capacity_tb', 'term_years', 'amount_usd', 'first_term'].includes(key)
			) ||
			!Number.isSafeInteger(offer.capacity_tb) ||
			offer.capacity_tb < 1 ||
			offer.capacity_tb > 10_000 ||
			![1, 2, 3].includes(offer.term_years) ||
			!dollars(offer.amount_usd)
		)
			throw new Error('Invalid Founding offer in KOFRA_BILLING_CATALOG');
		const first = offer.first_term;
		if (
			first !== undefined &&
			(!first ||
				typeof first !== 'object' ||
				Object.keys(first).length !== 2 ||
				!dollars(first.amount_usd) ||
				first.amount_usd >= offer.amount_usd ||
				typeof first.coupon_id !== 'string' ||
				!/^[A-Za-z0-9_]{1,100}$/.test(first.coupon_id))
		)
			throw new Error('Invalid first-term discount in KOFRA_BILLING_CATALOG');
		const key = `${offer.capacity_tb}/${offer.term_years}`;
		if (seen.has(key)) throw new Error('Duplicate Founding offer in KOFRA_BILLING_CATALOG');
		seen.add(key);
	}
	return catalog;
}

function approvedPolicy(env, configDir) {
	const defaults = JSON.parse(readFileSync(resolve(configDir, 'defaults.json'), 'utf8'));
	const overrides = parseSetting(env.KOFRA_BILLING_OVERRIDES || '{}', 'KOFRA_BILLING_OVERRIDES');
	if (overrides === null || typeof overrides !== 'object' || Array.isArray(overrides))
		throw new Error('Invalid billing policy overrides.');
	for (const [key, value] of Object.entries(overrides)) {
		const expected = defaults[key];
		const valid = Array.isArray(expected)
			? Array.isArray(value) &&
				value.length > 0 &&
				value.every((v) => typeof v === typeof expected[0])
			: typeof value === typeof expected;
		if (!Object.hasOwn(defaults, key) || !valid) throw new Error(`Invalid billing setting ${key}`);
	}
	const policy = { ...defaults, ...overrides };
	const positive = (value) => typeof value === 'number' && Number.isFinite(value) && value > 0;
	for (const [key, value] of Object.entries(policy)) {
		if (typeof value === 'number' && !positive(value))
			throw new Error(`Invalid billing setting ${key}`);
		if (
			(key.endsWith('_DAYS') && !Array.isArray(value)) ||
			key.endsWith('_LIMIT') ||
			key.endsWith('_MONTHS')
		)
			if (!Number.isSafeInteger(value) || value > 3660)
				throw new Error(`Invalid billing setting ${key}`);
	}
	if (![1, 2, 3].includes(policy.FOUNDING_DEFAULT_YEARS))
		throw new Error('Invalid setting FOUNDING_DEFAULT_YEARS');
	if (policy.PRICE_CHANGE_NOTICE_DAYS < 7 || policy.PRICE_CHANGE_NOTICE_DAYS > 30)
		throw new Error('PRICE_CHANGE_NOTICE_DAYS must be between 7 and 30.');
	if (
		!policy.DELETION_WARNING_DAYS.every(
			(days) =>
				Number.isSafeInteger(days) && days > 0 && days < policy.DATA_RETENTION_AFTER_END_DAYS
		)
	)
		throw new Error('Invalid setting DELETION_WARNING_DAYS');
	if (policy.RENEWAL_REFUND_MODE !== 'prorata_whole_months')
		throw new Error('Invalid setting RENEWAL_REFUND_MODE');
	if (env.BILLING_DATA_DELETE_ENABLED && !/^(true|false)$/.test(env.BILLING_DATA_DELETE_ENABLED))
		throw new Error('Invalid setting BILLING_DATA_DELETE_ENABLED');
	if (env.BILLING_DATA_DELETE_ENABLED)
		policy.BILLING_DATA_DELETE_ENABLED = env.BILLING_DATA_DELETE_ENABLED === 'true';
	return policy;
}

export function legalConfig(env) {
	const value = (name, valid) => {
		const text = env[name]?.trim() ?? '';
		if (!valid(text)) throw new Error(`Billing requires a valid ${name}.`);
		return text;
	};
	const textField =
		(max, multiline = false) =>
		(text) =>
			text.length > 0 &&
			text.length <= max &&
			[...text].every((character) => {
				const code = character.codePointAt(0);
				return (multiline && code === 10) || (code >= 32 && !(code >= 127 && code <= 159));
			});
	return {
		SELLER_LEGAL_NAME: value('SELLER_LEGAL_NAME', textField(200)),
		SELLER_ADDRESS: value('SELLER_ADDRESS', textField(500, true)),
		SUPPORT_EMAIL: value(
			'SUPPORT_EMAIL',
			(text) => text.length <= 254 && /^[a-zA-Z0-9._+-]+@[A-Za-z0-9.-]+\.[A-Za-z]{2,}$/u.test(text)
		),
		BACKUP_PURGE_DAYS: value('BACKUP_PURGE_DAYS', (text) => /^[1-9][0-9]{0,3}$/u.test(text))
	};
}

export function billingConfig(target, env, configDir = 'release-bundle/billing-policy') {
	const enabled = env.BILLING_ENABLED === 'true';
	const meter = env.BILLING_METER_EVENTS_ENABLED === 'true';
	if (meter && !enabled) throw new Error('Meter events require billing.');

	const api = {
		BILLING_ENABLED: enabled ? 'true' : 'false',
		BILLING_METER_EVENTS_ENABLED: meter ? 'true' : 'false',
		BILLING_DATA_DELETE_ENABLED: 'true'
	};
	const console = { BILLING_ENABLED: api.BILLING_ENABLED };
	const secrets = {};
	if (!enabled) return { enabled, api, console, secrets };

	Object.assign(secrets, legalConfig(env));
	if (target !== 'staging') throw new Error('Billing is restricted to staging.');
	if (!env.STORAGE_SERVICE) throw new Error('Billing requires STORAGE_SERVICE.');
	if (meter) throw new Error('Meter delivery requires invoice hold and reconciliation.');
	const policy = {
		...approvedPolicy(env, configDir),
		...approvedCatalog(env.KOFRA_BILLING_CATALOG)
	};
	api.KOFRA_BILLING_POLICY = JSON.stringify(policy);
	api.BILLING_DATA_DELETE_ENABLED = String(policy.BILLING_DATA_DELETE_ENABLED);
	api.KOFRA_BILLING_TERMS = JSON.stringify(
		JSON.parse(readFileSync(resolve(configDir, 'terms.json'), 'utf8'))
	);
	if (Buffer.byteLength(api.KOFRA_BILLING_TERMS) >= 5120)
		throw new Error('Billing terms exceed the Worker variable limit.');

	const blockPrices = policy.FOUNDING_OFFERS.map(
		({ capacity_tb, term_years }) => `STRIPE_PRICE_BLOCK_${capacity_tb}_${term_years}Y`
	);
	const prices = [...blockPrices, ...regularPrices];
	const additionalPriceIds = parseSetting(env.STRIPE_PRICE_IDS || '{}', 'STRIPE_PRICE_IDS');
	if (
		additionalPriceIds === null ||
		typeof additionalPriceIds !== 'object' ||
		Array.isArray(additionalPriceIds)
	)
		throw new Error('Invalid setting STRIPE_PRICE_IDS');
	const taxInclusive = prices.map((name) => `${name}_TAX_INCLUSIVE`);
	if (
		Object.keys(additionalPriceIds).some(
			(key) => !prices.includes(key) && !taxInclusive.includes(key)
		)
	)
		throw new Error('Invalid key in STRIPE_PRICE_IDS');
	const settings = [
		...[...prices, ...taxInclusive].map((name) => [name, 'price_']),
		...objectSettings
	];

	for (const [name, prefix] of settings) {
		const value = additionalPriceIds[name] ?? env[name] ?? '';
		if (
			typeof value !== 'string' ||
			!new RegExp(`^${prefix}[a-zA-Z0-9_]{1,100}$`).test(value) ||
			value.includes('placeholder')
		)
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
