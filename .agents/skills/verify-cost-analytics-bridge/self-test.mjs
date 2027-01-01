#!/usr/bin/env node
import { spawn } from 'node:child_process';
import {
	cpSync,
	existsSync,
	mkdirSync,
	mkdtempSync,
	readdirSync,
	readFileSync,
	rmSync,
	symlinkSync,
	writeFileSync
} from 'node:fs';
import { createRequire } from 'node:module';
import { tmpdir } from 'node:os';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';

const root = join(dirname(fileURLToPath(import.meta.url)), '..', '..', '..');
const ENTRY = 'workers/kofra-api/entry.mjs';
const ANALYTICS = 'workers/kofra-api/cost-telemetry/analytics.mjs';
const RUNTIME = 'workers/kofra-api/cost-telemetry/runtime.mjs';
const PRIVATE_FETCH = 'workers/kofra-api/private-fetch.mjs';

const REQUIRED_FILES = [
	'eslint.config.js',
	'package.json',
	'sdk/typescript/package.json',
	'tools/lint/contracted-storage-units.mjs',
	'tools/lint/e2e-fixture-lifecycle.mjs',
	'tools/tsconfig.cost-telemetry.json',
	'tools/tsconfig.cost-telemetry-bridge.json',
	'tools/release/billing.mjs',
	'tools/release/deploy.mjs',
	'tools/release/pricing.mjs',
	'workers/kofra-api/package.json',
	ENTRY,
	PRIVATE_FETCH,
	ANALYTICS,
	RUNTIME,
	'workers/kofra-api/cost-telemetry/prices.json',
	'workers/kofra-api/cost-telemetry/report.mjs',
	'workers/kofra-api/cost-telemetry/spend-alert.mjs',
	'workers/kofra-api/cost-telemetry/storage-units.mjs',
	'workers/kofra-api/cost-telemetry/unit-costs.mjs',
	'workers/kofra-api/src/cost_samples/insert.sql',
	'workers/kofra-api/src/cost_samples/advance.sql',
	'migrations/pending/cost-telemetry/0007_cost_telemetry.sql',
	'test/cost-telemetry.test.mjs',
	'test/private-fetch.test.mjs',
	'test/fixtures/pricing/example-catalog.json',
	'test/fixtures/cost-telemetry/cloudflare-day.json'
];

const FAIL_REPORTER =
	'data:text/javascript,' +
	encodeURIComponent(
		'export default async function*(source){' +
			'for await (const event of source){' +
			'if (event.type === "test:fail" && event.data.nesting === 0){' +
			'yield JSON.stringify({ name: event.data.name }) + "\\n";' +
			'}' +
			'}' +
			'}'
	);

export function parseFailedTests(jsonl) {
	const failed = new Set();
	for (const line of jsonl.split('\n')) {
		if (!line.trim()) continue;
		const parsed = JSON.parse(line);
		if (typeof parsed.name === 'string') failed.add(parsed.name);
	}
	return failed;
}

export function isGateCaught(check, res) {
	if (res.passed) return false;
	if (check.gate === 'test') return res.failedTests.has(check.test);
	return res.text.includes(check.says);
}

export function copyInputs(sourceRoot, destRoot) {
	const copyOne = (relPath) => {
		const src = join(sourceRoot, relPath);
		const dst = join(destRoot, relPath);
		mkdirSync(dirname(dst), { recursive: true });
		cpSync(src, dst);
	};
	for (const relPath of REQUIRED_FILES) copyOne(relPath);
	for (const file of readdirSync(join(sourceRoot, 'migrations'))) {
		if (/^\d{4}_[a-z0-9_]+\.sql$/.test(file)) copyOne(`migrations/${file}`);
	}
	for (const modDir of [
		'node_modules',
		'workers/kofra-api/node_modules',
		'sdk/typescript/node_modules'
	]) {
		const target = join(sourceRoot, modDir);
		if (existsSync(target)) {
			const linkPath = join(destRoot, modDir);
			mkdirSync(dirname(linkPath), { recursive: true });
			symlinkSync(target, linkPath);
		}
	}
}

const tscBin = createRequire(join(root, 'sdk/typescript/package.json')).resolve(
	'typescript/bin/tsc'
);

function signalChild(child, sig) {
	if (!child || child.exitCode !== null || child.signalCode !== null) return;
	try {
		if (process.platform !== 'win32' && child.pid) process.kill(-child.pid, sig);
		else child.kill(sig);
	} catch {
		try {
			child.kill(sig);
		} catch {
			return;
		}
	}
}

function createCanceller() {
	let killTimer = null;
	const cancel = {
		signal: null,
		activeChild: null,
		clearKillTimer() {
			if (killTimer) {
				clearTimeout(killTimer);
				killTimer = null;
			}
		},
		stopActive(sig = cancel.signal ?? 'SIGTERM') {
			const child = cancel.activeChild;
			if (!child) return;
			signalChild(child, sig);
			if (sig !== 'SIGKILL' && !killTimer) {
				killTimer = setTimeout(() => {
					killTimer = null;
					signalChild(child, 'SIGKILL');
				}, 2000);
				killTimer.unref();
			}
		},
		onSignal(sig) {
			if (cancel.signal) {
				cancel.stopActive('SIGKILL');
				return;
			}
			cancel.signal = sig;
			cancel.stopActive(sig);
		}
	};
	return cancel;
}

function spawnCommand(cmd, args, cwd, cancel) {
	if (cancel.signal) {
		return Promise.resolve({ status: null, signal: cancel.signal, stdout: '', stderr: '' });
	}
	return new Promise((resolve, reject) => {
		const child = spawn(cmd, args, {
			cwd,
			stdio: ['ignore', 'pipe', 'pipe'],
			detached: process.platform !== 'win32'
		});
		cancel.activeChild = child;
		const outChunks = [];
		const errChunks = [];
		child.stdout.on('data', (chunk) => outChunks.push(chunk));
		child.stderr.on('data', (chunk) => errChunks.push(chunk));
		child.on('error', (error) => {
			if (cancel.activeChild === child) cancel.activeChild = null;
			cancel.clearKillTimer();
			reject(error);
		});
		child.on('close', (status, signal) => {
			if (cancel.activeChild === child) cancel.activeChild = null;
			cancel.clearKillTimer();
			resolve({
				status,
				signal,
				stdout: Buffer.concat(outChunks).toString('utf8'),
				stderr: Buffer.concat(errChunks).toString('utf8')
			});
		});
		if (cancel.signal) cancel.stopActive();
	});
}

async function runGate(cwd, gate, cancel) {
	if (gate === 'eslint') {
		const res = await spawnCommand(
			join(cwd, 'node_modules/.bin/eslint'),
			[ENTRY, ANALYTICS, RUNTIME],
			cwd,
			cancel
		);
		return {
			passed: res.status === 0 && res.signal === null,
			text: `${res.stdout}\n${res.stderr}`,
			failedTests: new Set()
		};
	}
	if (gate === 'tsc') {
		const res = await spawnCommand(
			process.execPath,
			[tscBin, '-p', 'tools/tsconfig.cost-telemetry-bridge.json'],
			cwd,
			cancel
		);
		return {
			passed: res.status === 0 && res.signal === null,
			text: `${res.stdout}\n${res.stderr}`,
			failedTests: new Set()
		};
	}
	const reportFile = join(cwd, '.self-test-failures.jsonl');
	rmSync(reportFile, { force: true });
	const res = await spawnCommand(
		process.execPath,
		[
			'--test',
			'--test-reporter=spec',
			'--test-reporter-destination=stdout',
			`--test-reporter=${FAIL_REPORTER}`,
			`--test-reporter-destination=${reportFile}`,
			'test/cost-telemetry.test.mjs',
			'test/private-fetch.test.mjs'
		],
		cwd,
		cancel
	);
	const raw = existsSync(reportFile) ? readFileSync(reportFile, 'utf8') : '';
	rmSync(reportFile, { force: true });
	return {
		passed: res.status === 0 && res.signal === null,
		text: `${res.stdout}\n${res.stderr}`,
		failedTests: parseFailedTests(raw)
	};
}

const BREAKS = [
	{
		name: 'entry.mjs adds a signal to the bridge Request',
		file: ENTRY,
		from: 'new Request(url, init)',
		to: 'new Request(url, { ...init, signal: AbortSignal.timeout(15_000) })',
		checks: [{ gate: 'eslint', says: 'Worker Loader bridge' }]
	},
	{
		name: 'collector skips assertBridgeSafeInit',
		file: RUNTIME,
		from: 'assertBridgeSafeInit(init);',
		to: '',
		checks: [{ gate: 'test', test: 'the collector refuses a caller signal before invoking the bridge' }]
	},
	{
		name: 'sendAnalytics attaches AbortSignal.timeout(15_000)',
		file: ANALYTICS,
		from: "\t\tbody,\n\t\tredirect: 'manual'",
		to: "\t\tbody,\n\t\tredirect: 'manual',\n\t\tsignal: AbortSignal.timeout(15_000)",
		checks: [
			{ gate: 'eslint', says: 'Worker Loader bridge' },
			{ gate: 'tsc', says: 'TS2322' },
			{
				gate: 'test',
				test: 'the collector reaches both analytics interfaces through the private bridge'
			}
		]
	},
	{
		name: 'measure bypasses sendAnalytics with direct fetcher call',
		file: ANALYTICS,
		from: '\tconst payload = await sendAnalytics(',
		to: "\tawait fetcher(GRAPHQL, { method: 'POST', headers: { Authorization: 'Bearer ' + token, 'Content-Type': 'application/json' }, body: '{}', redirect: 'manual' });\n\tconst payload = await sendAnalytics(",
		checks: [{ gate: 'eslint', says: 'shares one bridge-safe request builder' }]
	},
	{
		name: 'measureDownloads calls fetch directly',
		file: ANALYTICS,
		from: '\tconst { data, rows } = await sendAnalytics(',
		to: '\tawait fetch(GRAPHQL);\n\tconst { data, rows } = await sendAnalytics(',
		checks: [{ gate: 'eslint', says: 'instead of calling fetch directly' }]
	},
	{
		name: 'runtime.mjs attaches AbortSignal in answered wrapper',
		file: RUNTIME,
		from: '\t\tconst response = await fetcher(url, init);',
		to: '\t\tconst response = await fetcher(url, { ...init, signal: AbortSignal.timeout(15_000) });',
		checks: [
			{ gate: 'eslint', says: 'Worker Loader bridge' },
			{ gate: 'tsc', says: 'TS2322' },
			{
				gate: 'test',
				test: 'the collector reaches both analytics interfaces through the private bridge'
			}
		]
	},
	{
		name: 'private-fetch.mjs drops the 15s analytics timeout',
		file: PRIVATE_FETCH,
		from: "return await fetch(request, { redirect: 'manual', signal: AbortSignal.timeout(15_000) });",
		to: "return await fetch(request, { redirect: 'manual' });",
		checks: [
			{
				gate: 'test',
				test: 'scheduled collection preserves the 15 second bridge timeout without caller AbortSignals'
			}
		]
	},
	{
		name: 'runtime.mjs drops measured zeros for GraphQL and downloads',
		file: RUNTIME,
		from: "\t\tif (key === 'streamedDownloads' && usage.rowCount === 0) return;",
		to: '\t\tif (usage.rowCount === 0) return;',
		checks: [
			{
				gate: 'test',
				test: 'measured zero is stored and reported separately from failed reads across both interfaces'
			}
		]
	},
	{
		name: 'analytics.mjs rejects ClickHouse null bytes sum on zero download points',
		file: ANALYTICS,
		from: '\tconst byteCount = rowCount === 0 && bytes === null ? 0 : amount(bytes);',
		to: '\tconst byteCount = amount(bytes);',
		checks: [
			{
				gate: 'test',
				test: 'measured zero is stored and reported separately from failed reads across both interfaces'
			}
		]
	},
	{
		name: 'runtime.mjs stores an empty zero row when a read fails',
		file: RUNTIME,
		from: "\t\tconsole.error('cost telemetry: dataset unavailable', key, stage);",
		to: "\t\tawait db.prepare(UPSERT).bind(day, key, observedAt, 0, '{}').run();\n\t\tconsole.error('cost telemetry: dataset unavailable', key, stage);",
		checks: [
			{
				gate: 'test',
				test: 'a failed source names its stage without bodies or secrets'
			}
		]
	}
];

async function runChecks(tree, cancel) {
	for (const gate of ['eslint', 'tsc', 'test']) {
		if (cancel.signal) return 1;
		const baseline = await runGate(tree, gate, cancel);
		if (cancel.signal) return 1;
		if (!baseline.passed) {
			console.log(`BROKEN  ${gate} on current code\n${baseline.text}`);
			return 1;
		}
	}
	console.log('ok      eslint, tsc, and tests pass on current code');

	let failed = false;
	for (const item of BREAKS) {
		if (cancel.signal) return 1;
		const target = join(tree, item.file);
		const original = readFileSync(target, 'utf8');
		const found = original.split(item.from).length === 2;
		if (!found) {
			console.log(`GONE    ${item.name}`);
			failed = true;
			continue;
		}
		writeFileSync(target, original.replace(item.from, item.to));
		try {
			for (const check of item.checks) {
				if (cancel.signal) return 1;
				const res = await runGate(tree, check.gate, cancel);
				if (cancel.signal) return 1;
				const caught = isGateCaught(check, res);
				console.log(`${caught ? 'caught ' : 'MISSED '} [${check.gate}] ${item.name}`);
				if (caught) {
					if (check.gate === 'test') {
						console.log(`        failed test: ${check.test}`);
					} else {
						const match = res.text.split('\n').find((line) => line.includes(check.says));
						if (match) console.log(`        ${match.trim()}`);
					}
				} else {
					console.log(res.text);
					failed = true;
				}
			}
		} finally {
			writeFileSync(target, original);
		}
	}
	return failed ? 2 : 0;
}

async function main() {
	const tree = mkdtempSync(join(tmpdir(), 'kofra-verify-cost-bridge-'));
	const cancel = createCanceller();
	const onSignal = (sig) => cancel.onSignal(sig);
	process.on('SIGINT', onSignal);
	process.on('SIGTERM', onSignal);
	try {
		copyInputs(root, tree);
		const status = await runChecks(tree, cancel);
		if (!cancel.signal) process.exitCode = status;
	} finally {
		cancel.clearKillTimer();
		process.off('SIGINT', onSignal);
		process.off('SIGTERM', onSignal);
		rmSync(tree, { recursive: true, force: true });
	}
	if (cancel.signal) {
		if (process.platform !== 'win32') process.kill(process.pid, cancel.signal);
		else process.exitCode = cancel.signal === 'SIGINT' ? 130 : 143;
	}
}

if (process.argv[1] === fileURLToPath(import.meta.url)) await main();
