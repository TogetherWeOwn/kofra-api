import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import test from 'node:test';
import {
	ENTRYPOINT,
	SETTINGS,
	WORKER,
	deploySteps,
	main,
	newTokens
} from '../workers/kofra-api/test-site/dunning-storage/dunning-storage.mjs';
import { storageFake } from '../workers/kofra-api/e2e/storage.mjs';

const cloudflare = {
	CLOUDFLARE_API_TOKEN: 'synthetic-cloudflare-token',
	CLOUDFLARE_ACCOUNT_ID: 'b'.repeat(32)
};

test('the fixture is a workers.dev test site named for the sweep', () => {
	const toml = readFileSync('workers/kofra-api/test-site/dunning-storage/wrangler.toml', 'utf8');
	assert.match(toml, /^# TEST SITE ONLY/);
	assert.match(toml, new RegExp(`^name = "${WORKER}"$`, 'm'));
	assert.match(WORKER, /^ts-kofra-api-[a-z0-9]+-[a-z]+$/);
	assert.match(toml, /^workers_dev = true$/m);
	assert.match(toml, /^routes = \[\]$/m);
	assert.doesNotMatch(toml, /custom_domain|zone_name|route\s*=/);
	const worker = readFileSync('workers/kofra-api/test-site/dunning-storage/worker.mjs', 'utf8');
	assert.match(worker, new RegExp(`export class ${ENTRYPOINT} extends WorkerEntrypoint`));
	assert.match(ENTRYPOINT, /^[A-Z][A-Za-z0-9]*$/);
});

test('fixture tokens are random, distinct and only ever on stdin', async () => {
	const tokens = newTokens();
	assert.match(tokens.standard, /^[a-f0-9]{64}$/);
	assert.match(tokens.confirmed, /^[a-f0-9]{64}$/);
	assert.notEqual(tokens.standard, tokens.confirmed);
	assert.throws(() => newTokens(() => Buffer.alloc(32)), /must differ/);

	const steps = deploySteps(tokens);
	for (const step of steps) {
		assert.ok(!step.command.join(' ').includes(tokens.standard));
		assert.ok(!step.command.join(' ').includes(tokens.confirmed));
	}
	assert.deepEqual(JSON.parse(steps[0].input), {
		STORAGE_MGMT_TOKEN: tokens.standard,
		STORAGE_MGMT_TOKEN_CONFIRMED: tokens.confirmed
	});
	assert.deepEqual(
		steps.slice(1).map((step) => [step.command[3], step.input]),
		[
			['STORAGE_SERVICE', WORKER],
			['STORAGE_ENTRYPOINT', ENTRYPOINT],
			['STORAGE_MGMT_TOKEN', tokens.standard],
			['STORAGE_MGMT_TOKEN_CONFIRMED', tokens.confirmed]
		]
	);
	assert.ok(steps.slice(1).every((step) => step.command.includes('staging')));

	const ran = [];
	const lines = [];
	await main('--deploy', cloudflare, {
		run: (step) => (ran.push(step), true),
		log: (line) => lines.push(line)
	});
	assert.equal(ran.length, 5);
	const secret = JSON.parse(ran[0].input).STORAGE_MGMT_TOKEN;
	assert.ok(lines.every((line) => !line.includes(secret)));
	await assert.rejects(
		main('--deploy', {}, { run: () => true, log: () => {} }),
		/CLOUDFLARE_API_TOKEN/
	);
});

test('a failed deploy stops before the staging settings point at it', async () => {
	const ran = [];
	await assert.rejects(
		main('--deploy', cloudflare, { run: (step) => (ran.push(step.label), false), log: () => {} }),
		/1 fixture step/
	);
	assert.deepEqual(ran, ['Deploy the fixture Worker']);
});

test('unset removes the four settings and delete reads back the Worker', async () => {
	const ran = [];
	await main('--unset', {}, { run: (step) => (ran.push(step.command[3]), true), log: () => {} });
	assert.deepEqual(ran, SETTINGS);

	const lines = [];
	const gone = async (url) => {
		assert.match(String(url), new RegExp(`/workers/scripts/${WORKER}/settings$`));
		return new Response(null, { status: 404 });
	};
	await main('--delete', cloudflare, {
		run: () => true,
		fetch: gone,
		log: (line) => lines.push(line)
	});
	assert.deepEqual(lines, [
		'Delete the fixture Worker: success',
		'Read back the fixture Worker: absent (HTTP 404)'
	]);
	const present = async () => Response.json({ success: true });
	await assert.rejects(
		main('--delete', cloudflare, { run: () => true, fetch: present, log: () => {} }),
		/1 fixture step/
	);
});

test('the storage fake checks the tokens it is given', async () => {
	const tokens = newTokens();
	const fetch = storageFake(tokens);
	const usage = (token) =>
		fetch(
			new Request('https://storage.invalid/v1/tenants/t_0123456789abcdef/usage', {
				headers: { Authorization: `Bearer ${token}` }
			})
		);
	assert.equal((await usage('fixture-standard-token')).status, 403);
	const answer = await usage(tokens.standard);
	assert.equal(answer.status, 404);
	assert.equal((await answer.json()).code, 'tenant_not_found');
});
