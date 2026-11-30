import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import { mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { test } from 'node:test';
import { fileURLToPath } from 'node:url';

const script = fileURLToPath(new URL('../tools/release/deploy.mjs', import.meta.url));

test('private deployment settings use masked GitHub secret values', () => {
	const workflow = readFileSync(
		new URL('../.github/workflows/release.yml', import.meta.url),
		'utf8'
	);
	for (const setting of [
		'API_WORKER',
		'CONSOLE_WORKER',
		'D1_DATABASE_NAME',
		'D1_DATABASE_ID',
		'STORAGE_SERVICE',
		'STORAGE_ENTRYPOINT',
		'MAIL_FROM'
	]) {
		assert.ok(workflow.includes(setting + ': ${{ secrets.' + setting + ' }}'), setting);
	}
});

function release(t, target, schema) {
	const dir = mkdtempSync(join(tmpdir(), 'kofra-release-'));
	t.after(() => rmSync(dir, { recursive: true }));
	const wrangler = 'workers/kofra-api/node_modules/.bin/wrangler';
	mkdirSync(join(dir, 'migrations'), { recursive: true });
	mkdirSync(join(dir, 'migrations/pending/cost-telemetry'), { recursive: true });
	mkdirSync(join(dir, 'release-bundle/api'), { recursive: true });
	mkdirSync(join(dir, 'release-bundle/console/worker'), { recursive: true });
	mkdirSync(join(dir, 'workers/kofra-api/node_modules/.bin'), { recursive: true });
	writeFileSync(join(dir, 'migrations/0001_fixture.sql'), '-- fixture\n');
	writeFileSync(
		join(dir, 'migrations/pending/cost-telemetry/0007_cost_telemetry.sql'),
		readFileSync(
			new URL('../migrations/pending/cost-telemetry/0007_cost_telemetry.sql', import.meta.url)
		)
	);
	writeFileSync(
		join(dir, 'release-bundle/console/worker/wrangler.json'),
		JSON.stringify({ main: 'index.js', routes: [{ pattern: 'untrusted.example.com' }] })
	);
	writeFileSync(
		join(dir, 'mock-fetch.mjs'),
		`globalThis.fetch = async (_url, { body }) => {
      const { sql } = JSON.parse(body);
      const results = sql.includes('sqlite_schema')
        ? ${JSON.stringify(schema)}
        : [{ name: '0001_fixture.sql' }];
      return Response.json({ success: true, result: [{ success: true, results }] });
    };`
	);
	writeFileSync(
		join(dir, wrangler),
		`#!/bin/sh
printf '%s\\n' "$*" >> commands
if [ "$1" = secret ]; then cat; fi
if [ "$1 $2 $3" = 'd1 time-travel info' ]; then printf '%s\\n' '{"bookmark":"test-bookmark"}'; fi
`,
		{ mode: 0o700 }
	);
	const result = spawnSync(process.execPath, ['--import', './mock-fetch.mjs', script], {
		cwd: dir,
		encoding: 'utf8',
		env: {
			PATH: process.env.PATH,
			HOME: dir,
			TARGET: target,
			GITHUB_RUN_ID: '1',
			API_WORKER: 'test-api',
			CONSOLE_WORKER: 'test-console',
			CONSOLE_ORIGIN: 'https://console.example.com',
			CLOUDFLARE_ACCOUNT_ID: 'a'.repeat(32),
			CLOUDFLARE_API_TOKEN: 'test-provider-token',
			D1_DATABASE_NAME: 'test-d1',
			D1_DATABASE_ID: '00000000-0000-0000-0000-000000000000',
			S3_ENDPOINT: 'https://storage.example.com',
			MAIL_FROM: 'noreply@example.com',
			MAIL_ALLOW: 'operator@example.com',
			ACCOUNT_SECRET_KEY: 'a'.repeat(64),
			ASSERTION_KEY: 'b'.repeat(64),
			CURSOR_KEY: 'c'.repeat(64),
			...(target === 'production' && {
				STORAGE_SERVICE: 'test-storage',
				STORAGE_ENTRYPOINT: 'Management',
				STORAGE_MGMT_TOKEN: 'd'.repeat(64),
				STORAGE_MGMT_TOKEN_CONFIRMED: 'e'.repeat(64)
			})
		}
	});
	const config = (path) => JSON.parse(readFileSync(join(dir, 'release-bundle', path), 'utf8'));
	return {
		result,
		commands: () => readFileSync(join(dir, 'commands'), 'utf8'),
		api: config('api/wrangler.release.json'),
		console: config('console/worker/wrangler.release.json')
	};
}

test('production snapshots an empty database before migrating and deploys private bindings', (t) => {
	const { result, commands, api, console } = release(t, 'production', []);
	assert.equal(result.status, 0, result.stderr);
	assert.match(commands(), /^d1 time-travel info[^\n]*\nd1 migrations apply[^\n]*\ndeploy/m);
	assert.equal(api.workers_dev, false);
	assert.equal(api.preview_urls, false);
	assert.equal(console.workers_dev, false);
	assert.equal(console.preview_urls, false);
	assert.equal('routes' in console, false);
	assert.deepEqual(api.services, [
		{ binding: 'STORAGE_MGMT', service: 'test-storage', entrypoint: 'Management' }
	]);
	assert.deepEqual(
		console.services.map(({ entrypoint }) => entrypoint),
		['Console', 'Console']
	);
	assert.match(commands(), /secret put STORAGE_MGMT_TOKEN --config /);
	assert.match(commands(), /secret put STORAGE_MGMT_TOKEN_CONFIRMED --config /);
	for (const value of [
		'a'.repeat(64),
		'b'.repeat(64),
		'c'.repeat(64),
		'd'.repeat(64),
		'e'.repeat(64)
	]) {
		assert.equal(result.stdout.includes(value), false);
		assert.equal(result.stderr.includes(value), false);
		assert.equal(commands().includes(value), false);
		assert.equal(JSON.stringify(api).includes(value), false);
		assert.equal(JSON.stringify(console).includes(value), false);
	}
});

test('production with an applied schema ignores pending migrations and does not snapshot again', (t) => {
	const { result, commands, api } = release(t, 'production', [{ name: 'account_users' }]);
	assert.equal(result.status, 0, result.stderr);
	assert.match(commands(), /^deploy /);
	assert.doesNotMatch(commands(), /d1 (time-travel|migrations apply)/);
	assert.equal(api.vars.COST_TELEMETRY_ENABLED, undefined);
});

test('staging without a storage binding uses the stub and routes test mail to its outbox', (t) => {
	const { result, commands, api } = release(t, 'staging', []);
	assert.equal(result.status, 0, result.stderr);
	assert.match(commands(), /^d1 migrations apply /);
	assert.deepEqual(api.services, []);
	assert.equal(api.vars.STORAGE_PLANE, 'stub');
	assert.equal(api.vars.MAIL_OTHERS, 'outbox');
});
