import { consoleHasOpenSignup, signupConfig } from '../tools/release/signup.mjs';
import { billingDefaults, billingSettings, billingTerms } from './fixtures/billing.mjs';
import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import {
	mkdirSync,
	mkdtempSync,
	readFileSync,
	readdirSync,
	realpathSync,
	rmSync,
	writeFileSync
} from 'node:fs';
import { tmpdir } from 'node:os';
import { join, relative } from 'node:path';
import { test } from 'node:test';
import { fileURLToPath } from 'node:url';

const script = fileURLToPath(new URL('../tools/release/deploy.mjs', import.meta.url));

test('private deployment settings use masked GitHub secret values', () => {
	const workflow = readFileSync(
		new URL('../.github/workflows/deploy-production.yml', import.meta.url),
		'utf8'
	);
	for (const setting of [
		'API_WORKER',
		'CONSOLE_WORKER',
		'KOFRA_WEB_ANALYTICS_TOKEN',
		'D1_DATABASE_NAME',
		'D1_DATABASE_ID',
		'STORAGE_SERVICE',
		'STORAGE_ENTRYPOINT',
		'MAIL_FROM',
		'SELLER_ADDRESS',
		'SELLER_JURISDICTION',
		'PRIVACY_EMAIL',
		'DMCA_AGENT',
		'COST_TELEMETRY_SCOPE',
		'COST_TELEMETRY_ANALYTICS_TOKEN',
		'SPEND_ALERT_OWNER_EMAIL',
		'SPEND_COLLECTED_REVENUE_MTD',
		'BILLING_ALLOWED_ACCOUNTS',
		'STRIPE_SECRET_KEY',
		'STRIPE_WEBHOOK_SECRET',
		'TURNSTILE_SECRET',
		'TOKEN_CANARY_CONFIG',
		'CONSOLE_SMOKE_WORKSPACE',
		'OPERATOR_TOKEN_SHA256'
	]) {
		assert.ok(workflow.includes(setting + ': ${{ secrets.' + setting + ' }}'), setting);
	}
});

const smokeWorkspace = `ws_${'a'.repeat(26)}`;
const telemetryToken = 'test-analytics-token-value';
const telemetryScope = {
	accountId: 'a'.repeat(32),
	apiWorker: 'test-api',
	consoleWorker: 'test-console',
	storageWorker: 'test-storage',
	databaseId: '00000000-0000-0000-0000-000000000000',
	safetyBucket: 'test-safety',
	cacheBucket: 'test-cache',
	queues: ['b'.repeat(32)],
	permitGate: 'c'.repeat(32),
	analyticsDataset: 'test_requests',
	hyperdrive: ['d'.repeat(32)],
	planetScaleUsdPerMonth: 28,
	storageBackendUsdPerMonth: 10
};
const enableTelemetry = {
	COST_TELEMETRY_ENABLED: 'true',
	COST_TELEMETRY_SCOPE: JSON.stringify(telemetryScope),
	COST_TELEMETRY_ANALYTICS_TOKEN: telemetryToken
};
const spendAlertOff = { SPEND_ALERT_OWNER_EMAIL: 'off', SPEND_COLLECTED_REVENUE_MTD: 'off' };
const spendAlertRevenue = { month: '2026-01', until: '2026-01-10', collectedCents: 500 };
const spendAlertFixture = {
	SPEND_ALERT_OWNER_EMAIL: `ops${'@'}example.com`,
	SPEND_COLLECTED_REVENUE_MTD: JSON.stringify(spendAlertRevenue)
};

const sellerFixture = {
	SELLER_LEGAL_NAME: 'Fixture Seller',
	SELLER_ADDRESS: 'Fixture address',
	SUPPORT_EMAIL: `team${'@'}release-fixture.kofra.app`,
	SELLER_JURISDICTION: 'Fixture jurisdiction'
};
const storageFixture = {
	STORAGE_SERVICE: 'test-storage',
	STORAGE_ENTRYPOINT: 'Management',
	STORAGE_MGMT_TOKEN: 'd'.repeat(64),
	STORAGE_MGMT_TOKEN_CONFIRMED: 'e'.repeat(64)
};

// Stands in for the built Worker. Its verdicts are fixed, and it refuses the last
// host although it is valid, so only a release that asks the Worker gets them right.
// It names a refused setting after its answer, because a log line can arrive late.
const refusedByWorker = [
	'https://xn--a.example',
	'https://xn--q-ueb39q.example',
	'https://xn--a-ccb52s.example',
	'https://xn--fiqs8s.example'
];
const failsInWorker = 'https://xn--p1ai.example';
const workerFixture = `export default {
	fetch(_request, env, ctx) {
		const origins = ['CONSOLE_ORIGIN', 'S3_ENDPOINT'];
		const refused =
			['CURSOR_KEY', 'SELLER_LEGAL_NAME'].find((name) => !env[name]) ??
			origins.find((name) => ${JSON.stringify(refusedByWorker)}.includes(env[name]));
		if (refused)
			ctx.waitUntil(
				scheduler.wait(50).then(() => console.error('config: refused setting ' + refused))
			);
		const failed = refused || origins.some((name) => env[name] === '${failsInWorker}');
		return new Response(null, { status: failed ? 500 : 401 });
	}
};`;

function release(
	t,
	target,
	schema,
	settings = {},
	telemetryApplied = false,
	{
		previousCanaryRows = [],
		canaryRows = [{ state: 'done', status: 204, body_size: 0 }],
		consoleObservability,
		consoleScript = 'export const inviteOnly = true;',
		consoleChunks = [],
		auditRetentionApplied = false,
		billingApplied = true,
		unrelatedMigration = false,
		auditIndexNames = [
			'api_audit_client_data_by_time',
			'account_security_events_client_data_by_time'
		],
		seller = sellerFixture,
		snapshot = '{"bookmark":"test-bookmark"}'
	} = {}
) {
	const dir = mkdtempSync(join(tmpdir(), 'kofra-release-'));
	t.after(() => rmSync(dir, { recursive: true }));
	const wrangler = 'workers/kofra-api/node_modules/.bin/wrangler';
	mkdirSync(join(dir, 'migrations'), { recursive: true });
	mkdirSync(join(dir, 'migrations/pending/cost-telemetry'), { recursive: true });
	mkdirSync(join(dir, 'migrations/pending/signup-legal'), { recursive: true });
	mkdirSync(join(dir, 'migrations/pending/audit-retention'), { recursive: true });
	writeFileSync(
		join(dir, 'migrations/pending/audit-retention/0009_audit_client_data_retention.sql'),
		'-- fixture\n'
	);
	writeFileSync(
		join(dir, 'migrations/pending/signup-legal/0008_signup_legal_version.sql'),
		'-- fixture\n'
	);

	mkdirSync(join(dir, 'release-bundle/api'), { recursive: true });
	mkdirSync(join(dir, 'release-bundle/billing-policy'), { recursive: true });
	writeFileSync(
		join(dir, 'release-bundle/billing-policy/defaults.json'),
		JSON.stringify(billingDefaults)
	);
	writeFileSync(
		join(dir, 'release-bundle/billing-policy/terms.json'),
		JSON.stringify(billingTerms)
	);
	writeFileSync(
		join(dir, 'release-bundle/billing-policy/seller-defaults.json'),
		JSON.stringify({
			SELLER_LEGAL_NAME: seller.SELLER_LEGAL_NAME,
			SUPPORT_EMAIL: seller.SUPPORT_EMAIL
		})
	);
	mkdirSync(join(dir, 'release-bundle/console/worker/chunks'), { recursive: true });
	mkdirSync(join(dir, 'workers/kofra-api/node_modules/.bin'), { recursive: true });
	writeFileSync(join(dir, 'commands'), '');
	writeFileSync(join(dir, 'release-bundle/api/entry.mjs'), workerFixture);
	writeFileSync(join(dir, 'release-bundle/console/worker/index.js'), consoleScript);
	for (const [index, chunk] of consoleChunks.entries())
		writeFileSync(join(dir, `release-bundle/console/worker/chunks/${index}.js`), chunk);
	writeFileSync(join(dir, 'migrations/0001_fixture.sql'), '-- fixture\n');
	for (const file of ['0006_billing.sql', '0010_funnel_first_put.sql'])
		writeFileSync(join(dir, 'migrations', file), '-- billing fixture\n');
	if (unrelatedMigration)
		writeFileSync(join(dir, 'migrations/0011_other.sql'), '-- another fixture\n');
	writeFileSync(
		join(dir, 'migrations/pending/cost-telemetry/0007_cost_telemetry.sql'),
		readFileSync(
			new URL('../migrations/pending/cost-telemetry/0007_cost_telemetry.sql', import.meta.url)
		)
	);
	writeFileSync(
		join(dir, 'release-bundle/console/worker/wrangler.json'),
		JSON.stringify({
			main: 'index.js',
			routes: [{ pattern: 'untrusted.example.com' }],
			observability: consoleObservability
		})
	);
	writeFileSync(
		join(dir, 'mock-fetch.mjs'),
		`import { existsSync, readFileSync } from 'node:fs';
    const timer = globalThis.setTimeout;
    globalThis.setTimeout = (fn, _delay, ...args) => timer(fn, 0, ...args);
    globalThis.fetch = async (_url, { body }) => {
      const { sql, params } = JSON.parse(body);
      if (sql.includes('api_idempotency')) {
        const { workspace, run } = JSON.parse(process.env.TOKEN_CANARY_CONFIG);
        if (params[0] !== workspace || params[1] !== 'release-token-canary:' + run)
          throw new Error('Canary readback did not use the exact configured key');
        if (params.length === 2)
          return Response.json({ success: true, result: [{ success: true, results: ${JSON.stringify(previousCanaryRows)} }] });
        const upload = JSON.parse(readFileSync('uploaded-secrets', 'utf8'));
        const { deployment } = JSON.parse(upload.TOKEN_CANARY_CONFIG);
        if (params.length !== 3 || !sql.includes('hex(fingerprint) = ?') || params[2] !== Buffer.from(deployment).toString('hex').toUpperCase())
          throw new Error('Canary readback did not use the deployed fingerprint');
        return Response.json({ success: true, result: [{ success: true, results: ${JSON.stringify(canaryRows)} }] });
      }
      if (sql.includes('pragma_table_info'))
        return Response.json({ success: true, result: [{ success: true, results: existsSync('signup-legal-applied') ? [{ name: 'legal_version' }] : [] }] });
      const auditRetentionApplied = ${auditRetentionApplied} || existsSync('audit-retention-applied');
      if (sql.includes('api_audit_client_data_by_time'))
        return Response.json({ success: true, result: [{ success: true, results: auditRetentionApplied ? ${JSON.stringify(auditIndexNames.map((name) => ({ name })))} : [] }] });
      const results = sql.includes('sqlite_schema')
        ? ${JSON.stringify(schema)}
        : [{ name: '0001_fixture.sql' }];
      if (sql.includes('d1_migrations') && (${telemetryApplied} || existsSync('telemetry-applied')))
        results.push({ name: '0007_cost_telemetry.sql' });
      if (sql.includes('d1_migrations') && existsSync('signup-legal-applied'))
        results.push({ name: '0008_signup_legal_version.sql' });
      if (sql.includes('d1_migrations') && auditRetentionApplied)
        results.push({ name: '0009_audit_client_data_retention.sql' });
      if (sql.includes('d1_migrations') && (${billingApplied} || existsSync('billing-applied')))
        results.push({ name: '0006_billing.sql' }, { name: '0010_funnel_first_put.sql' });
      return Response.json({ success: true, result: [{ success: true, results }] });
    };`
	);
	writeFileSync(
		join(dir, wrangler),
		`#!/bin/sh
printf '%s\\n' "$*" >> commands
if [ "$1 $2 $3" = 'd1 migrations apply' ] && case "$*" in *wrangler.telemetry-schema.json*) true;; *) false;; esac; then
  touch telemetry-applied
fi
if [ "$1 $2 $3" = 'd1 migrations apply' ] && case "$*" in *wrangler.signup-legal-schema.json*) true;; *) false;; esac; then
  touch signup-legal-applied
fi
if [ "$1 $2 $3" = 'd1 migrations apply' ] && case "$*" in *wrangler.audit-retention-schema.json*) true;; *) false;; esac; then
  touch audit-retention-applied
fi
if [ "$1 $2 $3" = 'd1 migrations apply' ] && case "$*" in *wrangler.billing-schema.json*|*api/wrangler.release.json*) true;; *) false;; esac; then
  touch billing-applied
fi

if [ "$1" = deploy ] && [ "$5" = --secrets-file ]; then
  test "$6" = /dev/stdin || exit 1
  cat "$6" > uploaded-secrets
  cat uploaded-secrets
  cat uploaded-secrets >&2
  # One line per upload, in order, for tests that compare the Workers.
  tr -d '\\n' < uploaded-secrets >> uploaded-secrets-each
  echo >> uploaded-secrets-each
fi
if [ "$1" = secret ]; then
  put=$(mktemp -d put-secret-XXXXXX) || exit 1
  printf %s "$5" > "$put/config"
  printf %s "$3" > "$put/name"
  tee "$put/value"
fi
if [ "$1 $2 $3" = 'd1 time-travel info' ]; then printf '%s\\n' '${snapshot}'; fi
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
			GITHUB_SHA: 'd'.repeat(40),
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
			SELLER_ADDRESS: seller.SELLER_ADDRESS,
			SELLER_JURISDICTION: seller.SELLER_JURISDICTION,
			ACCOUNT_SECRET_KEY: 'a'.repeat(64),
			ASSERTION_KEY: 'b'.repeat(64),
			CURSOR_KEY: 'c'.repeat(64),
			...(target === 'production' && storageFixture),
			...settings
		}
	});
	const config = (path) => JSON.parse(readFileSync(join(dir, 'release-bundle', path), 'utf8'));
	const commands = () => readFileSync(join(dir, 'commands'), 'utf8');
	const readEachUpload = () =>
		readFileSync(join(dir, 'uploaded-secrets-each'), 'utf8')
			.trim()
			.split('\n')
			.map((line) => JSON.parse(line));
	return {
		result,
		commands,
		get api() {
			return config('api/wrangler.release.json');
		},
		get console() {
			return config('console/worker/wrangler.release.json');
		},
		get schemaConfig() {
			return config('api/wrangler.telemetry-schema.json');
		},
		billingSchemaFiles: () =>
			readdirSync(config('api/wrangler.billing-schema.json').d1_databases[0].migrations_dir).sort(),
		readUploadedSecrets: () => JSON.parse(readFileSync(join(dir, 'uploaded-secrets'), 'utf8')),
		readEachUpload,
		readDeploys: () => {
			const uploads = readEachUpload();
			return commands()
				.split('\n')
				.filter((line) => line.startsWith('deploy '))
				.map((line) => [
					relative(realpathSync(dir), line.split(' --config ')[1]),
					line.includes('--secrets-file') ? uploads.shift() : null
				])
				.sort();
		},
		readPutSecrets: () =>
			readdirSync(dir)
				.filter((entry) => entry.startsWith('put-secret-'))
				.map((entry) => {
					const read = (file) => readFileSync(join(dir, entry, file), 'utf8');
					return [relative(realpathSync(dir), read('config')), read('name'), read('value')];
				})
				.sort()
	};
}

test('the protected release keeps console download links off unless explicitly enabled', (t) => {
	const workflow = readFileSync(
		new URL('../.github/workflows/deploy-production.yml', import.meta.url),
		'utf8'
	);
	assert.ok(workflow.includes('CONSOLE_DOWNLOAD_LINKS: ${{ vars.CONSOLE_DOWNLOAD_LINKS }}'));

	for (const value of [undefined, 'false', 'true']) {
		const settings = value === undefined ? {} : { CONSOLE_DOWNLOAD_LINKS: value };
		const { result, api, console } = release(t, 'production', [], settings);
		assert.equal(result.status, 0, result.stderr);
		assert.equal(api.vars.CONSOLE_DOWNLOAD_LINKS, undefined);
		assert.equal(console.vars.CONSOLE_DOWNLOAD_LINKS, value ?? 'false');
	}
});

test('console download links require a valid flag and a storage management binding', (t) => {
	const invalid = release(t, 'production', [], { CONSOLE_DOWNLOAD_LINKS: 'on' });
	assert.notEqual(invalid.result.status, 0);
	assert.match(invalid.result.stderr, /Invalid setting CONSOLE_DOWNLOAD_LINKS/);
	const stub = release(t, 'staging', [], { CONSOLE_DOWNLOAD_LINKS: 'true' });
	assert.notEqual(stub.result.status, 0);
	assert.match(stub.result.stderr, /Console download links require a storage management binding/);
});

test('only the console receives the Web Analytics token', (t) => {
	const token = 'f'.repeat(32);
	const { result, commands, readEachUpload } = release(t, 'staging', [], {
		KOFRA_WEB_ANALYTICS_TOKEN: token
	});
	assert.equal(result.status, 0, result.stderr);
	const secretUploads = commands()
		.split('\n')
		.filter((line) => line.includes('--secrets-file'));
	assert.equal(secretUploads.length, 2);
	assert.match(secretUploads[0], /api\/wrangler\.release\.json$/);
	assert.match(secretUploads[1], /console\/worker\/wrangler\.release\.json$/);
	assert.deepEqual(readEachUpload(), [
		{ ...sellerFixture, ...spendAlertOff, OPERATOR_TOKEN_SHA256: 'off' },
		{ KOFRA_WEB_ANALYTICS_TOKEN: token }
	]);
	assert.ok(!result.stdout.includes(token));
	assert.ok(!result.stderr.includes(token));
});

test('the release requires seller identity and supplies it to the API even with billing off', (t) => {
	const valid = release(t, 'production', existingSchema, {
		KOFRA_WEB_ANALYTICS_TOKEN: 'a'.repeat(32)
	});
	assert.equal(valid.result.status, 0, valid.result.stderr);
	assert.equal(valid.api.vars.BILLING_ENABLED, 'false');
	const [apiSecrets, consoleSecrets] = valid.readEachUpload();
	for (const [key, value] of Object.entries(sellerFixture)) {
		assert.equal(apiSecrets[key], value);
		assert.equal(consoleSecrets[key], undefined);
	}
	const rejected = release(t, 'production', existingSchema, {}, false, {
		seller: { ...sellerFixture, SELLER_LEGAL_NAME: '' }
	});
	assert.equal(rejected.result.status, 1);
	assert.match(rejected.result.stderr, /SELLER_LEGAL_NAME/);
	const missingAddress = release(t, 'production', existingSchema, { SELLER_ADDRESS: '' });
	assert.equal(missingAddress.result.status, 1);
	assert.match(missingAddress.result.stderr, /SELLER_ADDRESS/);
	const mismatchedName = release(t, 'production', existingSchema, {
		SELLER_LEGAL_NAME: 'Another Seller'
	});
	assert.equal(mismatchedName.result.status, 1);
	assert.match(mismatchedName.result.stderr, /SELLER_LEGAL_NAME differs/);
});

test('billing-enabled deployment requires an explicit seller name even with a bundled default', (t) => {
	const result = release(t, 'staging', existingSchema, {
		BILLING_ENABLED: 'true',
		SELLER_LEGAL_NAME: ''
	}).result;
	assert.equal(result.status, 1);
	assert.match(result.stderr, /SELLER_LEGAL_NAME/);
});

test('production deploys the current Stripe credentials and owner list with the billing flag', (t) => {
	const secrets = {
		BILLING_ALLOWED_ACCOUNTS: smokeWorkspace,
		STRIPE_SECRET_KEY: `rk_live_${'x'.repeat(12)}`,
		STRIPE_WEBHOOK_SECRET: billingSettings.STRIPE_WEBHOOK_SECRET
	};
	const settings = {
		...billingSettings,
		SELLER_LEGAL_NAME: sellerFixture.SELLER_LEGAL_NAME,
		BACKUP_PURGE_DAYS: '30',
		PUBLIC_API_HOST: 'api.kofra.app',
		...secrets
	};
	const enabled = release(t, 'production', existingSchema, settings);
	assert.equal(enabled.result.status, 0, enabled.result.stderr);
	assert.equal(enabled.api.vars.BILLING_ENABLED, 'true');
	for (const [name, value] of Object.entries(secrets)) {
		assert.equal(enabled.readEachUpload()[0][name], value);
		assert.ok(!enabled.commands().includes(`secret put ${name}`));
		assert.ok(!enabled.result.stdout.includes(value));
		assert.ok(!enabled.result.stderr.includes(value));
	}

	const paused = release(t, 'production', existingSchema, {
		...settings,
		BILLING_ALLOWED_ACCOUNTS: ''
	});
	assert.equal(paused.result.status, 0, paused.result.stderr);
	assert.equal(paused.readEachUpload()[0].BILLING_ALLOWED_ACCOUNTS, 'off');
});

test('protected seller and legal contact fields reject placeholders or malformed input', (t) => {
	for (const [key, value] of [
		['SELLER_ADDRESS', '[SELLER ADDRESS]'],
		['SELLER_JURISDICTION', 'TBD'],
		['PRIVACY_EMAIL', 'two@@example.com'],
		['PRIVACY_EMAIL', 'privacy@example.com'],
		['DMCA_AGENT', '{COMPANY_ADDRESS}'],
		['DMCA_AGENT', 'Fixture Seller, Fixture address, agent@example.org']
	]) {
		const rejected = release(t, 'production', existingSchema, { [key]: value });
		assert.equal(rejected.result.status, 1);
		assert.match(rejected.result.stderr, new RegExp(key));
	}
	for (const domain of [
		'example.com',
		'example.io',
		'seller.invalid',
		'company.example',
		'kofra.test',
		'x.localhost',
		'mail.local'
	]) {
		const email = `team@${domain}`;
		const reported = release(t, 'production', existingSchema, {}, false, {
			seller: { ...sellerFixture, SUPPORT_EMAIL: email }
		});
		assert.equal(reported.result.status, 1);
		assert.match(reported.result.stderr, /SUPPORT_EMAIL/);
		for (const [key, value] of [
			['PRIVACY_EMAIL', email],
			['DMCA_AGENT', `Fixture Seller, Fixture address, ${email}`]
		]) {
			const rejected = release(t, 'production', existingSchema, { [key]: value });
			assert.equal(rejected.result.status, 1);
			assert.match(rejected.result.stderr, new RegExp(key));
		}
	}
});

test('production snapshots an empty database before migrating and deploys private bindings', (t) => {
	const { result, commands, api, console } = release(t, 'production', []);
	assert.equal(result.status, 0, result.stderr);
	assert.match(commands(), /^d1 time-travel info[^\n]*\n(?:d1 migrations apply[^\n]*\n){4}deploy/m);
	assert.equal(api.workers_dev, false);
	assert.equal(api.preview_urls, false);
	assert.deepEqual(api.routes, []);
	assert.equal(api.vars.PUBLIC_API_HOST, '');
	assert.equal(api.vars.TOKEN_CANARY_ENABLED, 'false');
	assert.equal(console.workers_dev, false);
	assert.equal(console.preview_urls, false);
	assert.deepEqual(api.observability, {
		enabled: false,
		redact_query_string: true,
		issues: { enabled: true }
	});
	assert.deepEqual(console.observability, { enabled: false, redact_query_string: true });
	assert.deepEqual(api.analytics_engine_datasets, [
		{ binding: 'WORKER_ERRORS', dataset: 'kofra_api_errors_production' },
		{ binding: 'FUNNEL', dataset: 'kofra_funnel_production' }
	]);
	assert.equal(api.vars.SELF_SERVE_ENABLED, 'false');
	assert.equal(console.vars.SELF_SERVE, 'off');
	assert.deepEqual(console.analytics_engine_datasets, [
		{ binding: 'WORKER_ERRORS', dataset: 'kofra_console_errors_production' }
	]);
	assert.equal('routes' in console, false);
	assert.deepEqual(api.services, [
		{ binding: 'STORAGE_MGMT', service: 'test-storage', entrypoint: 'Management' }
	]);
	assert.deepEqual(
		console.services
			.filter(({ binding }) => binding !== 'LEGAL_SITE')
			.map(({ entrypoint }) => entrypoint),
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

test('the checked-in Worker config is local only and the local secrets file is git-ignored', () => {
	const toml = readFileSync(new URL('../workers/kofra-api/wrangler.toml', import.meta.url), 'utf8');
	assert.match(toml, /^workers_dev = false$/m);
	assert.match(toml, /^preview_urls = false$/m);
	assert.match(toml, /^KOFRA_ENV = "local"$/m);
	assert.doesNotMatch(toml, /^\s*(?:routes?\s*=|\[\[routes\]\]|\[build\])/m);
	assert.doesNotMatch(toml, /custom_domain|zone_name|zone_id/);
	const ignored = spawnSync('git', ['check-ignore', '-q', 'workers/kofra-api/.dev.vars'], {
		cwd: fileURLToPath(new URL('..', import.meta.url))
	});
	assert.equal(ignored.status, 0, '.dev.vars holds the local secrets and is never committed');
});

test('release binds isolated outbound requests and keeps API traces off by default', (t) => {
	const consoleObservability = {
		enabled: true,
		head_sampling_rate: 1,
		redact_query_string: true,
		logs: { enabled: true, invocation_logs: false },
		traces: { enabled: true }
	};
	for (const target of ['staging', 'production']) {
		const { result, api, console } = release(
			t,
			target,
			[],
			{ WORKERS_OBSERVABILITY_ENABLED: 'true' },
			false,
			{ consoleObservability }
		);
		assert.equal(result.status, 0, result.stderr);
		assert.equal(api.vars.BREACH_CHECK, 'on');
		assert.deepEqual(api.worker_loaders, [{ binding: 'PRIVATE_FETCH' }]);
		assert.deepEqual(api.version_metadata, { binding: 'API_VERSION' });
		assert.deepEqual(api.observability, {
			enabled: true,
			redact_query_string: true,
			...(target === 'production' && { issues: { enabled: true } }),
			logs: { enabled: true, invocation_logs: false, head_sampling_rate: 1 },
			traces: { enabled: false }
		});
		assert.deepEqual(console.observability, consoleObservability);
	}
});

test('release enables API traces only with an explicit opt-in and observability enabled', (t) => {
	for (const target of ['staging', 'production']) {
		const { result, api } = release(t, target, [], {
			WORKERS_OBSERVABILITY_ENABLED: 'true',
			WORKERS_API_TRACES_ENABLED: 'true'
		});
		assert.equal(result.status, 0, result.stderr);
		assert.deepEqual(api.worker_loaders, [{ binding: 'PRIVATE_FETCH' }]);
		assert.deepEqual(api.observability.traces, {
			enabled: true,
			head_sampling_rate: 1
		});
	}
	const { result } = release(t, 'production', [], { WORKERS_API_TRACES_ENABLED: 'true' });
	assert.notEqual(result.status, 0);
	assert.match(result.stderr, /API Traces require WORKERS_OBSERVABILITY_ENABLED/);
});

test('release leaves console observability off without URL redaction and invocation log suppression', (t) => {
	for (const consoleObservability of [
		{ enabled: true, logs: { invocation_logs: false } },
		{ enabled: true, redact_query_string: true, logs: { invocation_logs: true } },
		{ enabled: true, redact_query_string: true }
	]) {
		const { result, console } = release(
			t,
			'staging',
			[],
			{ WORKERS_OBSERVABILITY_ENABLED: 'true' },
			false,
			{ consoleObservability }
		);
		assert.equal(result.status, 0, result.stderr);
		assert.deepEqual(console.observability, { enabled: false, redact_query_string: true });
	}
});

test('a configured token canary is armed only on the API with a masked subject', (t) => {
	const config = JSON.stringify({
		workspace: smokeWorkspace,
		owner: `usr_${'b'.repeat(26)}`,
		run: 'c'.repeat(32),
		until_ms: Date.now() + 300_000
	});
	const { result, api, console, commands, readUploadedSecrets } = release(t, 'staging', [], {
		PUBLIC_API_HOST: 'api-staging.kofra.app',
		CONSOLE_SMOKE_WORKSPACE: smokeWorkspace,
		TOKEN_CANARY_CONFIG: config
	});
	assert.equal(result.status, 0, result.stderr);
	assert.equal(api.vars.TOKEN_CANARY_ENABLED, 'true');
	assert.equal(console.vars.TOKEN_CANARY_ENABLED, undefined);
	const { deployment, ...subject } = JSON.parse(readUploadedSecrets().TOKEN_CANARY_CONFIG);
	assert.deepEqual(subject, JSON.parse(config));
	assert.equal(deployment.length, 32);
	assert.equal(readUploadedSecrets().CONSOLE_SMOKE_WORKSPACE, smokeWorkspace);
	assert.match(
		result.stdout,
		/Verify token canary signed read \(200\) and revoked bearer \(401\): success/
	);
	for (const output of [result.stdout, result.stderr, commands(), JSON.stringify(api)]) {
		assert.equal(output.includes('b'.repeat(26)), false);
		assert.equal(output.includes(smokeWorkspace), false);
	}
});

test('an armed release fails if the scheduled token canary did not pass', (t) => {
	const settings = {
		PUBLIC_API_HOST: 'api-staging.kofra.app',
		CONSOLE_SMOKE_WORKSPACE: smokeWorkspace,
		TOKEN_CANARY_CONFIG: JSON.stringify({
			workspace: smokeWorkspace,
			owner: `usr_${'b'.repeat(26)}`,
			run: 'c'.repeat(32),
			until_ms: Date.now() + 300_000
		})
	};
	for (const rows of [
		[],
		[{ state: 'pending', status: null, body_size: null }],
		[{ state: 'done', status: 500, body_size: 0 }]
	]) {
		const { result } = release(t, 'staging', [], settings, false, { canaryRows: rows });
		assert.equal(result.status, 1);
		assert.match(result.stderr, /Token canary did not confirm the signed read and revocation/);
	}
});

test('an armed release refuses to reuse a completed token canary run', (t) => {
	const settings = {
		PUBLIC_API_HOST: 'api-staging.kofra.app',
		CONSOLE_SMOKE_WORKSPACE: smokeWorkspace,
		TOKEN_CANARY_CONFIG: JSON.stringify({
			workspace: smokeWorkspace,
			owner: `usr_${'b'.repeat(26)}`,
			run: 'c'.repeat(32),
			until_ms: Date.now() + 300_000
		})
	};
	const { result, commands } = release(t, 'staging', [], settings, false, {
		previousCanaryRows: [{ state: 'done', status: 204, body_size: 0 }]
	});
	assert.equal(result.status, 1);
	assert.match(result.stderr, /Token canary run has already been used/);
	assert.doesNotMatch(commands(), /^deploy /m);
});

test('required console smoke and the token canary reject an unprotected workspace', (t) => {
	const { result: noFixture } = release(t, 'production', [], { CONSOLE_SMOKE_REQUIRED: 'true' });
	assert.equal(noFixture.status, 1);
	assert.match(noFixture.stderr, /The required console smoke workspace is not configured/);

	const { result: wrongFixture } = release(t, 'staging', [], {
		PUBLIC_API_HOST: 'api-staging.kofra.app',
		CONSOLE_SMOKE_WORKSPACE: `ws_${'d'.repeat(26)}`,
		TOKEN_CANARY_CONFIG: JSON.stringify({
			workspace: smokeWorkspace,
			owner: `usr_${'b'.repeat(26)}`,
			run: 'c'.repeat(32),
			until_ms: Date.now() + 300_000
		})
	});
	assert.equal(wrongFixture.status, 1);
	assert.match(
		wrongFixture.stderr,
		/The token canary must target the configured console smoke workspace/
	);
});

test('the console smoke workspace stays protected when the token canary is off', (t) => {
	const { result, api, console, readUploadedSecrets } = release(t, 'production', [], {
		CONSOLE_SMOKE_REQUIRED: 'true',
		CONSOLE_SMOKE_WORKSPACE: smokeWorkspace
	});
	assert.equal(result.status, 0, result.stderr);
	assert.equal(api.vars.TOKEN_CANARY_ENABLED, 'false');
	assert.deepEqual(readUploadedSecrets(), {
		...sellerFixture,
		...spendAlertOff,
		CONSOLE_SMOKE_WORKSPACE: smokeWorkspace,
		OPERATOR_TOKEN_SHA256: 'off'
	});
	assert.doesNotMatch(JSON.stringify({ api, console }), new RegExp(smokeWorkspace));
});

test('the release refuses an expired or incomplete token canary before deploying', (t) => {
	for (const config of [
		{ workspace: smokeWorkspace },
		{
			workspace: smokeWorkspace,
			owner: `usr_${'b'.repeat(26)}`,
			run: 'c'.repeat(32),
			until_ms: 1
		}
	]) {
		const { result } = release(t, 'staging', [], {
			PUBLIC_API_HOST: 'api-staging.kofra.app',
			TOKEN_CANARY_CONFIG: JSON.stringify(config)
		});
		assert.equal(result.status, 1);
		assert.match(result.stderr, /Invalid setting TOKEN_CANARY_CONFIG/);
	}
});

test('a configured public hostname reaches only the default API entry point', (t) => {
	for (const [target, hostname] of [
		['staging', 'api-staging.kofra.app'],
		['production', 'api.kofra.app']
	]) {
		const { result, api, console } = release(t, target, [], { PUBLIC_API_HOST: hostname });
		assert.equal(result.status, 0, result.stderr);
		assert.deepEqual(api.routes, [{ pattern: hostname, custom_domain: true }]);
		assert.equal(api.vars.PUBLIC_API_HOST, hostname);
		assert.equal('routes' in console, false);
		assert.deepEqual(
			console.services
				.filter(({ binding }) => binding !== 'LEGAL_SITE')
				.map(({ entrypoint }) => entrypoint),
			['Console', 'Console']
		);
	}
});

test('a release refuses cross-environment public API hostnames and wildcards', (t) => {
	for (const [target, hostname] of [
		['staging', 'api.kofra.app'],
		['production', 'api-staging.kofra.app'],
		['staging', '*.kofra.app']
	]) {
		const { result } = release(t, target, [], { PUBLIC_API_HOST: hostname });
		assert.equal(result.status, 1);
		assert.match(result.stderr, /PUBLIC_API_HOST must match the release environment/);
	}
});

test('a public API hostname cannot replace the console or S3', (t) => {
	for (const setting of ['CONSOLE_ORIGIN', 'S3_ENDPOINT']) {
		const { result } = release(t, 'staging', [], {
			PUBLIC_API_HOST: 'api-staging.kofra.app',
			[setting]: 'https://api-staging.kofra.app'
		});
		assert.equal(result.status, 1);
		assert.match(result.stderr, /must be a dedicated hostname/);
	}
});

test('a release refuses keys and hosts that the Worker refuses, before it changes anything', (t) => {
	const zero = '0'.repeat(64);
	const publicHost = { PUBLIC_API_HOST: 'api-staging.kofra.app' };
	for (const [name, value, settings] of [
		['ACCOUNT_SECRET_KEY', zero],
		['ASSERTION_KEY', zero],
		['CURSOR_KEY', zero],
		...['CONSOLE_ORIGIN', 'S3_ENDPOINT'].flatMap((name) => [
			[name, 'https://1.2.3.999'],
			[name, 'https://1.2.3.999', publicHost],
			...refusedByWorker.map((value, i) => [name, value, i % 2 ? publicHost : {}])
		])
	]) {
		const { result, commands } = release(t, 'staging', [], { ...settings, [name]: value });
		assert.equal(result.status, 1, `${name} ${value}`);
		assert.equal(result.stderr.trim(), `Invalid setting ${name}`);
		assert.equal(commands(), '');
	}
	for (const [CONSOLE_ORIGIN, S3_ENDPOINT, settings] of [
		['https://ab--xn--a.example.com', 'https://192.0.2.1'],
		['https://xn--bcher-kva.example', 'https://storage.xn--bcher-kva.example', publicHost],
		['https://console.xn--4dbcd', 'https://xn--bcher-kva.example']
	]) {
		const run = release(t, 'staging', [], {
			...settings,
			CONSOLE_ORIGIN,
			S3_ENDPOINT,
			CURSOR_KEY: `${'0'.repeat(63)}1`
		});
		assert.equal(run.result.status, 0, run.result.stderr);
		assert.equal(run.api.vars.CONSOLE_ORIGIN, CONSOLE_ORIGIN);
		assert.equal(run.api.vars.S3_ENDPOINT, S3_ENDPOINT);
	}
	const unexplained = release(t, 'staging', [], { S3_ENDPOINT: failsInWorker });
	assert.equal(unexplained.result.status, 1);
	assert.match(unexplained.result.stderr, /^The API Worker answered 500/);
	assert.equal(unexplained.commands(), '');
});

test('production snapshots, applies every pending migration and deploys, on an existing schema too', (t) => {
	const { result, commands, api } = release(t, 'production', [{ name: 'account_users' }]);
	assert.equal(result.status, 0, result.stderr);
	assert.match(
		commands(),
		/^d1 time-travel info[^\n]*\n(?:d1 migrations apply[^\n]*\n){4}deploy /m
	);
	assert.match(result.stdout, /Verify D1 migrations: success/);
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

const existingSchema = [{ name: 'account_users' }];

test('a provider answer that is not ours never reaches the public log', (t) => {
	const { result } = release(t, 'production', existingSchema, {}, false, {
		snapshot: 'sk_live_synthetic'
	});
	assert.equal(result.status, 1);
	assert.doesNotMatch(result.stderr, /sk_live_synthetic/);
	assert.match(result.stderr, /Release failed during configuration or a provider request/);
});

test('production applies the telemetry migration before it enables collection', (t) => {
	const { result } = release(t, 'production', existingSchema, enableTelemetry);
	assert.equal(result.status, 0, result.stderr);
	assert.match(
		result.stdout,
		/Apply cost telemetry migration: success[\s\S]*Verify cost telemetry schema: success[\s\S]*Deploy API/
	);
});

test('production applies pending billing migrations with the deploy', (t) => {
	const pending = release(t, 'production', existingSchema, {}, false, { billingApplied: false });
	assert.equal(pending.result.status, 0, pending.result.stderr);
	assert.equal(pending.api.vars.BILLING_ENABLED, 'false');
	assert.match(
		pending.commands(),
		/^d1 time-travel info[^\n]*\nd1 migrations apply[^\n]*api\/wrangler\.release\.json\n/m
	);
	assert.match(pending.result.stdout, /Verify D1 migrations: success[\s\S]*Deploy API/);

	const unrelated = release(t, 'production', existingSchema, {}, false, {
		billingApplied: false,
		unrelatedMigration: true
	});
	assert.equal(unrelated.result.status, 1);
	assert.match(unrelated.result.stderr, /D1 migrations are incomplete/);
	assert.doesNotMatch(unrelated.result.stdout, /Deploy API/);
});

for (const target of ['staging', 'production']) {
	test(`the ${target} telemetry release deploys the enabled API with its secrets`, (t) => {
		const { result, api, console, commands, readUploadedSecrets } = release(
			t,
			target,
			existingSchema,
			enableTelemetry,
			target === 'production'
		);
		assert.equal(result.status, 0, result.stderr);
		assert.equal(api.vars.COST_TELEMETRY_ENABLED, 'true');
		assert.equal(console.vars.COST_TELEMETRY_ENABLED, undefined);
		assert.deepEqual(readUploadedSecrets(), {
			...sellerFixture,
			...spendAlertOff,
			COST_TELEMETRY_SCOPE: enableTelemetry.COST_TELEMETRY_SCOPE,
			COST_TELEMETRY_ANALYTICS_TOKEN: telemetryToken,
			OPERATOR_TOKEN_SHA256: 'off'
		});
		for (const output of [result.stdout, result.stderr, commands(), JSON.stringify(api)])
			assert.equal(output.includes(telemetryToken), false);
		assert.match(commands(), /migrations apply .*wrangler\.telemetry-schema\.json/);
	});
}

test('the protected release puts spend-alert settings on the API only', (t) => {
	const settings = {
		...enableTelemetry,
		...spendAlertFixture,
		SPEND_ALERT_USD: '9.25',
		KOFRA_WEB_ANALYTICS_TOKEN: 'e'.repeat(32)
	};
	const enabled = release(t, 'production', existingSchema, settings, true);
	assert.equal(enabled.result.status, 0, enabled.result.stderr);
	assert.equal(enabled.api.vars.SPEND_ALERT_USD, '9.25');
	assert.equal(enabled.console.vars.SPEND_ALERT_USD, undefined);
	const [apiSecrets, consoleSecrets] = enabled.readEachUpload();
	for (const [name, value] of Object.entries(spendAlertFixture)) {
		assert.equal(apiSecrets[name], value);
		assert.equal(consoleSecrets[name], undefined);
		for (const output of [
			enabled.result.stdout,
			enabled.result.stderr,
			enabled.commands(),
			JSON.stringify({ api: enabled.api, console: enabled.console })
		]) {
			assert.ok(!output.includes(value));
		}
	}

	const removed = release(t, 'production', existingSchema, enableTelemetry, true);
	const disabled = release(t, 'production', existingSchema, {
		...settings,
		COST_TELEMETRY_ENABLED: 'false'
	});
	for (const run of [removed, disabled]) {
		assert.equal(run.result.status, 0, run.result.stderr);
		const [apiSecrets] = run.readEachUpload();
		for (const [name, value] of Object.entries(spendAlertOff)) {
			assert.equal(apiSecrets[name], value);
		}
		assert.equal(run.api.vars.SPEND_ALERT_USD, undefined);
	}

	const defaultLimit = release(
		t,
		'production',
		existingSchema,
		{
			...settings,
			SPEND_ALERT_USD: ''
		},
		true
	);
	assert.equal(defaultLimit.result.status, 0, defaultLimit.result.stderr);
	assert.equal(defaultLimit.api.vars.SPEND_ALERT_USD, undefined);
});

test('invalid or partial spend-alert configuration refuses deployment', (t) => {
	for (const [overrides, invalid] of [
		[{ SPEND_COLLECTED_REVENUE_MTD: '' }, 'SPEND_COLLECTED_REVENUE_MTD'],
		[{ SPEND_ALERT_OWNER_EMAIL: '' }, 'SPEND_ALERT_OWNER_EMAIL'],
		[{ SPEND_ALERT_OWNER_EMAIL: `ops${'@'}invalid` }, 'SPEND_ALERT_OWNER_EMAIL'],
		[{ MAIL_FROM: `ops${'@'}invalid` }, 'MAIL_FROM'],
		[{ SPEND_ALERT_USD: '9.250' }, 'SPEND_ALERT_USD'],
		...[
			'not json',
			'{}',
			JSON.stringify({ ...spendAlertRevenue, collectedCents: -1 }),
			JSON.stringify({ ...spendAlertRevenue, collectedCents: Number.MAX_SAFE_INTEGER + 1 }),
			JSON.stringify({ ...spendAlertRevenue, until: '2026-01-32' }),
			JSON.stringify({ ...spendAlertRevenue, until: '2026-02-02' })
		].map((revenue) => [{ SPEND_COLLECTED_REVENUE_MTD: revenue }, 'SPEND_COLLECTED_REVENUE_MTD'])
	]) {
		const refused = release(
			t,
			'production',
			existingSchema,
			{ ...enableTelemetry, ...spendAlertFixture, ...overrides },
			true
		);
		assert.equal(refused.result.status, 1);
		assert.match(refused.result.stderr, new RegExp(invalid));
		assert.equal(refused.commands(), '');
	}
});

test('the operator token hash is uploaded as a secret and checked', (t) => {
	const off = release(t, 'production', []);
	assert.equal(off.result.status, 0, off.result.stderr);
	assert.deepEqual(off.readUploadedSecrets(), {
		...sellerFixture,
		...spendAlertOff,
		OPERATOR_TOKEN_SHA256: 'off'
	});
	const hash = 'e'.repeat(64);
	const { result, api, console, commands, readUploadedSecrets } = release(t, 'production', [], {
		OPERATOR_TOKEN_SHA256: hash
	});
	assert.equal(result.status, 0, result.stderr);
	assert.deepEqual(readUploadedSecrets(), {
		...sellerFixture,
		...spendAlertOff,
		OPERATOR_TOKEN_SHA256: hash
	});
	for (const output of [result.stdout, result.stderr, commands(), JSON.stringify({ api, console })])
		assert.equal(output.includes(hash), false);
	for (const bad of ['E'.repeat(64), 'e'.repeat(63), 'not a hash']) {
		const refused = release(t, 'production', [], { OPERATOR_TOKEN_SHA256: bad });
		assert.equal(refused.result.status, 1);
		assert.match(refused.result.stderr, /Invalid setting OPERATOR_TOKEN_SHA256/);
	}
});

test('the self-serve flag needs billing and is checked', (t) => {
	const refused = release(t, 'staging', [], { SELF_SERVE_ENABLED: 'true' });
	assert.equal(refused.result.status, 1);
	assert.match(refused.result.stderr, /SELF_SERVE_ENABLED requires billing/);
	const production = release(t, 'production', existingSchema, { SELF_SERVE_ENABLED: 'true' });
	assert.equal(production.result.status, 1);
	assert.match(production.result.stderr, /Production self-serve is disabled/);
	for (const bad of ['on', 'TRUE', '1']) {
		const invalid = release(t, 'staging', [], { SELF_SERVE_ENABLED: bad });
		assert.equal(invalid.result.status, 1);
		assert.match(invalid.result.stderr, /Invalid setting SELF_SERVE_ENABLED/);
	}
	const off = release(t, 'staging', [], { SELF_SERVE_ENABLED: 'false' });
	assert.equal(off.result.status, 0, off.result.stderr);
	assert.equal(off.api.vars.SELF_SERVE_ENABLED, 'false');
	assert.equal(off.console.vars.SELF_SERVE, 'off');
});

test('open sign-up is released only with Turnstile, a daily cap and self-serve', (t) => {
	const siteKey = `0x${'A'.repeat(22)}`;
	const secret = `0x${'B'.repeat(30)}`;
	const open = {
		SIGNUP_MODE: 'open',
		TURNSTILE_SITE_KEY: siteKey,
		TURNSTILE_SECRET: secret,
		SIGNUP_DAILY_CAP: '200'
	};
	assert.deepEqual(signupConfig(open, { selfServe: true }), {
		siteKey,
		secret,
		dailyCap: '200'
	});
	assert.equal(signupConfig({}, { selfServe: true }), null);
	assert.equal(signupConfig({ ...open, SIGNUP_MODE: 'invite' }, { selfServe: false }), null);
	for (const [settings, message] of [
		[{ ...open, SIGNUP_DAILY_CAP: '' }, /SIGNUP_DAILY_CAP/],
		[{ ...open, SIGNUP_DAILY_CAP: '0' }, /SIGNUP_DAILY_CAP/],
		[{ ...open, SIGNUP_DAILY_CAP: '10001' }, /SIGNUP_DAILY_CAP/],
		[{ ...open, TURNSTILE_SECRET: '' }, /TURNSTILE_SECRET/],
		[{ ...open, TURNSTILE_SITE_KEY: 'key' }, /TURNSTILE_SITE_KEY/],
		[{ ...open, TURNSTILE_SECRET: siteKey }, /must differ/],
		[{ SIGNUP_MODE: 'public' }, /SIGNUP_MODE/],
		[{ ...open, TURNSTILE_SITE_KEY: '1x00000000000000000000AA' }, /TURNSTILE_SITE_KEY/],
		[{ ...open, TURNSTILE_SECRET: '1x0000000000000000000000000000000AA' }, /TURNSTILE_SECRET/]
	]) {
		assert.throws(() => signupConfig(settings, { selfServe: true }), message);
	}
	const bundle = mkdtempSync(join(tmpdir(), 'kofra-console-'));
	t.after(() => rmSync(bundle, { recursive: true }));
	mkdirSync(join(bundle, 'worker/chunks'), { recursive: true });
	writeFileSync(join(bundle, 'worker/chunks/a.js'), 'const form = "<form>invite only</form>";');
	assert.equal(consoleHasOpenSignup(bundle), false);
	writeFileSync(
		join(bundle, 'worker/chunks/b.js'),
		'const w = `<div class="cf-turnstile" data-sitekey="x" data-action="signup"></div>`;'
	);
	assert.equal(consoleHasOpenSignup(bundle), true);
	const longest = `0x${'K'.repeat(98)}`;
	assert.equal(
		signupConfig({ ...open, TURNSTILE_SITE_KEY: longest }, { selfServe: true }).siteKey,
		longest
	);
	assert.throws(
		() => signupConfig({ ...open, TURNSTILE_SITE_KEY: `${longest}K` }, { selfServe: true }),
		/TURNSTILE_SITE_KEY/
	);
	assert.throws(() => signupConfig(open, { selfServe: false }), /requires SELF_SERVE_ENABLED/);
	const refused = release(t, 'staging', [], open);
	assert.equal(refused.result.status, 1);
	assert.match(refused.result.stderr, /SIGNUP_MODE=open requires SELF_SERVE_ENABLED/);
	assert.ok(!refused.result.stderr.includes(secret));
	const invite = release(t, 'staging', [], { TURNSTILE_SECRET: secret, SIGNUP_DAILY_CAP: '5' });
	assert.equal(invite.result.status, 0, invite.result.stderr);
	assert.equal(invite.api.vars.SIGNUP_MODE, 'invite');
	assert.equal(invite.api.vars.SIGNUP_DAILY_CAP, undefined);
	assert.equal(invite.api.vars.MAIL_OTHERS, 'outbox');
	assert.equal(invite.console.vars.TURNSTILE_SITE_KEY, '');
	assert.equal(invite.readUploadedSecrets().TURNSTILE_SECRET, undefined);
});

const openSignupSecrets = {
	STRIPE_SECRET_KEY: `rk_test_${'x'.repeat(12)}`,
	STRIPE_WEBHOOK_SECRET: billingSettings.STRIPE_WEBHOOK_SECRET,
	TURNSTILE_SECRET: `0x${'B'.repeat(30)}`
};
const openSignupStaging = {
	...billingSettings,
	...storageFixture,
	...openSignupSecrets,
	SELLER_LEGAL_NAME: sellerFixture.SELLER_LEGAL_NAME,
	BACKUP_PURGE_DAYS: '30',
	SELF_SERVE_ENABLED: 'true',
	SIGNUP_MODE: 'open',
	SIGNUP_DAILY_CAP: '200',
	TURNSTILE_SITE_KEY: `0x${'A'.repeat(22)}`
};
const openSignupConsole =
	'export const widget = `<div class="cf-turnstile" data-action="signup"></div>`;';

const apiConfig = 'release-bundle/api/wrangler.release.json';
const consoleConfig = 'release-bundle/console/worker/wrangler.release.json';

function assertStagingTargets(stage) {
	assert.equal(stage.api.name, 'test-api');
	assert.equal(stage.console.name, 'test-console');
	assert.doesNotMatch(stage.commands(), / (?:--name|--env|-e)[ =]/);
	assert.deepEqual(
		stage.console.services.toSorted((a, b) => a.binding.localeCompare(b.binding)),
		[
			{ binding: 'ACCOUNT', service: 'test-api', entrypoint: 'Console' },
			{ binding: 'API', service: 'test-api', entrypoint: 'Console' },
			{ binding: 'LEGAL_SITE', service: 'kofra-site-staging' }
		]
	);
	assert.deepEqual(
		stage.readPutSecrets(),
		[
			[apiConfig, 'ACCOUNT_SECRET_KEY', 'a'.repeat(64)],
			[apiConfig, 'ASSERTION_KEY', 'b'.repeat(64)],
			[apiConfig, 'CURSOR_KEY', 'c'.repeat(64)],
			[apiConfig, 'MAIL_ALLOW', 'operator@example.com'],
			[apiConfig, 'STORAGE_MGMT_TOKEN', storageFixture.STORAGE_MGMT_TOKEN],
			[apiConfig, 'STORAGE_MGMT_TOKEN_CONFIRMED', storageFixture.STORAGE_MGMT_TOKEN_CONFIRMED],
			[consoleConfig, 'ASSERTION_KEY', 'b'.repeat(64)]
		].sort()
	);
}

test('staging deploys billing, self-serve and open sign-up with API-only secrets', (t) => {
	const stage = release(t, 'staging', [], openSignupStaging, false, {
		billingApplied: false,
		consoleScript: openSignupConsole
	});
	assert.equal(stage.result.status, 0);
	const { api, console } = stage;
	assert.equal(api.vars.BILLING_ENABLED, 'true');
	assert.equal(api.vars.SELF_SERVE_ENABLED, 'true');
	assert.equal(api.vars.SIGNUP_MODE, 'open');
	assert.equal(api.vars.SIGNUP_DAILY_CAP, '200');
	assert.equal(api.vars.MAIL_OTHERS, 'outbox');
	assert.equal(api.vars.STORAGE_PLANE, 'mgmt');
	assert.deepEqual(api.services, [
		{
			binding: 'STORAGE_MGMT',
			service: storageFixture.STORAGE_SERVICE,
			entrypoint: storageFixture.STORAGE_ENTRYPOINT
		}
	]);
	for (const [name, value] of Object.entries(JSON.parse(billingSettings.STRIPE_PRICE_IDS)))
		assert.equal(api.vars[name], value, name);
	assert.equal(console.vars.BILLING_ENABLED, 'true');
	assert.equal(console.vars.SELF_SERVE, 'on');
	assert.equal(console.vars.TURNSTILE_SITE_KEY, openSignupStaging.TURNSTILE_SITE_KEY);
	assert.equal(console.vars.SIGNUP_LEGAL_READY, 'true');

	const commands = stage.commands();
	assert.match(commands, /^deploy .*\/console\/worker\/wrangler\.release\.json$/m);
	const uploads = commands.split('\n').filter((line) => line.includes('--secrets-file'));
	assert.equal(uploads.length, 1);
	assert.match(
		uploads[0],
		/^deploy .*--secrets-file \/dev\/stdin .*\/api\/wrangler\.release\.json$/
	);
	const upload = stage.readUploadedSecrets();
	const exposed = [
		stage.result.stdout,
		stage.result.stderr,
		commands,
		JSON.stringify([api, console])
	];
	for (const [name, value] of Object.entries(openSignupSecrets)) {
		assert.ok(upload[name] === value, `${name} must reach the API deployment`);
		assert.ok(!commands.includes(`secret put ${name}`), `${name} must ship with the API flags`);
		assert.ok(
			exposed.every((output) => !output.includes(value)),
			`${name} must stay private`
		);
	}
	assertStagingTargets(stage);
});

test('staging with billing deploys self-serve only when its flag is on, without opening sign-up', (t) => {
	for (const [flag, consoleFlag] of [
		['true', 'on'],
		['false', 'off']
	]) {
		const stage = release(t, 'staging', [], {
			...openSignupStaging,
			SELF_SERVE_ENABLED: flag,
			SIGNUP_MODE: 'invite'
		});
		assert.equal(stage.result.status, 0, stage.result.stderr);
		const { api, console } = stage;
		assert.equal(api.vars.BILLING_ENABLED, 'true');
		assert.equal(console.vars.BILLING_ENABLED, 'true');
		assert.equal(api.vars.SELF_SERVE_ENABLED, flag);
		assert.equal(console.vars.SELF_SERVE, consoleFlag);
		assert.equal(api.vars.SIGNUP_MODE, 'invite');
		assert.equal(api.vars.SIGNUP_DAILY_CAP, undefined);
		assert.equal(console.vars.TURNSTILE_SITE_KEY, '');
		assertStagingTargets(stage);
		assert.deepEqual(stage.readDeploys(), [
			[
				apiConfig,
				{
					...sellerFixture,
					...spendAlertOff,
					OPERATOR_TOKEN_SHA256: 'off',
					BACKUP_PURGE_DAYS: openSignupStaging.BACKUP_PURGE_DAYS,
					STRIPE_SECRET_KEY: openSignupSecrets.STRIPE_SECRET_KEY,
					STRIPE_WEBHOOK_SECRET: openSignupSecrets.STRIPE_WEBHOOK_SECRET
				}
			],
			[consoleConfig, null]
		]);
	}
});

test('staging refuses open sign-up until the console bundle has the whole sign-up widget', (t) => {
	const inviteOnly = 'export const inviteOnly = true;';
	const loginWidget =
		'export const widget = `<div class="cf-turnstile" data-action="login"></div>`;';
	const signupForm = 'export const form = `<form data-action="signup"></form>`;';
	for (const [consoleScript, ...consoleChunks] of [
		[inviteOnly],
		[loginWidget],
		[signupForm],
		[loginWidget, signupForm, loginWidget]
	]) {
		const stage = release(t, 'staging', [], openSignupStaging, false, {
			consoleScript,
			consoleChunks
		});
		assert.equal(stage.result.status, 1, [consoleScript, ...consoleChunks].join('\n'));
		assert.equal(stage.commands(), '');
		for (const [name, value] of Object.entries(openSignupSecrets)) {
			assert.ok(!stage.result.stdout.includes(value), `${name} must stay out of stdout`);
			assert.ok(!stage.result.stderr.includes(value), `${name} must stay out of stderr`);
		}
		assert.match(
			stage.result.stderr,
			/SIGNUP_MODE=open requires a console bundle with the open sign-up form/
		);
	}
	const reordered =
		'export const widget = `<div data-action="signup" class="cf-turnstile"></div>`;';
	for (const [consoleScript, ...consoleChunks] of [
		[openSignupConsole],
		[loginWidget, reordered, signupForm]
	]) {
		const accepted = release(t, 'staging', [], openSignupStaging, false, {
			consoleScript,
			consoleChunks
		});
		assert.equal(accepted.result.status, 0, accepted.result.stderr);
		assert.match(accepted.commands(), /^deploy .*\/console\/worker\/wrangler\.release\.json$/m);
	}
});

test('sign-up release binds the site and applies the acceptance schema', (t) => {
	const stage = release(t, 'staging', []);
	assert.equal(stage.result.status, 0, stage.result.stderr);
	assert.equal(stage.console.vars.SIGNUP_LEGAL_READY, 'true');
	assert.ok(
		stage.console.services.some(
			(service) => service.binding === 'LEGAL_SITE' && service.service === 'kofra-site-staging'
		)
	);

	const prod = release(t, 'production', [{ name: 'account_users' }]);
	assert.equal(prod.result.status, 0, prod.result.stderr);
	assert.equal(prod.console.vars.SIGNUP_LEGAL_READY, 'true');
	assert.match(prod.commands(), /wrangler.signup-legal-schema/);
});

test('audit retention is enabled only once the migration and both indexes are in place', (t) => {
	for (const target of ['staging', 'production']) {
		const ready = release(t, target, [{ name: 'account_users' }]);
		assert.equal(ready.result.status, 0, ready.result.stderr);
		assert.equal(ready.api.vars.AUDIT_CLIENT_DATA_RETENTION_ENABLED, 'true');
		assert.match(ready.commands(), /d1 migrations apply .*wrangler.audit-retention-schema/);
		assert.match(ready.result.stdout, /Verify audit retention schema: success/);
	}
});

test('a deploy stops before the Workers when an audit index is missing', (t) => {
	const partial = release(t, 'production', [{ name: 'account_users' }], {}, false, {
		auditIndexNames: ['api_audit_client_data_by_time']
	});
	assert.equal(partial.result.status, 1);
	assert.match(partial.result.stderr, /The audit retention migration is incomplete/);
	assert.doesNotMatch(partial.commands(), /^deploy /m);
});
