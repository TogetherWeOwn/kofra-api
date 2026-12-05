import assert from 'node:assert/strict';
import { test } from 'node:test';
import { emailSpendAlert, excessSpend } from '../workers/kofra-api/cost-telemetry/spend-alert.mjs';

const report = (cost, withStorageBackend = null) => ({
	month: '2026-01',
	from: '2026-01-01',
	until: '2026-01-10',
	currency: 'USD',
	listUsd: { infrastructure: cost, infrastructureWithStorageBackend: withStorageBackend }
});
const revenue = { month: '2026-01', until: '2026-01-10', collectedCents: 10_000 };

test('warns only when month-to-date cost exceeds verified revenue by more than the limit', () => {
	assert.equal(excessSpend(report(125), revenue, 2500), null);
	assert.equal(excessSpend(report(125.01), revenue, 2500), 2501);
	assert.equal(excessSpend(report(null), revenue, 2500), null);
	assert.equal(excessSpend(report(160), null, 2500), null);
	assert.equal(excessSpend(report(160), { ...revenue, until: '2026-01-09' }, 2500), null);
});

test('includes the recurring backend fee when comparing spend with collected revenue', () => {
	assert.equal(excessSpend(report(124, 125), revenue, 2500), null);
	assert.equal(excessSpend(report(124, 125.01), revenue, 2500), 2501);
	assert.equal(excessSpend(report(124, 124), revenue, 2500), null);
	assert.equal(excessSpend(report(125.01), revenue, 2500), 2501);
	assert.equal(excessSpend(report(124, 125.01), { ...revenue, until: '2026-01-09' }, 2500), null);
});

test('uses the owner recipient and a configurable difference without changing admission', async () => {
	const messages = [];
	const env = {
		MAIL_FROM: `billing${'@'}example.com`,
		SPEND_ALERT_OWNER_EMAIL: `operator${'@'}example.com`,
		SPEND_COLLECTED_REVENUE_MTD: JSON.stringify(revenue),
		EMAIL: {
			async send(message) {
				messages.push(message);
			}
		}
	};
	assert.equal(await emailSpendAlert(env, report(125)), false);
	assert.equal(await emailSpendAlert(env, report(124, 126)), true);
	assert.equal(await emailSpendAlert({ ...env, SPEND_ALERT_USD: '50' }, report(124, 126)), false);
	assert.equal(messages.length, 1);
	assert.equal(messages[0].to, env.SPEND_ALERT_OWNER_EMAIL);
	assert.match(messages[0].text, /\$26\.00/);
});
