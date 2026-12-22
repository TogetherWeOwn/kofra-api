export const billingDefaults = {
	BILLING_DATA_DELETE_ENABLED: true,
	FOUNDING_DEFAULT_YEARS: 1,
	REFUND_WINDOW_DAYS: 14,
	DUNNING_RETRY_DAYS: 14,
	READ_ONLY_BEFORE_END_DAYS: 30,
	PRICE_CHANGE_NOTICE_DAYS: 30,
	DELETION_WARNING_DAYS: [7, 1],
	DATA_RETENTION_AFTER_END_DAYS: 30,
	ANNUAL_AUTO_RENEW: true,
	RENEWAL_REMINDER_DAYS: 30,
	RENEWAL_REFUND_MODE: 'prorata_whole_months',
	TAX_INCLUSIVE_DISPLAY_REGIONS: ['EU']
};

export const billingTerms = [
	{ title: 'Fixture backups.', text: 'Backups are purged within {BACKUP_PURGE_DAYS} days.' },
	{ title: 'Fixture clause.', text: 'Fixture text.' }
];

const priceSlots = Object.fromEntries(
	['PLAN_12M', 'DOWNLOAD_OVERAGE'].flatMap((slot, i) => [
		[`STRIPE_PRICE_${slot}`, `price_exclusive_${i}`],
		[`STRIPE_PRICE_${slot}_TAX_INCLUSIVE`, `price_inclusive_${i}`]
	])
);

export const billingSettings = {
	BILLING_ENABLED: 'true',
	KOFRA_BILLING_CATALOG: JSON.stringify({
		PRICE_EXTRA_PER_GB: 0.01,
		DOWNLOAD_MULTIPLE: 2,
		PLANS: [
			{ id: 'plan', label: 'Fixed', monthly_cents: 500, capacity_tb: 1, terms: [{ months: 12 }] }
		]
	}),
	COST_VAR_PER_TB_MONTH_USD: '0',
	COST_INGEST_PER_TB_USD: '0',
	COST_DOWNLOAD_PER_GB_USD: '0',
	COST_WORKER_GET_PER_GB_USD: '0',
	COST_STRIPE_FEE_PCT: '0',
	COST_STRIPE_FEE_PER_PAYMENT_USD: '0',
	STRIPE_PRICE_IDS: JSON.stringify(priceSlots),
	STRIPE_METER_DOWNLOAD: 'mtr_fixture',
	STRIPE_PORTAL_CONFIGURATION: 'bpc_fixture',
	STRIPE_WEBHOOK_SECRET: `whsec_${'x'.repeat(12)}`
};
