#!/usr/bin/env node
import { spawnSync } from 'node:child_process';
import {
	cpSync,
	existsSync,
	mkdtempSync,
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
const ANALYTICS = 'workers/kofra-api/cost-telemetry/analytics.mjs';
const RUNTIME = 'workers/kofra-api/cost-telemetry/runtime.mjs';
const PRIVATE_FETCH = 'workers/kofra-api/private-fetch.mjs';

const tscBin = createRequire(join(root, 'sdk/typescript/package.json')).resolve(
	'typescript/bin/tsc'
);

function runGate(cwd, gate) {
	if (gate === 'eslint') {
		const res = spawnSync(
			join(cwd, 'node_modules/.bin/eslint'),
			[ANALYTICS, RUNTIME],
			{ cwd, encoding: 'utf8' }
		);
		return { passed: res.status === 0, text: `${res.stdout}\n${res.stderr}` };
	}
	if (gate === 'tsc') {
		const res = spawnSync(
			process.execPath,
			[tscBin, '-p', 'tools/tsconfig.cost-telemetry-bridge.json'],
			{ cwd, encoding: 'utf8' }
		);
		return { passed: res.status === 0, text: `${res.stdout}\n${res.stderr}` };
	}
	const res = spawnSync(
		process.execPath,
		['--test', 'test/cost-telemetry.test.mjs', 'test/private-fetch.test.mjs'],
		{ cwd, encoding: 'utf8', maxBuffer: 1 << 26 }
	);
	return { passed: res.status === 0, text: `${res.stdout}\n${res.stderr}` };
}

const BREAKS = [
	{
		name: 'sendAnalytics attaches AbortSignal.timeout(15_000)',
		file: ANALYTICS,
		from: "\t\tbody,\n\t\tredirect: 'manual'",
		to: "\t\tbody,\n\t\tredirect: 'manual',\n\t\tsignal: AbortSignal.timeout(15_000)",
		checks: [
			{ gate: 'eslint', says: 'Worker Loader bridge' },
			{ gate: 'tsc', says: 'TS2322' },
			{ gate: 'test', says: 'the collector reaches both analytics interfaces through the private bridge' }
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
			{ gate: 'test', says: 'the collector reaches both analytics interfaces through the private bridge' }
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
				says: 'scheduled collection preserves the 15 second bridge timeout without caller AbortSignals'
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
				says: 'measured zero is stored and reported separately from failed reads across both interfaces'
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
				says: 'measured zero is stored and reported separately from failed reads across both interfaces'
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
				says: '✖ a failed source names its stage without bodies or secrets'
			}
		]
	}
];

const tree = mkdtempSync(join(tmpdir(), 'kofra-verify-cost-bridge-'));
try {
	for (const entry of [
		'workers',
		'test',
		'migrations',
		'tools',
		'eslint.config.js',
		'package.json',
		'sdk/typescript/package.json'
	]) {
		const src = join(root, entry);
		if (!existsSync(src)) continue;
		cpSync(src, join(tree, entry), {
			recursive: true,
			filter: (p) => !p.endsWith('node_modules')
		});
	}
	for (const modDir of [
		'node_modules',
		'workers/kofra-api/node_modules',
		'sdk/typescript/node_modules'
	]) {
		const target = join(root, modDir);
		if (existsSync(target)) symlinkSync(target, join(tree, modDir));
	}

	for (const gate of ['eslint', 'tsc', 'test']) {
		const baseline = runGate(tree, gate);
		if (!baseline.passed) {
			console.log(`BROKEN  ${gate} on current code\n${baseline.text}`);
			process.exit(1);
		}
	}
	console.log('ok      eslint, tsc, and tests pass on current code');

	let failed = false;
	for (const item of BREAKS) {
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
				const res = runGate(tree, check.gate);
				const caught = !res.passed && res.text.includes(check.says);
				console.log(`${caught ? 'caught ' : 'MISSED '} [${check.gate}] ${item.name}`);
				if (caught) {
					const match = res.text.split('\n').find((line) => line.includes(check.says));
					if (match) console.log(`        ${match.trim()}`);
				} else {
					console.log(res.text);
					failed = true;
				}
			}
		} finally {
			writeFileSync(target, original);
		}
	}
	process.exit(failed ? 2 : 0);
} finally {
	rmSync(tree, { recursive: true, force: true });
}
