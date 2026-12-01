import { createHash } from 'node:crypto';
import { constants, openSync, closeSync, readFileSync, fstatSync, writeFileSync } from 'node:fs';
import { pathToFileURL } from 'node:url';
import { isDeepStrictEqual } from 'node:util';
import { approvedCatalog, sellerDefaults, sellerLegalName } from './billing.mjs';
import { termPrices } from './pricing.mjs';

const version = '2026-11-18.endive';
const events = [
	'checkout.session.completed',
	'checkout.session.expired',
	'customer.subscription.updated',
	'customer.subscription.deleted',
	'invoice.paid',
	'invoice.payment_failed'
];
const portalName = 'Kofra Billing';
const webhookDescription = 'Kofra Billing webhook';
const modeKey = (live) => (live ? 'live' : 'test');
const secretPattern = /^whsec_[A-Za-z0-9]{10,100}$/u;
const objectId = (id, prefix) =>
	typeof id === 'string' && new RegExp(`^${prefix}[a-zA-Z0-9_]{1,100}$`, 'u').test(id);
const digest = (value) => createHash('sha256').update(JSON.stringify(value)).digest('hex');
const decimal = (cents) => cents.toFixed(12).replace(/\.?0+$/u, '');

export function provisioningPlan(env) {
	const catalog = approvedCatalog(env.KOFRA_BILLING_CATALOG);
	const taxCode = env.STRIPE_PRODUCT_TAX_CODE;
	if (!/^txcd_[0-9]{8}$/u.test(taxCode ?? ''))
		throw new Error('Set STRIPE_PRODUCT_TAX_CODE to the reviewed Stripe Tax classification.');
	const statementDescriptor = sellerLegalName(env).toUpperCase();
	if (
		!/^[A-Z0-9 .&-]{5,22}$/u.test(statementDescriptor ?? '') ||
		!/[A-Z]/u.test(statementDescriptor)
	)
		throw new Error('SELLER_LEGAL_NAME must fit the Stripe subscription statement descriptor.');
	const meters = [{ setting: 'STRIPE_METER_DOWNLOAD', event: 'kofra_download_mb' }];
	const prices = [
		{
			setting: 'STRIPE_PRICE_DOWNLOAD_OVERAGE',
			product: 'prod_kofra_download_overage',
			label: 'Kofra extra downloads',
			interval: 'month',
			intervalCount: 1,
			cents: decimal(catalog.PRICE_EXTRA_PER_GB * 0.1),
			meter: 'STRIPE_METER_DOWNLOAD'
		}
	];
	for (const plan of catalog.PLANS) {
		const id = plan.id.toUpperCase();
		const metered = plan.capacity_tb === undefined;
		const meter = metered ? `STRIPE_METER_PLAN_${id}` : null;
		if (meter) meters.push({ setting: meter, event: `kofra_${plan.id}_storage_mb` });
		for (const term of plan.terms) {
			const { renewal, first } = termPrices(plan, term);
			prices.push({
				setting: `STRIPE_PRICE_${id}_${term.months}M`,
				product: `prod_kofra_plan_${plan.id}`,
				label: plan.label,
				interval: metered ? 'month' : 'year',
				intervalCount: metered ? 1 : term.months / 12,
				cents: decimal(metered ? renewal / 1_000_000 : renewal),
				...(term.first_term ? { firstTermCents: first } : {}),
				meter
			});
		}
	}
	return {
		taxCode,
		statementDescriptor,
		downloadMultiple: catalog.DOWNLOAD_MULTIPLE,
		meters,
		prices: prices.flatMap((price) => [
			{ ...price, tax: 'exclusive' },
			{ ...price, setting: `${price.setting}_TAX_INCLUSIVE`, tax: 'inclusive' }
		])
	};
}

function stripe(key) {
	return async (path, method, params = {}) => {
		const form = new URLSearchParams(params);
		const headers = { Authorization: `Bearer ${key}`, 'Stripe-Version': version };
		let url = `https://api.stripe.com/v1${path}`;
		const init = { method, headers, redirect: 'error', signal: AbortSignal.timeout(30_000) };
		if (method === 'POST') {
			headers['Idempotency-Key'] = `kofra-billing-${digest([path, params])}`;
			init.body = form;
		} else if (form.size) {
			url += `?${form}`;
		}
		const response = await fetch(url, init);
		if (response.status === 404 && method === 'GET') return null;
		if (!response.ok) throw new Error(`Stripe ${method} failed (HTTP ${response.status}).`);
		return response.json();
	};
}

async function find(request, path, match, params = {}) {
	const matches = [];
	let cursor;
	do {
		const page = await request(path, 'GET', {
			limit: '100',
			...params,
			...(cursor ? { starting_after: cursor } : {})
		});
		if (!Array.isArray(page?.data) || typeof page.has_more !== 'boolean')
			throw new Error(`Invalid Stripe response for ${path}.`);
		matches.push(...page.data.filter(match));
		if (!page.has_more) break;
		const next = page.data.at(-1)?.id;
		if (!next || next === cursor) throw new Error(`Invalid Stripe cursor for ${path}.`);
		cursor = next;
	} while (cursor);
	if (matches.length > 1) throw new Error(`Duplicate Kofra objects at ${path}.`);
	return matches[0];
}

function requireMatch(condition, setting) {
	if (!condition) throw new Error(`Stripe object does not match ${setting}.`);
}

export async function provision(
	plan,
	{ request, live, account, endpoint, prior, recovered, record }
) {
	const current = await request('/account', 'GET');
	requireMatch(current?.id === account, 'STRIPE_ACCOUNT_ID');
	if (live) {
		requireMatch(
			current.charges_enabled === true && current.payouts_enabled === true,
			'account activation'
		);
		const tax = await request('/tax/settings', 'GET');
		requireMatch(tax?.livemode === true && tax.status === 'active', 'live Stripe Tax settings');
	}
	const code = await request(`/tax_codes/${plan.taxCode}`, 'GET');
	requireMatch(code?.id === plan.taxCode, 'STRIPE_PRODUCT_TAX_CODE');

	const create = (path, params) => {
		if (prior) throw new Error(`A Stripe object is missing at ${path}. Verify the saved receipt.`);
		return request(path, 'POST', params);
	};
	const mode = (obj) => obj.livemode === live;
	const slots = {};
	for (const { setting, event } of plan.meters) {
		const existing = await find(request, '/billing/meters', (meter) => meter.event_name === event);
		const meter =
			existing ??
			(await create('/billing/meters', {
				display_name: event,
				event_name: event,
				'default_aggregation[formula]': 'sum',
				'customer_mapping[type]': 'by_id',
				'customer_mapping[event_payload_key]': 'stripe_customer_id',
				'value_settings[event_payload_key]': 'value'
			}));
		requireMatch(
			objectId(meter.id, 'mtr_') &&
				mode(meter) &&
				meter.status === 'active' &&
				meter.event_name === event &&
				meter.default_aggregation?.formula === 'sum' &&
				meter.customer_mapping?.type === 'by_id' &&
				meter.customer_mapping?.event_payload_key === 'stripe_customer_id' &&
				meter.value_settings?.event_payload_key === 'value',
			setting
		);
		slots[setting] = meter.id;
	}

	const products = new Set();
	for (const spec of plan.prices) {
		if (!products.has(spec.product)) {
			const product =
				(await request(`/products/${spec.product}`, 'GET')) ??
				(await create('/products', {
					id: spec.product,
					name: spec.label,
					tax_code: plan.taxCode,
					statement_descriptor: plan.statementDescriptor
				}));
			requireMatch(
				product.id === spec.product &&
					mode(product) &&
					product.active &&
					product.name === spec.label &&
					product.tax_code === plan.taxCode,
				'product configuration'
			);
			requireMatch(
				product.statement_descriptor === plan.statementDescriptor,
				'product statement descriptor'
			);
			products.add(spec.product);
		}
		const lookupKey = `kofra_${spec.setting.toLowerCase()}`;
		const existing = await find(request, '/prices', (price) => price.lookup_key === lookupKey, {
			'lookup_keys[0]': lookupKey
		});
		const meter = spec.meter && slots[spec.meter];
		const usageType = meter ? 'metered' : 'licensed';
		const price =
			existing ??
			(await create('/prices', {
				product: spec.product,
				currency: 'usd',
				lookup_key: lookupKey,
				tax_behavior: spec.tax,
				unit_amount_decimal: spec.cents,
				'recurring[interval]': spec.interval,
				'recurring[interval_count]': String(spec.intervalCount),
				'recurring[usage_type]': usageType,
				...(meter ? { 'recurring[meter]': meter } : {})
			}));
		requireMatch(
			objectId(price.id, 'price_') &&
				mode(price) &&
				price.active &&
				price.product === spec.product &&
				price.lookup_key === lookupKey &&
				price.currency === 'usd' &&
				price.billing_scheme === 'per_unit' &&
				price.transform_quantity == null &&
				price.tax_behavior === spec.tax &&
				decimal(Number(price.unit_amount_decimal ?? price.unit_amount)) === spec.cents &&
				price.recurring?.interval === spec.interval &&
				price.recurring?.interval_count === spec.intervalCount &&
				price.recurring?.usage_type === usageType &&
				(price.recurring?.meter ?? null) === meter,
			spec.setting
		);
		slots[spec.setting] = price.id;
	}

	const configuration =
		(await find(
			request,
			'/billing_portal/configurations',
			(portal) => portal.name === portalName
		)) ??
		(await create('/billing_portal/configurations', {
			name: portalName,
			'features[invoice_history][enabled]': 'true',
			'features[payment_method_update][enabled]': 'true',
			'features[subscription_cancel][enabled]': 'false',
			'features[subscription_update][enabled]': 'false'
		}));
	requireMatch(
		objectId(configuration.id, 'bpc_') &&
			mode(configuration) &&
			configuration.active &&
			configuration.name === portalName &&
			configuration.features?.invoice_history?.enabled === true &&
			configuration.features?.payment_method_update?.enabled === true &&
			configuration.features?.subscription_cancel?.enabled === false &&
			configuration.features?.subscription_update?.enabled === false,
		'STRIPE_PORTAL_CONFIGURATION'
	);

	const existing = await find(request, '/webhook_endpoints', (hook) => hook.url === endpoint);
	if (prior && prior.webhookId !== existing?.id)
		throw new Error('The saved webhook endpoint is missing or has changed.');
	if (recovered && recovered.id !== existing?.id)
		throw new Error('The recovery endpoint ID does not match the Stripe endpoint.');
	const hook =
		existing ??
		(await create('/webhook_endpoints', {
			url: endpoint,
			description: webhookDescription,
			api_version: version,
			...Object.fromEntries(events.map((event, index) => [`enabled_events[${index}]`, event]))
		}));
	requireMatch(
		objectId(hook.id, 'we_') &&
			mode(hook) &&
			hook.url === endpoint &&
			hook.api_version === version &&
			hook.description === webhookDescription &&
			hook.status === 'enabled' &&
			JSON.stringify([...hook.enabled_events].sort()) === JSON.stringify([...events].sort()),
		'Kofra webhook'
	);
	const secret = hook.secret ?? prior?.STRIPE_WEBHOOK_SECRET ?? recovered?.secret;
	if (!secretPattern.test(secret ?? ''))
		throw new Error('Recover the existing signing secret from Stripe Workbench.');
	const { STRIPE_METER_DOWNLOAD, ...prices } = slots;
	record({
		account,
		endpoint,
		mode: modeKey(live),
		webhookId: hook.id,
		STRIPE_WEBHOOK_SECRET: secret,
		STRIPE_PRICE_IDS: prices,
		STRIPE_METER_DOWNLOAD,
		STRIPE_PORTAL_CONFIGURATION: configuration.id
	});
}

function privateRecord(path) {
	try {
		const fd = openSync(path, constants.O_RDONLY | constants.O_NOFOLLOW);
		try {
			const stat = fstatSync(fd);
			if (!stat.isFile() || (stat.mode & 0o077) !== 0)
				throw new Error('Use a regular file private to the operator.');
			return JSON.parse(readFileSync(fd, 'utf8'));
		} finally {
			closeSync(fd);
		}
	} catch (error) {
		if (error.code !== 'ENOENT') throw error;
	}
}

export function webhookEndpoint(env) {
	const url = URL.parse(env.STRIPE_WEBHOOK_ORIGIN ?? '');
	if (
		url?.protocol !== 'https:' ||
		url.username ||
		url.password ||
		url.port ||
		url.pathname !== '/' ||
		url.search ||
		url.hash
	)
		throw new Error('Set STRIPE_WEBHOOK_ORIGIN to the approved HTTPS origin for delivery.');
	return new URL('/webhooks/stripe', url).href;
}

async function main(args, env) {
	const plan = () => {
		const { SELLER_LEGAL_NAME } = sellerDefaults(env.KOFRA_SELLER_CONFIG_DIR);
		return provisioningPlan({ ...env, SELLER_LEGAL_NAME });
	};
	if (args.length === 0 || (args.length === 1 && args[0] === '--plan')) {
		process.stdout.write(`${JSON.stringify(plan(), null, 2)}\n`);
		return;
	}
	const [action, mode, path] = args;
	if (args.length !== 3 || action !== '--apply' || !['test', 'live'].includes(mode))
		throw new Error('Use --plan or --apply test|live <private-receipt-path>.');
	const live = mode === 'live';
	const config = plan();
	const key = env.STRIPE_PROVISIONING_KEY;
	const account = env.STRIPE_ACCOUNT_ID;
	if (
		!new RegExp(`^(sk|rk)_${mode}_[A-Za-z0-9]{10,100}$`, 'u').test(key ?? '') ||
		!objectId(account, 'acct_')
	)
		throw new Error('Set STRIPE_ACCOUNT_ID and a STRIPE_PROVISIONING_KEY for the requested mode.');
	const endpoint = webhookEndpoint(env);
	const prior = privateRecord(path);
	if (prior && (prior.account !== account || prior.mode !== mode || prior.endpoint !== endpoint))
		throw new Error('Use a separate receipt for each Stripe account, mode and endpoint.');
	const recovered =
		env.STRIPE_WEBHOOK_ID || env.STRIPE_WEBHOOK_SECRET
			? { id: env.STRIPE_WEBHOOK_ID, secret: env.STRIPE_WEBHOOK_SECRET }
			: undefined;
	if (
		recovered &&
		(prior || !objectId(recovered.id, 'we_') || !secretPattern.test(recovered.secret ?? ''))
	)
		throw new Error(
			'Recover with a valid endpoint ID and signing secret and a fresh receipt path.'
		);
	await provision(config, {
		request: stripe(key),
		live,
		account,
		endpoint,
		prior,
		recovered,
		record(value) {
			if (prior) {
				if (!isDeepStrictEqual(value, prior))
					throw new Error('Provisioned IDs differ from the saved private receipt.');
				return;
			}
			writeFileSync(path, `${JSON.stringify(value, null, 2)}\n`, { flag: 'wx', mode: 0o600 });
		}
	});
	process.stdout.write(
		'Stripe objects verified. Use the private receipt to configure the release.\n'
	);
}

if (process.argv[1] && pathToFileURL(process.argv[1]).href === import.meta.url) {
	try {
		await main(process.argv.slice(2), process.env);
	} catch (error) {
		// Parser and provider errors can carry request data. Only print our own messages.
		const message =
			error.constructor === Error && !error.code ? error.message : 'Stripe provisioning failed.';
		process.stderr.write(`${message}\n`);
		process.exitCode = 1;
	}
}
