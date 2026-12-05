import { spawnSync } from 'node:child_process';
import { randomBytes } from 'node:crypto';
import { copyFileSync, mkdirSync, readFileSync, readdirSync, writeFileSync } from 'node:fs';
import { resolve } from 'node:path';
import { parseScope } from '../../workers/kofra-api/cost-telemetry/analytics.mjs';
import {
	isSpendAlertMailbox,
	parseSpendAlertRevenue
} from '../../workers/kofra-api/cost-telemetry/spend-alert.mjs';
import {
	billingConfig,
	billingMigrationNames,
	migrationName,
	releaseSeller,
	selfServeConfig
} from './billing.mjs';
import { consoleHasOpenSignup, signupConfig } from './signup.mjs';

class ReleaseError extends Error {}

const { TARGET: target } = process.env;
const production = target === 'production';

function workerErrors(worker) {
	return [{ binding: 'WORKER_ERRORS', dataset: `kofra_${worker}_errors_${target}` }];
}

function setting(name, pattern) {
	const value = process.env[name] ?? '';
	if (!pattern.test(value)) throw new ReleaseError(`Invalid setting ${name}`);
	return value;
}

function tokenCanary(value, apiHost, schemaOnly) {
	if (!value) return null;
	let config;
	try {
		config = JSON.parse(value);
	} catch {
		throw new ReleaseError('Invalid setting TOKEN_CANARY_CONFIG');
	}
	const now = Date.now();
	if (
		!apiHost ||
		schemaOnly ||
		!config ||
		Object.keys(config).length !== 4 ||
		typeof config.workspace !== 'string' ||
		!/^ws_[a-z0-9]{26}$/.test(config.workspace) ||
		typeof config.owner !== 'string' ||
		!/^usr_[a-z0-9]{26}$/.test(config.owner) ||
		typeof config.run !== 'string' ||
		!/^[0-9a-f]{32}$/.test(config.run) ||
		!Number.isSafeInteger(config.until_ms) ||
		config.until_ms <= now ||
		config.until_ms > now + 20 * 60 * 1000
	)
		throw new ReleaseError('Invalid setting TOKEN_CANARY_CONFIG');
	return { ...config, deployment: [...randomBytes(32)] };
}

const workerName = /^[a-z0-9][a-z0-9-]{0,62}$/;
const hexKey = /^[a-f0-9]{64}$/;
const uuid = /^[a-f0-9]{8}(?:-[a-f0-9]{4}){3}-[a-f0-9]{12}$/;
const origin = /^https:\/\/[a-z0-9.-]+$/;
const publicApiHosts = { production: 'api.kofra.app', staging: 'api-staging.kofra.app' };
const mailAddress = /^[^\s<>,@]+@[^\s<>,@]+$/;
const telemetryMigration = '0007_cost_telemetry.sql';
const telemetryMigrations = resolve('migrations/pending/cost-telemetry');
const signupLegalMigration = '0008_signup_legal_version.sql';
const signupLegalMigrations = resolve('migrations/pending/signup-legal');
const auditRetentionMigration = '0009_audit_client_data_retention.sql';
const auditRetentionMigrations = resolve('migrations/pending/audit-retention');
const canaryGraceMs = 150_000;
const smokeWorkspaceId = /^ws_[0-9abcdefghjkmnpqrstvwxyz]{26}$/;

async function main() {
	if (!production && target !== 'staging') throw new ReleaseError('Invalid deployment environment');
	const telemetrySchemaOnly = setting('TELEMETRY_SCHEMA', /^(?:true|false)?$/) === 'true';
	const signupLegalSchemaOnly = setting('SIGNUP_LEGAL_SCHEMA', /^(?:true|false)?$/) === 'true';
	const auditRetentionSchemaOnly =
		setting('AUDIT_RETENTION_SCHEMA', /^(?:true|false)?$/) === 'true';
	const billingSchemaOnly = setting('BILLING_SCHEMA', /^(?:true|false)?$/) === 'true';
	const schemaOnly =
		telemetrySchemaOnly || signupLegalSchemaOnly || auditRetentionSchemaOnly || billingSchemaOnly;
	if (signupLegalSchemaOnly && (!production || telemetrySchemaOnly))
		throw new ReleaseError('The sign-up legal schema option requires its own production release');
	if (auditRetentionSchemaOnly && (!production || telemetrySchemaOnly || signupLegalSchemaOnly))
		throw new ReleaseError('The audit retention schema option requires its own production release');
	if (
		billingSchemaOnly &&
		(!production || telemetrySchemaOnly || signupLegalSchemaOnly || auditRetentionSchemaOnly)
	)
		throw new ReleaseError('The billing schema option requires its own production release');
	const telemetryFlag = setting('COST_TELEMETRY_ENABLED', /^(?:true|false)?$/);
	const telemetryEnabled = telemetryFlag === 'true';
	const observabilityEnabled =
		setting('WORKERS_OBSERVABILITY_ENABLED', /^(?:true|false)?$/) === 'true';
	const apiTracesEnabled = setting('WORKERS_API_TRACES_ENABLED', /^(?:true|false)?$/) === 'true';
	if (apiTracesEnabled && !observabilityEnabled)
		throw new ReleaseError('API Traces require WORKERS_OBSERVABILITY_ENABLED');
	const observabilityOff = { enabled: false, redact_query_string: true };
	if (telemetrySchemaOnly && (!production || telemetryEnabled))
		throw new ReleaseError('The telemetry schema release requires production with telemetry off');

	const apiName = setting('API_WORKER', workerName);
	const consoleName = setting('CONSOLE_WORKER', workerName);
	const consoleDownloads = setting('CONSOLE_DOWNLOAD_LINKS', /^(?:true|false)?$/) === 'true';
	const rumToken = setting('KOFRA_WEB_ANALYTICS_TOKEN', /^(?:[a-f0-9]{32})?$/);
	if (apiName === consoleName) throw new ReleaseError('The two Workers need different names');
	const account = setting('CLOUDFLARE_ACCOUNT_ID', /^[a-f0-9]{32}$/);
	const token = setting('CLOUDFLARE_API_TOKEN', /^[\x21-\x7e]+$/);
	const dbName = setting('D1_DATABASE_NAME', workerName);
	const dbId = setting('D1_DATABASE_ID', uuid);
	const consoleOrigin = setting('CONSOLE_ORIGIN', origin);
	const endpoint = setting('S3_ENDPOINT', origin);
	const apiHost = process.env.PUBLIC_API_HOST ?? '';
	if (apiHost && apiHost !== publicApiHosts[target]) {
		throw new ReleaseError('PUBLIC_API_HOST must match the release environment');
	}
	if (
		apiHost &&
		(apiHost === new URL(consoleOrigin).hostname || apiHost === new URL(endpoint).hostname)
	) {
		throw new ReleaseError('PUBLIC_API_HOST must be a dedicated hostname');
	}
	const canary = tokenCanary(process.env.TOKEN_CANARY_CONFIG, apiHost, schemaOnly);
	const smokeWorkspace = process.env.CONSOLE_SMOKE_WORKSPACE;
	// The operator interface (`/operator/v1/*`) exists only with this hash of
	// the operator's bearer token. The token itself never reaches the release.
	const operatorTokenHash = process.env.OPERATOR_TOKEN_SHA256;
	if (operatorTokenHash && !/^[0-9a-f]{64}$/.test(operatorTokenHash)) {
		throw new ReleaseError('Invalid setting OPERATOR_TOKEN_SHA256');
	}
	if (smokeWorkspace && !smokeWorkspaceId.test(smokeWorkspace)) {
		throw new ReleaseError('Invalid setting CONSOLE_SMOKE_WORKSPACE');
	}
	if (!schemaOnly && process.env.CONSOLE_SMOKE_REQUIRED === 'true' && !smokeWorkspace) {
		throw new ReleaseError('The required console smoke workspace is not configured');
	}
	if (canary && canary.workspace !== smokeWorkspace) {
		throw new ReleaseError('The token canary must target the configured console smoke workspace');
	}
	const from = setting('MAIL_FROM', mailAddress);
	const allow = (process.env.MAIL_ALLOW ?? '').split(',');
	if (!allow.every((email) => mailAddress.test(email)))
		throw new ReleaseError('Invalid setting MAIL_ALLOW');

	let billing;
	let seller;
	try {
		seller = schemaOnly ? {} : releaseSeller(process.env);
		billing = billingConfig(target, process.env);
	} catch (error) {
		throw new ReleaseError(error.message);
	}
	if (production && billing.enabled && !apiHost)
		throw new ReleaseError('Billing requires the public API hostname for Stripe webhooks');
	if (billing.enabled && billingSchemaOnly)
		throw new ReleaseError('The billing schema release requires billing off');
	// The self-serve purchase path: the public price list, the console's
	// onboarding page and the first-upload check. Sign-up stays as configured.
	let selfServe;
	try {
		selfServe = selfServeConfig(target, process.env, billing);
	} catch (error) {
		throw new ReleaseError(error.message);
	}
	let turnstile;
	try {
		turnstile = signupConfig(process.env, { selfServe });
	} catch (error) {
		throw new ReleaseError(error.message);
	}
	if (turnstile && !consoleHasOpenSignup(resolve('release-bundle/console')))
		throw new ReleaseError('SIGNUP_MODE=open requires a console bundle with the open sign-up form');
	const apiSecrets = {
		ACCOUNT_SECRET_KEY: setting('ACCOUNT_SECRET_KEY', hexKey),
		ASSERTION_KEY: setting('ASSERTION_KEY', hexKey),
		CURSOR_KEY: setting('CURSOR_KEY', hexKey),
		MAIL_ALLOW: allow.join(',')
	};
	if (
		new Set([apiSecrets.ACCOUNT_SECRET_KEY, apiSecrets.ASSERTION_KEY, apiSecrets.CURSOR_KEY])
			.size !== 3
	)
		throw new ReleaseError('The API keys must be distinct');

	const storage = process.env.STORAGE_SERVICE;
	const telemetrySecrets = {};
	// Omitted secrets can survive a Wrangler deploy. Overwrite both values
	// when alerts are unconfigured or telemetry is disabled.
	const spendAlertSecrets = { SPEND_ALERT_OWNER_EMAIL: 'off', SPEND_COLLECTED_REVENUE_MTD: 'off' };
	const spendAlertRecipient = process.env.SPEND_ALERT_OWNER_EMAIL;
	const spendAlertRevenue = process.env.SPEND_COLLECTED_REVENUE_MTD;
	let spendAlertLimit;
	if (telemetryEnabled && !schemaOnly && (spendAlertRecipient || spendAlertRevenue)) {
		if (!isSpendAlertMailbox(spendAlertRecipient))
			throw new ReleaseError('Invalid setting SPEND_ALERT_OWNER_EMAIL');
		if (!parseSpendAlertRevenue(spendAlertRevenue))
			throw new ReleaseError('Invalid setting SPEND_COLLECTED_REVENUE_MTD');
		if (!isSpendAlertMailbox(from))
			throw new ReleaseError('Invalid setting MAIL_FROM for spend alert');
		spendAlertSecrets.SPEND_ALERT_OWNER_EMAIL = spendAlertRecipient;
		spendAlertSecrets.SPEND_COLLECTED_REVENUE_MTD = spendAlertRevenue;
		spendAlertLimit = setting('SPEND_ALERT_USD', /^(?:\d{1,7}(?:\.\d{1,2})?)?$/);
	}
	if (telemetryEnabled) {
		try {
			const rawScope = process.env.COST_TELEMETRY_SCOPE;
			const scope = parseScope(rawScope);
			if (
				scope.accountId !== account ||
				scope.databaseId !== dbId ||
				scope.apiWorker !== apiName ||
				scope.consoleWorker !== consoleName ||
				(storage && scope.storageWorker !== storage)
			)
				throw new Error('scope');
			telemetrySecrets.COST_TELEMETRY_SCOPE = rawScope;
		} catch {
			throw new ReleaseError('Invalid setting COST_TELEMETRY_SCOPE');
		}
		const analyticsToken = setting('COST_TELEMETRY_ANALYTICS_TOKEN', /^[A-Za-z0-9_-]{20,256}$/);
		if (analyticsToken === token)
			throw new ReleaseError('Cost telemetry requires a separate read-only analytics token');
		telemetrySecrets.COST_TELEMETRY_ANALYTICS_TOKEN = analyticsToken;
	}
	const services = [];
	if (production || storage) {
		const service = setting('STORAGE_SERVICE', workerName);
		const entrypoint = setting('STORAGE_ENTRYPOINT', /^[A-Z][A-Za-z0-9]*$/);
		const standard = setting('STORAGE_MGMT_TOKEN', hexKey);
		const confirmed = setting('STORAGE_MGMT_TOKEN_CONFIRMED', hexKey);
		if (standard === confirmed) throw new ReleaseError('The storage tokens must be distinct');
		services.push({ binding: 'STORAGE_MGMT', service, entrypoint });
		Object.assign(apiSecrets, {
			STORAGE_MGMT_TOKEN: standard,
			STORAGE_MGMT_TOKEN_CONFIRMED: confirmed
		});
	}
	if (!schemaOnly && consoleDownloads && services.length === 0) {
		throw new ReleaseError('Console download links require a storage management binding');
	}

	const migrations = resolve('migrations');
	const apiConfig = resolve('release-bundle/api/wrangler.release.json');
	const consoleConfig = resolve('release-bundle/console/worker/wrangler.release.json');
	const options = {
		workers_dev: false,
		preview_urls: false
	};
	const database = { binding: 'DB', database_name: dbName, database_id: dbId };
	writeConfig(apiConfig, {
		...options,
		name: apiName,
		main: 'entry.mjs',
		routes: apiHost ? [{ pattern: apiHost, custom_domain: true }] : [],
		compatibility_date: '2026-11-19',
		d1_databases: [{ ...database, migrations_dir: migrations }],
		analytics_engine_datasets: [
			...workerErrors('api'),
			// Step counts only (`src/funnel.rs`): no personal data.
			{ binding: 'FUNNEL', dataset: `kofra_funnel_${target}` }
		],
		services,
		worker_loaders: [{ binding: 'PRIVATE_FETCH' }],
		version_metadata: { binding: 'API_VERSION' },
		send_email: [{ name: 'EMAIL', allowed_sender_addresses: [from] }],
		triggers: { crons: ['* * * * *'] },
		vars: {
			KOFRA_ENV: target,
			PUBLIC_API_HOST: apiHost,
			TOKEN_CANARY_ENABLED: canary ? 'true' : 'false',
			CONSOLE_ORIGIN: consoleOrigin,
			S3_ENDPOINT: endpoint,
			SIGNUP_MODE: turnstile ? 'open' : 'invite',
			...(turnstile && { SIGNUP_DAILY_CAP: turnstile.dailyCap }),
			BREACH_CHECK: 'on',
			MAIL_MODE: 'send',
			MAIL_OTHERS: turnstile && production ? 'send' : production ? 'log' : 'outbox',
			MAIL_FROM: from,
			STORAGE_PLANE: services.length ? 'mgmt' : 'stub',
			SELF_SERVE_ENABLED: selfServe ? 'true' : 'false',
			...(telemetryEnabled && { COST_TELEMETRY_ENABLED: 'true' }),
			...(spendAlertLimit && { SPEND_ALERT_USD: spendAlertLimit }),
			...billing.api
		},
		observability: observabilityEnabled
			? {
					enabled: true,
					redact_query_string: true,
					// The API already emits one compact, redacted log for every HTTP request.
					logs: { enabled: true, invocation_logs: false, head_sampling_rate: 1 },
					// Activate only after testing retained spans from the merged artifact.
					traces: apiTracesEnabled ? { enabled: true, head_sampling_rate: 1 } : { enabled: false }
				}
			: observabilityOff
	});
	const console = JSON.parse(
		readFileSync(resolve('release-bundle/console/worker/wrangler.json'), 'utf8')
	);
	for (const key of [
		'configPath',
		'userConfigPath',
		'topLevelName',
		'definedEnvironments',
		'route',
		'routes'
	])
		delete console[key];
	writeConfig(consoleConfig, {
		...console,
		...options,
		name: consoleName,
		analytics_engine_datasets: workerErrors('console'),
		observability:
			observabilityEnabled &&
			console.observability?.redact_query_string === true &&
			console.observability.logs?.invocation_logs === false
				? console.observability
				: observabilityOff,
		services: [
			...['ACCOUNT', 'API'].map((binding) => ({
				binding,
				service: apiName,
				entrypoint: 'Console'
			})),
			{ binding: 'LEGAL_SITE', service: production ? 'kofra-site' : 'kofra-site-staging' }
		],
		vars: {
			CONSOLE_DATA: 'live',
			CONSOLE_DOWNLOAD_LINKS: consoleDownloads ? 'true' : 'false',
			SELF_SERVE: selfServe ? 'on' : 'off',
			TURNSTILE_SITE_KEY: turnstile ? turnstile.siteKey : '',
			BILLING: 'off',
			STRIPE_PRICE_ID: '',
			STRIPE_PORTAL_CUSTOMER: '',
			...billing.console
		}
	});

	const wrangler = resolve('workers/kofra-api/node_modules/.bin/wrangler');
	const childEnv = {
		PATH: process.env.PATH,
		HOME: process.env.HOME,
		CI: '1',
		CLOUDFLARE_ACCOUNT_ID: account,
		CLOUDFLARE_API_TOKEN: token,
		WRANGLER_SEND_METRICS: 'false',
		WRANGLER_LOG_SANITIZE: 'true'
	};
	function run(label, config, args, input) {
		// Wrangler may print environment-specific binding values even on success.
		// The public workflow records only the result of each named operation.
		const command = [wrangler, ...args, '--config', config];
		// Use a POSIX pipe for Wrangler's /dev/stdin reader. Node's spawn input
		// is a socket, which cannot be reopened as a file on Linux.
		const [program, ...parameters] = args.includes('--secrets-file')
			? ['bash', '-o', 'pipefail', '-c', 'cat | "$@"', '--', ...command]
			: command;
		const result = spawnSync(program, parameters, {
			env: childEnv,
			input,
			encoding: 'utf8',
			maxBuffer: 4 * 1024 * 1024,
			timeout: 180_000
		});
		if (result.status !== 0)
			throw new ReleaseError(`${label} failed (exit ${result.status ?? 'unavailable'})`);
		consoleLog(label);
		return result.stdout;
	}

	async function query(sql, params) {
		const response = await fetch(
			`https://api.cloudflare.com/client/v4/accounts/${account}/d1/database/${dbId}/query`,
			{
				method: 'POST',
				headers: { Authorization: `Bearer ${token}`, 'Content-Type': 'application/json' },
				body: JSON.stringify({ sql, params }),
				signal: AbortSignal.timeout(20_000)
			}
		);
		const body = await response.json();
		if (!response.ok || !body.success || !body.result?.[0]?.success)
			throw new ReleaseError('D1 read-only release check failed');
		return body.result[0].results;
	}

	const migrationFiles = readdirSync(migrations).filter((file) => migrationName.test(file));
	if (migrationFiles.length === 0) throw new ReleaseError('No migration files found');
	const appliedMigrations = async () =>
		new Set((await query('SELECT name FROM d1_migrations')).map((row) => row.name));
	const verifyTelemetrySchema = async () => {
		if (!(await appliedMigrations()).has(telemetryMigration))
			throw new ReleaseError('The cost telemetry migration must be released before enablement');
		// Prepare bounded reads against every migrated table and the sampler index.
		await query(`SELECT
			EXISTS(SELECT 1 FROM cost_analytics_days LIMIT 1),
			EXISTS(SELECT 1 FROM cost_workspace_days LIMIT 1),
			EXISTS(SELECT 1 FROM cost_workspace_coverage LIMIT 1),
			EXISTS(SELECT 1 FROM api_workspaces INDEXED BY api_workspaces_cost_sampling
			       WHERE state = 'active' AND tenant_id IS NOT NULL LIMIT 1)`);
	};
	const schema = production
		? await query(
				"SELECT name FROM sqlite_schema WHERE name NOT GLOB 'sqlite_*' AND name NOT GLOB '_cf_*' LIMIT 1"
			)
		: [];
	if (production && schema.length > 0) {
		const applied = await appliedMigrations();
		const pending = migrationFiles.filter((file) => !applied.has(file));
		// An off release can ship before the reviewed billing schema run.
		// Enabled releases and every unrelated migration still require an applied schema.
		if (pending.some((file) => billing.enabled || !billingMigrationNames.includes(file)))
			throw new ReleaseError(
				'Existing production D1 requires a separate reviewed migration release'
			);
		if (billingSchemaOnly && pending.length > 0) {
			const schemaDir = resolve('release-bundle/billing-migrations');
			mkdirSync(schemaDir);
			// Give Wrangler only the reviewed files, with the original staging names.
			for (const file of billingMigrationNames)
				copyFileSync(resolve(migrations, file), resolve(schemaDir, file));
			const schemaConfig = resolve('release-bundle/api/wrangler.billing-schema.json');
			writeConfig(schemaConfig, {
				name: apiName,
				d1_databases: [{ ...database, migrations_dir: schemaDir }]
			});
			const snapshot = run('Request billing schema Time Travel snapshot', apiConfig, [
				'd1',
				'time-travel',
				'info',
				'DB',
				'--json'
			]);
			if (!JSON.parse(snapshot).bookmark)
				throw new ReleaseError('D1 Time Travel bookmark is missing');
			run('Apply billing migrations', schemaConfig, [
				'd1',
				'migrations',
				'apply',
				'DB',
				'--remote'
			]);
		}
	} else if (production && (telemetryEnabled || schemaOnly)) {
		throw new ReleaseError('The schema release requires the existing API schema');
	} else {
		if (production) {
			const snapshot = run('Request D1 Time Travel snapshot', apiConfig, [
				'd1',
				'time-travel',
				'info',
				'DB',
				'--json'
			]);
			if (!JSON.parse(snapshot).bookmark)
				throw new ReleaseError('D1 Time Travel bookmark is missing');
		}
		run('Apply D1 migrations', apiConfig, ['d1', 'migrations', 'apply', 'DB', '--remote']);
		const applied = await appliedMigrations();
		if (migrationFiles.some((file) => !applied.has(file)))
			throw new ReleaseError('D1 migrations are incomplete');
		consoleLog('Verify D1 migrations');
	}
	if (billingSchemaOnly || billing.enabled) {
		const applied = await appliedMigrations();
		if (billingMigrationNames.some((file) => !applied.has(file)))
			throw new ReleaseError('The billing migrations are incomplete');
		await query(`SELECT
			EXISTS(SELECT first_put_at, funnel_checkout_for, funnel_paid_for FROM billing_accounts LIMIT 1),
			EXISTS(SELECT 1 FROM billing_webhook_events LIMIT 1)`);
		consoleLog('Verify billing schema');
	}

	if (telemetrySchemaOnly || (telemetryEnabled && !production)) {
		const files = readdirSync(telemetryMigrations).filter((file) => migrationName.test(file));
		if (files.length !== 1 || files[0] !== telemetryMigration)
			throw new ReleaseError('Unexpected cost telemetry migration files');
		const schemaConfig = resolve('release-bundle/api/wrangler.telemetry-schema.json');
		writeConfig(schemaConfig, {
			name: apiName,
			d1_databases: [{ ...database, migrations_dir: telemetryMigrations }]
		});
		run('Apply cost telemetry migration', schemaConfig, [
			'd1',
			'migrations',
			'apply',
			'DB',
			'--remote'
		]);
	}
	if (telemetryEnabled || telemetrySchemaOnly) {
		await verifyTelemetrySchema();
		consoleLog('Verify cost telemetry schema');
	}
	if (!production || signupLegalSchemaOnly) {
		const files = readdirSync(signupLegalMigrations).filter((file) => migrationName.test(file));
		if (files.length !== 1 || files[0] !== signupLegalMigration)
			throw new ReleaseError('Unexpected sign-up legal migration files');
		const schemaConfig = resolve('release-bundle/api/wrangler.signup-legal-schema.json');
		writeConfig(schemaConfig, {
			name: apiName,
			d1_databases: [{ ...database, migrations_dir: signupLegalMigrations }]
		});
		if (signupLegalSchemaOnly) {
			const snapshot = run('Request sign-up schema Time Travel snapshot', apiConfig, [
				'd1',
				'time-travel',
				'info',
				'DB',
				'--json'
			]);
			if (!JSON.parse(snapshot).bookmark)
				throw new ReleaseError('D1 Time Travel bookmark is missing');
		}
		run('Apply sign-up legal migration', schemaConfig, [
			'd1',
			'migrations',
			'apply',
			'DB',
			'--remote'
		]);
	}
	const signupLegalReady =
		(
			await query(
				"SELECT name FROM pragma_table_info('account_users') WHERE name = 'legal_version'"
			)
		).length === 1;
	if ((!production || signupLegalSchemaOnly) && !signupLegalReady)
		throw new ReleaseError('The sign-up legal migration is incomplete');
	if (signupLegalReady) consoleLog('Verify sign-up legal schema');
	if (!production || auditRetentionSchemaOnly) {
		const files = readdirSync(auditRetentionMigrations).filter((file) => migrationName.test(file));
		if (files.length !== 1 || files[0] !== auditRetentionMigration)
			throw new ReleaseError('Unexpected audit retention migration files');
		const schemaConfig = resolve('release-bundle/api/wrangler.audit-retention-schema.json');
		writeConfig(schemaConfig, {
			name: apiName,
			d1_databases: [{ ...database, migrations_dir: auditRetentionMigrations }]
		});
		if (auditRetentionSchemaOnly) {
			const snapshot = run('Request audit retention schema Time Travel snapshot', apiConfig, [
				'd1',
				'time-travel',
				'info',
				'DB',
				'--json'
			]);
			if (!JSON.parse(snapshot).bookmark)
				throw new ReleaseError('D1 Time Travel bookmark is missing');
		}
		run('Apply audit retention migration', schemaConfig, [
			'd1',
			'migrations',
			'apply',
			'DB',
			'--remote'
		]);
	}
	const auditRetentionReady =
		(await appliedMigrations()).has(auditRetentionMigration) &&
		(
			await query(`SELECT name FROM sqlite_schema WHERE type = 'index' AND name IN (
				'api_audit_client_data_by_time', 'account_security_events_client_data_by_time'
			)`)
		).length === 2;
	if ((!production || auditRetentionSchemaOnly) && !auditRetentionReady)
		throw new ReleaseError('The audit retention migration is incomplete');
	if (auditRetentionReady) consoleLog('Verify audit retention schema');
	if (schemaOnly) return;
	const apiWithRetention = JSON.parse(readFileSync(apiConfig, 'utf8'));
	apiWithRetention.vars.AUDIT_CLIENT_DATA_RETENTION_ENABLED = auditRetentionReady
		? 'true'
		: 'false';
	writeConfig(apiConfig, apiWithRetention);
	const consoleWithLegal = JSON.parse(readFileSync(consoleConfig, 'utf8'));
	consoleWithLegal.vars.SIGNUP_LEGAL_READY = signupLegalReady ? 'true' : 'false';
	writeConfig(consoleConfig, consoleWithLegal);
	const canaryKey = canary && `release-token-canary:${canary.run}`;
	if (canary) {
		const previous = await query(
			'SELECT 1 FROM api_idempotency WHERE workspace_id = ? AND key = ?',
			[canary.workspace, canaryKey]
		);
		if (previous.length !== 0) throw new ReleaseError('Token canary run has already been used');
	}

	const deploy = (label, config, secrets) =>
		run(
			label,
			config,
			[
				'deploy',
				'--x-provision=false',
				'--message',
				`release ${process.env.GITHUB_RUN_ID}`,
				...(secrets ? ['--secrets-file', '/dev/stdin'] : [])
			],
			secrets
		);
	if (canary && canary.until_ms - Date.now() < canaryGraceMs) {
		throw new ReleaseError('Too little time remains in the token canary window');
	}
	const uploadSecrets = {
		// Publish the live key, webhook secret and allow-list with the billing flags.
		...billing.secrets,
		...seller,
		...telemetrySecrets,
		...spendAlertSecrets,
		...(smokeWorkspace && { CONSOLE_SMOKE_WORKSPACE: smokeWorkspace }),
		// Always written: Wrangler keeps an existing secret that a deploy omits,
		// so an unset hash must overwrite the old one to turn the interface off.
		OPERATOR_TOKEN_SHA256: operatorTokenHash || 'off',
		...(turnstile && { TURNSTILE_SECRET: turnstile.secret }),
		...(canary && { TOKEN_CANARY_CONFIG: JSON.stringify(canary) })
	};
	deploy(
		'Deploy API',
		apiConfig,
		Object.keys(uploadSecrets).length ? JSON.stringify(uploadSecrets) : undefined
	);
	const canaryReadAt = Date.now() + canaryGraceMs;
	for (const [name, value] of Object.entries(apiSecrets)) {
		if (Object.hasOwn(seller, name)) continue;
		run(`Set API secret ${name}`, apiConfig, ['secret', 'put', name], value);
	}
	deploy(
		'Deploy console',
		consoleConfig,
		rumToken ? JSON.stringify({ KOFRA_WEB_ANALYTICS_TOKEN: rumToken }) : undefined
	);
	run(
		'Set console assertion key',
		consoleConfig,
		['secret', 'put', 'ASSERTION_KEY'],
		apiSecrets.ASSERTION_KEY
	);
	if (canary) {
		// Give the scheduled Worker time to finish. Read the one durable result
		// once, with enough time left in the workflow for failure reporting.
		const waitMs = Math.max(0, Math.min(canaryReadAt, canary.until_ms) - Date.now());
		if (waitMs > 0) await new Promise((resolve) => setTimeout(resolve, waitMs));
		const rows = await query(
			`SELECT state, status, length(body) AS body_size FROM api_idempotency
			 WHERE workspace_id = ? AND key = ? AND hex(fingerprint) = ?`,
			[canary.workspace, canaryKey, Buffer.from(canary.deployment).toString('hex').toUpperCase()]
		);
		if (
			rows.length !== 1 ||
			rows[0].state !== 'done' ||
			rows[0].status !== 204 ||
			rows[0].body_size !== 0
		) {
			throw new ReleaseError('Token canary did not confirm the signed read and revocation');
		}
		consoleLog('Verify token canary signed read (200) and revoked bearer (401)');
	}
}

function consoleLog(label) {
	console.log(`${label}: success`);
}

function writeConfig(file, config) {
	writeFileSync(file, JSON.stringify(config), { mode: 0o600 });
}

try {
	await main();
} catch (error) {
	// Only our own messages are safe for the public workflow.
	console.error(
		error instanceof ReleaseError
			? error.message
			: 'Release failed during configuration or a provider request'
	);
	process.exitCode = 1;
}
