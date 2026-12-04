import { randomUUID } from 'node:crypto';
import { pathToFileURL } from 'node:url';
import { find, stripe } from './stripe-provision.mjs';

const capacity = { id: 'prod_kofra_prepaid_capacity', name: 'Kofra Prepaid Capacity' };
const founders = { id: 'prod_kofra_prepaid_founders', name: 'Kofra Founders Capacity' };
const integer = (value, min, max) => Number.isSafeInteger(value) && value >= min && value <= max;

export function prepaidCatalog(value) {
	const data = JSON.parse(value ?? 'null');
	const fields = [
		'prepaid_monthly_cents',
		'founders_monthly_cents',
		'founders_minimum_tb',
		'founders_limit',
		'download_multiple',
		'extra_per_gb_cents'
	];
	if (
		!data ||
		Object.keys(data).length !== fields.length ||
		!fields.every((field) => Object.hasOwn(data, field)) ||
		!Array.isArray(data.prepaid_monthly_cents) ||
		data.prepaid_monthly_cents.length !== 3 ||
		!data.prepaid_monthly_cents.every(
			(rate, index, rates) => integer(rate, 1, 100_000) && (index === 0 || rate < rates[index - 1])
		) ||
		!integer(data.founders_monthly_cents, 1, data.prepaid_monthly_cents[2] - 1) ||
		!integer(data.founders_minimum_tb, 1, 10_000) ||
		!integer(data.founders_limit, 1, 10_000) ||
		!integer(data.download_multiple, 1, 100) ||
		!integer(data.extra_per_gb_cents, 1, 10_000)
	)
		throw new Error('Invalid KOFRA_PREPAID_CATALOG.');

	const products = [
		{ ...capacity, minimumTb: 1, limit: null },
		{ ...founders, minimumTb: data.founders_minimum_tb, limit: data.founders_limit }
	];
	const prices = [
		...data.prepaid_monthly_cents.map((rate, index) => ({
			id: `prepaid-${index + 1}y`,
			product: products[0],
			years: index + 1,
			cents: rate * 12 * (index + 1)
		})),
		{ id: 'founders-3y', product: products[1], years: 3, cents: data.founders_monthly_cents * 36 }
	];
	const listing = {
		currency: 'usd',
		checkout_enabled: false,
		download_multiple: data.download_multiple,
		extra_per_gb: data.extra_per_gb_cents / 100,
		plans: prices.map(({ id, product, years, cents }) => ({
			id,
			label:
				product.limit === null
					? `Prepaid capacity (${years} ${years === 1 ? 'year' : 'years'})`
					: 'Founders capacity',
			amount: (cents * product.minimumTb) / 100,
			amount_per_tb: cents / 100,
			interval: 'year',
			interval_count: years,
			capacity_tb: product.minimumTb,
			minimum_capacity_tb: product.minimumTb,
			capacity_increment_tb: 1,
			minimum_monthly: null,
			first_term_amount: null,
			downloads_tb: product.minimumTb * data.download_multiple,
			founders_limit: product.limit,
			founders_spots_left: null
		}))
	};
	return { products, prices, listing };
}

const lookupKey = ({ id }) => `kofra_capacity_${id.replace('-', '_')}`;

function productFields(product) {
	return {
		id: product.id,
		name: product.name,
		'metadata[capacity_unit]': 'decimal_tb',
		'metadata[minimum_capacity_tb]': String(product.minimumTb),
		...(product.limit !== null && {
			'metadata[founders_limit]': String(product.limit),
			'metadata[founders_limit_unit]': 'account'
		})
	};
}

async function inventory(catalog, request, live) {
	const products = [];
	for (const spec of catalog.products) {
		const product = await request(`/products/${spec.id}`, 'GET');
		if (
			product &&
			(product.id !== spec.id ||
				product.livemode !== live ||
				product.name !== spec.name ||
				product.metadata?.capacity_unit !== 'decimal_tb' ||
				product.metadata?.minimum_capacity_tb !== String(spec.minimumTb) ||
				(spec.limit === null
					? product.metadata?.founders_limit !== undefined ||
						product.metadata?.founders_limit_unit !== undefined
					: product.metadata?.founders_limit !== String(spec.limit) ||
						product.metadata?.founders_limit_unit !== 'account'))
		)
			throw new Error('Existing Stripe prepaid product differs from the approved catalog.');
		products.push({ spec, product });
	}
	const prices = [];
	for (const spec of catalog.prices) {
		const key = lookupKey(spec);
		const byActivity = (active) =>
			find(request, '/prices', (item) => item.lookup_key === key, {
				active,
				'lookup_keys[0]': key
			});
		const price = (await byActivity('true')) ?? (await byActivity('false'));
		if (
			price &&
			(!/^price_[A-Za-z0-9_]+$/.test(price.id) ||
				price.livemode !== live ||
				price.product !== spec.product.id ||
				price.currency !== 'usd' ||
				price.tax_behavior !== 'exclusive' ||
				price.billing_scheme !== 'per_unit' ||
				price.transform_quantity != null ||
				price.unit_amount !== spec.cents ||
				Number(price.unit_amount_decimal) !== spec.cents ||
				price.recurring?.interval !== 'year' ||
				price.recurring?.interval_count !== spec.years ||
				price.recurring?.usage_type !== 'licensed' ||
				price.recurring?.meter != null)
		)
			throw new Error('Existing Stripe prepaid price differs from the approved catalog.');
		prices.push({ spec, price });
	}
	return { products, prices };
}

export async function stripePrepaidCatalog(catalog, { request, account, live, action }) {
	const current = await request('/account', 'GET');
	if (current?.id !== account) throw new Error('Stripe account differs from STRIPE_ACCOUNT_ID.');
	const before = await inventory(catalog, request, live);
	const setActive = (path, active) => request(path, 'POST', { active }, randomUUID());
	if (action === 'provision') {
		for (const { spec, product } of before.products) {
			if (product === null) await request('/products', 'POST', productFields(spec));
			else if (product.active !== true) await setActive(`/products/${product.id}`, 'true');
		}
		for (const { spec, price } of before.prices) {
			if (price === undefined) {
				await request('/prices', 'POST', {
					product: spec.product.id,
					currency: 'usd',
					lookup_key: lookupKey(spec),
					tax_behavior: 'exclusive',
					unit_amount: String(spec.cents),
					'recurring[interval]': 'year',
					'recurring[interval_count]': String(spec.years),
					'recurring[usage_type]': 'licensed'
				});
			} else if (price.active !== true) await setActive(`/prices/${price.id}`, 'true');
		}
	} else if (action === 'archive') {
		for (const { price } of before.prices) {
			if (price?.active === true) await setActive(`/prices/${price.id}`, 'false');
		}
		for (const { product } of before.products) {
			if (product?.active === true) await setActive(`/products/${product.id}`, 'false');
		}
	}
	const { products, prices } =
		action === 'verify' ? before : await inventory(catalog, request, live);
	const objects = [...products.map(({ product }) => product), ...prices.map(({ price }) => price)];
	if (action === 'archive') {
		if (objects.some((object) => object?.active === true))
			throw new Error('Stripe prepaid catalog archive failed.');
		return;
	}
	if (!objects.every((object) => object?.active === true))
		throw new Error('Stripe prepaid catalog is incomplete.');
	return catalog.listing;
}

async function main([action, target], env) {
	if (
		!['provision', 'verify', 'archive'].includes(action) ||
		!['staging', 'production'].includes(target)
	) {
		throw new Error('Use provision, verify or archive with staging or production.');
	}
	const live = target === 'production';
	const key = env.STRIPE_PREPAID_CATALOG_KEY;
	const account = env.STRIPE_ACCOUNT_ID;
	const keyPattern = live ? /^rk_live_[A-Za-z0-9]{10,100}$/ : /^(sk|rk)_test_[A-Za-z0-9]{10,100}$/;
	if (!keyPattern.test(key ?? '') || !/^acct_[A-Za-z0-9]+$/.test(account ?? '')) {
		throw new Error('Set STRIPE_ACCOUNT_ID and a mode-specific STRIPE_PREPAID_CATALOG_KEY.');
	}
	const catalog = prepaidCatalog(env.KOFRA_PREPAID_CATALOG);
	const listing = await stripePrepaidCatalog(catalog, {
		request: stripe(key),
		account,
		live,
		action
	});
	if (listing) process.stdout.write(`${JSON.stringify(listing)}\n`);
}

if (process.argv[1] && pathToFileURL(process.argv[1]).href === import.meta.url) {
	try {
		await main(process.argv.slice(2), process.env);
	} catch (error) {
		const message =
			error.constructor === Error && !error.code
				? error.message
				: 'Stripe prepaid catalog operation failed.';
		process.stderr.write(`${message}\n`);
		process.exitCode = 1;
	}
}
