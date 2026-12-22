import { existsSync, readFileSync } from 'node:fs';
import { costPolicy, discountBps, termPrices, validateMargins } from './pricing.mjs';
import { resolve } from 'node:path';

export const migrationName = /^\d{4}_.+\.sql$/;
export const billingMigrationNames = ['0006_billing.sql', '0010_funnel_first_put.sql'];

function parseSetting(value, name) {
	try {
		return JSON.parse(value);
	} catch {
		throw new Error(`Invalid setting ${name}`);
	}
}

export function approvedCatalog(value) {
	const catalog = parseSetting(value, 'KOFRA_BILLING_CATALOG');
	const int = (value, min, max) => Number.isSafeInteger(value) && value >= min && value <= max;
	const allowed = (object, keys) =>
		object !== null &&
		typeof object === 'object' &&
		!Array.isArray(object) &&
		Object.keys(object).every((key) => keys.includes(key));
	if (
		!allowed(catalog, ['PLANS', 'PRICE_EXTRA_PER_GB', 'DOWNLOAD_MULTIPLE']) ||
		typeof catalog.PRICE_EXTRA_PER_GB !== 'number' ||
		!(catalog.PRICE_EXTRA_PER_GB > 0 && catalog.PRICE_EXTRA_PER_GB <= 1_000_000) ||
		!int(catalog.DOWNLOAD_MULTIPLE, 1, 100) ||
		!Array.isArray(catalog.PLANS) ||
		!catalog.PLANS.length
	)
		throw new Error('Invalid setting KOFRA_BILLING_CATALOG');
	const ids = new Set();
	for (const plan of catalog.PLANS) {
		const fields = [
			'id',
			'label',
			'monthly_cents',
			'capacity_tb',
			'minimum_monthly_cents',
			'FOUNDERS_LIMIT',
			'FOUNDERS_DISCOUNT_PCT',
			'terms'
		];
		if (
			!allowed(plan, fields) ||
			typeof plan.id !== 'string' ||
			!/^[a-z0-9_]{1,24}$/.test(plan.id) ||
			typeof plan.label !== 'string' ||
			!plan.label.trim() ||
			Buffer.byteLength(plan.label) > 100 ||
			!int(plan.monthly_cents, 1, 100_000_000) ||
			!Array.isArray(plan.terms) ||
			!plan.terms.length
		)
			throw new Error('Invalid plan in KOFRA_BILLING_CATALOG');
		if (
			plan.FOUNDERS_DISCOUNT_PCT !== undefined &&
			(plan.FOUNDERS_LIMIT === undefined || discountBps(plan.FOUNDERS_DISCOUNT_PCT) === 0)
		)
			throw new Error('Founders pricing requires a cap and a positive discount.');
		if (ids.has(plan.id)) throw new Error('Duplicate plan in KOFRA_BILLING_CATALOG');
		ids.add(plan.id);
		const metered = plan.capacity_tb === undefined;
		if (
			metered
				? !int(plan.minimum_monthly_cents, 1, 100_000_000) ||
					plan.FOUNDERS_LIMIT !== undefined ||
					plan.terms.length !== 1
				: !int(plan.capacity_tb, 1, Number.MAX_SAFE_INTEGER) ||
					plan.minimum_monthly_cents !== undefined ||
					(plan.FOUNDERS_LIMIT !== undefined && !int(plan.FOUNDERS_LIMIT, 1, 4_294_967_295))
		)
			throw new Error('Invalid plan type in KOFRA_BILLING_CATALOG');
		const terms = new Set();
		for (const term of plan.terms) {
			if (
				!allowed(term, ['months', 'TERM_DISCOUNT_PCT', 'first_term']) ||
				!(metered ? [1] : [12, 24, 36]).includes(term.months) ||
				(metered &&
					(term.months !== 1 ||
						(term.TERM_DISCOUNT_PCT ?? 0) !== 0 ||
						term.first_term !== undefined)) ||
				terms.has(term.months)
			)
				throw new Error('Invalid or duplicate plan term in KOFRA_BILLING_CATALOG');
			terms.add(term.months);
			if (term.TERM_DISCOUNT_PCT !== undefined) discountBps(term.TERM_DISCOUNT_PCT);
			const first = term.first_term;
			if (
				first !== undefined &&
				(!allowed(first, ['FIRST_TERM_DISCOUNT_PCT', 'coupon_id']) ||
					discountBps(first.FIRST_TERM_DISCOUNT_PCT) === 0 ||
					typeof first.coupon_id !== 'string' ||
					!/^[A-Za-z0-9_]{1,100}$/.test(first.coupon_id))
			)
				throw new Error('Invalid first-term discount in KOFRA_BILLING_CATALOG');
			const { renewal, first: firstPrice, termPrice } = termPrices(plan, term);
			if (
				!Number.isSafeInteger(renewal) ||
				renewal <= 0 ||
				firstPrice <= 0 ||
				(term.first_term && firstPrice === renewal) ||
				(plan.FOUNDERS_DISCOUNT_PCT !== undefined && renewal === termPrice)
			)
				throw new Error('Discounted prices must be positive and reflect the discount.');
		}
		const ordered = [...plan.terms].sort((a, b) => a.months - b.months);
		if (
			ordered.some(
				(term, i) =>
					i > 0 && (term.TERM_DISCOUNT_PCT ?? 0) <= (ordered[i - 1].TERM_DISCOUNT_PCT ?? 0)
			)
		)
			throw new Error('Longer terms require a larger discount.');
	}
	return catalog;
}

const flag = (value) => typeof value === 'boolean';
// The Worker answers every billing request with 503 when one of these is missing or has another type.
const workerPolicy = {
	REFUND_WINDOW_DAYS: Number.isSafeInteger,
	DUNNING_RETRY_DAYS: Number.isSafeInteger,
	READ_ONLY_BEFORE_END_DAYS: Number.isSafeInteger,
	DATA_RETENTION_AFTER_END_DAYS: Number.isSafeInteger,
	PRICE_CHANGE_NOTICE_DAYS: Number.isSafeInteger,
	RENEWAL_REMINDER_DAYS: Number.isSafeInteger,
	ANNUAL_AUTO_RENEW: flag,
	BILLING_DATA_DELETE_ENABLED: flag,
	DELETION_WARNING_DAYS: (value) => Array.isArray(value) && value.length > 0,
	TAX_INCLUSIVE_DISPLAY_REGIONS: (value) =>
		Array.isArray(value) && value.every((region) => typeof region === 'string')
};

function approvedPolicy(env, configDir, production) {
	const defaults = JSON.parse(readFileSync(resolve(configDir, 'defaults.json'), 'utf8'));
	const overrides = parseSetting(env.KOFRA_BILLING_OVERRIDES || '{}', 'KOFRA_BILLING_OVERRIDES');
	if (overrides === null || typeof overrides !== 'object' || Array.isArray(overrides))
		throw new Error('Invalid billing policy overrides.');
	const termsBound = new Set([
		'REFUND_WINDOW_DAYS',
		'DUNNING_RETRY_DAYS',
		'READ_ONLY_BEFORE_END_DAYS',
		'DATA_RETENTION_AFTER_END_DAYS',
		'DELETION_WARNING_DAYS',
		'PRICE_CHANGE_NOTICE_DAYS',
		'ANNUAL_AUTO_RENEW',
		'RENEWAL_REMINDER_DAYS',
		'RENEWAL_FULL_REFUND_DAYS',
		'RENEWAL_REFUND_MODE',
		'FIRST_PAYMENT_REFUND_LIMIT',
		'SERVICE_END_NOTICE_DAYS'
	]);
	for (const [key, value] of Object.entries(overrides)) {
		const expected = defaults[key];
		if (termsBound.has(key) && JSON.stringify(value) !== JSON.stringify(expected))
			throw new Error(`Approved terms fix ${key}.`);
		const valid = Array.isArray(expected)
			? Array.isArray(value) &&
				value.length > 0 &&
				value.every((v) => typeof v === typeof expected[0])
			: typeof value === typeof expected;
		if (!Object.hasOwn(defaults, key) || !valid) throw new Error(`Invalid billing setting ${key}`);
	}
	const deletion = env.BILLING_DATA_DELETE_ENABLED;
	if (deletion && !/^(true|false)$/.test(deletion))
		throw new Error('Invalid setting BILLING_DATA_DELETE_ENABLED');
	const policy = {
		...defaults,
		...overrides,
		...(production ? { BILLING_DATA_DELETE_ENABLED: false } : {}),
		...(deletion ? { BILLING_DATA_DELETE_ENABLED: deletion === 'true' } : {})
	};
	for (const [key, valid] of Object.entries(workerPolicy))
		if (!valid(policy[key])) throw new Error(`Invalid billing setting ${key}`);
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
	return policy;
}

function approvedTerms(configDir) {
	const clauses = JSON.parse(readFileSync(resolve(configDir, 'terms.json'), 'utf8'));
	// Rust's trim removes U+0085 and keeps U+FEFF. JavaScript's does the opposite.
	const filled = (value) =>
		typeof value === 'string' && value.isWellFormed() && /\P{White_Space}/u.test(value);
	if (
		!Array.isArray(clauses) ||
		!clauses.every(
			(clause) =>
				filled(clause?.title) &&
				filled(clause?.text) &&
				Object.keys(clause).every((name) => name.isWellFormed())
		) ||
		clauses.filter((clause) => clause.text.includes('{BACKUP_PURGE_DAYS}')).length !== 1
	)
		throw new Error(
			'Invalid terms.json: every clause needs a title and text in valid Unicode, and exactly one names {BACKUP_PURGE_DAYS}.'
		);
	return JSON.stringify(clauses);
}

export function sellerSettings(env, configDir) {
	const file = resolve(configDir, 'seller-defaults.json');
	const defaults = existsSync(file) ? JSON.parse(readFileSync(file, 'utf8')) : {};
	return {
		SELLER_LEGAL_NAME: env.SELLER_LEGAL_NAME,
		SELLER_ADDRESS: env.SELLER_ADDRESS,
		SELLER_JURISDICTION: env.SELLER_JURISDICTION,
		SUPPORT_EMAIL: env.SUPPORT_EMAIL?.trim() || defaults.SUPPORT_EMAIL,
		BACKUP_PURGE_DAYS: env.BACKUP_PURGE_DAYS
	};
}

function legalValue(env, name, valid) {
	const text = typeof env?.[name] === 'string' ? env[name].trim() : '';
	if (!valid(text)) throw new Error(`Billing requires a valid ${name}.`);
	return text;
}

const sellerPlaceholder =
	/[{}[\]<>]|\b(?:Kofra,?\s+(?:Inc\.?|LLC)|Your\s+Company|ACME|TBD|TODO\s+company|123\s+Main|lorem)\b/iu;
const placeholderContact =
	/@(?:[a-z\d-]+\.)*(?:example\.[a-z\d-]+|example|invalid|test|localhost|local)(?![a-z\d-]|\.[a-z\d-])/iu;

const textField =
	(max, multiline = false) =>
	(text) =>
		text.length > 0 &&
		Buffer.byteLength(text) <= max &&
		!sellerPlaceholder.test(text) &&
		[...text].every((character) => {
			const code = character.codePointAt(0);
			return (multiline && code === 10) || (code >= 32 && !(code >= 127 && code <= 159));
		});

function emailField(text) {
	const [local, domain, extra] = text.split('@');
	if (
		text.length > 254 ||
		!domain ||
		extra !== undefined ||
		local.length > 64 ||
		!/^[A-Za-z0-9_+-]+(?:\.[A-Za-z0-9_+-]+)*$/u.test(local)
	)
		return false;
	const labels = domain.split('.');
	return (
		labels.length >= 2 &&
		/^[A-Za-z]{2,63}$/u.test(labels.at(-1)) &&
		labels.every((label) => /^[A-Za-z0-9](?:[A-Za-z0-9-]{0,61}[A-Za-z0-9])?$/u.test(label))
	);
}

function sellerLegalName(env) {
	return legalValue(env, 'SELLER_LEGAL_NAME', textField(200));
}

export function stripeStatementDescriptor(env) {
	const descriptor = sellerLegalName(env).toUpperCase();
	if (!/^[A-Z0-9 .&-]{5,22}$/u.test(descriptor) || !/[A-Z]/u.test(descriptor))
		throw new Error('SELLER_LEGAL_NAME must fit the Stripe subscription statement descriptor.');
	return descriptor;
}

function sellerContact(env) {
	return {
		SELLER_LEGAL_NAME: sellerLegalName(env),
		SELLER_ADDRESS: legalValue(env, 'SELLER_ADDRESS', textField(500, true)),
		SELLER_JURISDICTION: legalValue(env, 'SELLER_JURISDICTION', textField(200)),
		SUPPORT_EMAIL: legalValue(env, 'SUPPORT_EMAIL', emailField)
	};
}

export function legalConfig(env) {
	return {
		...sellerContact(env),
		BACKUP_PURGE_DAYS: legalValue(env, 'BACKUP_PURGE_DAYS', (text) =>
			/^[1-9][0-9]{0,3}$/u.test(text)
		)
	};
}

export function sellerDefaults(configDir = 'release-bundle/billing-policy') {
	return parseSetting(
		readFileSync(resolve(configDir, 'seller-defaults.json'), 'utf8'),
		'seller-defaults.json'
	);
}

export function releaseSeller(env) {
	if (env.PRIVACY_EMAIL) {
		legalValue(env, 'PRIVACY_EMAIL', (text) => emailField(text) && !placeholderContact.test(text));
	}
	if (env.DMCA_AGENT) {
		legalValue(env, 'DMCA_AGENT', (text) => textField(900)(text) && !placeholderContact.test(text));
	}
	const source = sellerDefaults();
	const seller = {
		SELLER_LEGAL_NAME: source?.SELLER_LEGAL_NAME,
		SUPPORT_EMAIL: source?.SUPPORT_EMAIL,
		SELLER_ADDRESS: env.SELLER_ADDRESS,
		SELLER_JURISDICTION: env.SELLER_JURISDICTION
	};
	for (const key of ['SELLER_LEGAL_NAME', 'SUPPORT_EMAIL']) {
		if (env[key]?.trim() && env[key].trim() !== seller[key]) {
			throw new Error(`Protected ${key} differs from the bundled seller identity.`);
		}
	}
	if (placeholderContact.test(seller.SUPPORT_EMAIL ?? '')) {
		throw new Error('Billing requires a valid SUPPORT_EMAIL.');
	}
	return sellerContact(seller);
}

export function billingConfig(target, env, configDir = 'release-bundle/billing-policy') {
	const enabled = env.BILLING_ENABLED === 'true';
	const meter = env.BILLING_METER_EVENTS_ENABLED === 'true';
	if (meter && !enabled) throw new Error('Meter events require billing.');

	const api = {
		BILLING_ENABLED: enabled ? 'true' : 'false',
		BILLING_METER_EVENTS_ENABLED: meter ? 'true' : 'false',
		BILLING_DATA_DELETE_ENABLED: target === 'production' ? 'false' : 'true'
	};
	if (env.KOFRA_PREPAID_PLANS) api.KOFRA_PREPAID_PLANS = env.KOFRA_PREPAID_PLANS;
	const console = { BILLING_ENABLED: api.BILLING_ENABLED };
	const secrets = {};
	if (!enabled) return { enabled, api, console, secrets };

	Object.assign(secrets, legalConfig(sellerSettings(env, configDir)));
	if (target !== 'staging' && target !== 'production')
		throw new Error('Invalid billing release environment.');
	if (!env.STORAGE_SERVICE) throw new Error('Billing requires STORAGE_SERVICE.');
	// Stripe bills a meter event only while its period is open, so delivery is proven
	// in the staging sandbox first.
	if (meter && target === 'production')
		throw new Error('Production meter delivery requires usage reconciliation.');
	stripeStatementDescriptor(secrets);
	const catalog = approvedCatalog(env.KOFRA_BILLING_CATALOG);
	const costs = costPolicy(env);
	validateMargins(catalog, costs);
	const policy = {
		...approvedPolicy(env, configDir, target === 'production'),
		...catalog,
		...costs
	};
	// The Worker cannot parse an unpaired surrogate, even in a value it does not use.
	api.KOFRA_BILLING_POLICY = JSON.stringify(policy, (key, value) => {
		if (!key.isWellFormed() || (typeof value === 'string' && !value.isWellFormed()))
			throw new Error('Billing policy contains invalid Unicode.');
		return value;
	});
	if (Buffer.byteLength(api.KOFRA_BILLING_POLICY) >= 5120)
		throw new Error('Billing policy exceeds the Worker variable limit.');
	api.BILLING_DATA_DELETE_ENABLED = String(policy.BILLING_DATA_DELETE_ENABLED);
	api.KOFRA_BILLING_TERMS = approvedTerms(configDir);
	if (Buffer.byteLength(api.KOFRA_BILLING_TERMS) >= 5120)
		throw new Error('Billing terms exceed the Worker variable limit.');

	const prices = [
		'STRIPE_PRICE_DOWNLOAD_OVERAGE',
		...policy.PLANS.flatMap((plan) =>
			plan.terms.map((term) => `STRIPE_PRICE_${plan.id.toUpperCase()}_${term.months}M`)
		)
	];
	const meters = policy.PLANS.filter((plan) => plan.capacity_tb === undefined).map(
		(plan) => `STRIPE_METER_PLAN_${plan.id.toUpperCase()}`
	);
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
			(key) => !prices.includes(key) && !taxInclusive.includes(key) && !meters.includes(key)
		)
	)
		throw new Error('Invalid key in STRIPE_PRICE_IDS');
	const settings = [
		...[...prices, ...taxInclusive].map((name) => [name, 'price_']),
		...[...meters, 'STRIPE_METER_DOWNLOAD'].map((name) => [name, 'mtr_']),
		['STRIPE_PORTAL_CONFIGURATION', 'bpc_']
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
	const mode = target === 'production' ? 'live' : 'test';
	const patterns = {
		STRIPE_SECRET_KEY: new RegExp(`^(sk|rk)_${mode}_[a-zA-Z0-9]{10,100}$`),
		STRIPE_WEBHOOK_SECRET: /^whsec_[a-zA-Z0-9]{10,100}$/
	};
	for (const [name, pattern] of Object.entries(patterns)) {
		const value = env[name] ?? '';
		if (!pattern.test(value)) throw new Error(`Invalid setting ${name}`);
		secrets[name] = value;
	}
	const allowed = env.BILLING_ALLOWED_ACCOUNTS?.trim();
	if (allowed) {
		const accounts = allowed.split(',').map((id) => id.trim());
		if (
			target !== 'production' ||
			accounts.length > 50 ||
			!accounts.every((id) => /^ws_[0-9abcdefghjkmnpqrstvwxyz]{26}$/.test(id)) ||
			new Set(accounts).size !== accounts.length
		)
			throw new Error('BILLING_ALLOWED_ACCOUNTS requires production and distinct workspace IDs.');
		secrets.BILLING_ALLOWED_ACCOUNTS = accounts.join(',');
	} else if (target === 'production') {
		// Explicitly replace any restricted list retained from a previous deploy.
		secrets.BILLING_ALLOWED_ACCOUNTS = 'off';
	}
	return { enabled, api, console, secrets };
}

export function selfServeConfig(target, env, billing) {
	const value = env.SELF_SERVE_ENABLED ?? '';
	if (!/^(?:true|false)?$/.test(value)) throw new Error('Invalid setting SELF_SERVE_ENABLED');
	const on = value === 'true';
	if (on && target === 'production')
		throw new Error('Production self-serve is disabled during the owner rollout.');
	if (on && !billing.enabled) throw new Error('SELF_SERVE_ENABLED requires billing');
	return on;
}
