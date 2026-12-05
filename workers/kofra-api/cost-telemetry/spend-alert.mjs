import defaults from './prices.json' with { type: 'json' };

const mailbox = /^[^\s@<>,]+@[^\s@<>,]+\.[^\s@<>,]+$/;

export function excessSpend(report, revenue, limit) {
	// If the backend fee is unknown, the covered infrastructure subtotal still
	// establishes a lower bound on spend.
	const cost = report.listUsd?.infrastructureWithStorageBackend ?? report.listUsd?.infrastructure;
	if (
		typeof cost !== 'number' ||
		!Number.isFinite(cost) ||
		cost < 0 ||
		report.currency !== 'USD' ||
		report.from !== report.month + '-01' ||
		revenue?.month !== report.month ||
		revenue?.until !== report.until ||
		!Number.isSafeInteger(revenue.collectedCents) ||
		revenue.collectedCents < 0 ||
		!Number.isSafeInteger(limit) ||
		limit < 0
	)
		return null;
	const cents = Math.round(cost * 100) - revenue.collectedCents;
	return Number.isSafeInteger(cents) && cents > limit ? cents : null;
}

export async function emailSpendAlert(env, report) {
	const recipient = env.SPEND_ALERT_OWNER_EMAIL;
	if (!mailbox.test(recipient ?? '') || !mailbox.test(env.MAIL_FROM ?? '')) return false;
	const raw = env.SPEND_ALERT_USD ?? String(defaults.SPEND_ALERT_USD);
	if (!/^\d{1,7}(?:\.\d{1,2})?$/.test(raw)) return false;
	const limit = Math.round(Number(raw) * 100);
	let revenue;
	try {
		revenue = JSON.parse(env.SPEND_COLLECTED_REVENUE_MTD ?? 'null');
	} catch {
		return false;
	}
	const over = excessSpend(report, revenue, limit);
	if (over === null) return false;
	await env.EMAIL.send({
		to: recipient,
		from: env.MAIL_FROM,
		subject: 'Kofra spend alert',
		text: `The month-to-date infrastructure estimate exceeds collected revenue by $${(over / 100).toFixed(2)} through ${report.until} UTC (exclusive).`
	});
	return true;
}
