#!/usr/bin/env node
import { execFileSync, spawnSync } from 'node:child_process';
import {
	cpSync,
	existsSync,
	mkdirSync,
	readFileSync,
	rmSync,
	symlinkSync,
	writeFileSync
} from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';

const root = join(dirname(fileURLToPath(import.meta.url)), '..', '..', '..');
const work = join(root, 'target', 'verify-storage-month-units');
const tree = join(work, 'tree');

const BREAKS = [
	{
		name: 'reintroduce 2b680160cd workspace formula with monthDays in report.mjs',
		file: 'workers/kofra-api/cost-telemetry/report.mjs',
		from: 'const logicalStorage = canAllocate\n\t\t? managedStorage',
		to: 'const monthDays = 28;\n\tconst logicalStorage = canAllocate\n\t\t? (managedGbMonths * 30) / monthDays / 1000',
		expect: { lint: true, typecheck: true, test: true }
	},
	{
		name: 'reintroduce 2b680160cd portfolio formula with monthDays in report.mjs',
		file: 'workers/kofra-api/cost-telemetry/report.mjs',
		from: 'logicalStorageFromPortfolioSnapshot(portfolio.storedTb, days.length)',
		to: '(portfolio.storedTb * days.length) / monthDays',
		expect: { lint: true, typecheck: true, test: true }
	},
	{
		name: 'pass raw logicalTbMonths number into storageUnitRates',
		file: 'workers/kofra-api/cost-telemetry/report.mjs',
		from: '...storageUnitRates(\n\t\t\t\tlogicalStorage,',
		to: '...storageUnitRates(\n\t\t\t\tlogicalTbMonths,',
		expect: { lint: false, typecheck: true, test: true }
	},
	{
		name: 'copy logicalStorage with spread and calendar-altered tbMonths',
		file: 'workers/kofra-api/cost-telemetry/report.mjs',
		from: '...storageUnitRates(\n\t\t\t\tlogicalStorage,',
		to: '...storageUnitRates(\n\t\t\t\tlogicalStorage ? { ...logicalStorage, tbMonths: (logicalStorage.tbMonths * 30) / 28 } : null,',
		expect: { lint: false, typecheck: true, test: true }
	},
	{
		name: 'reintroduce local 30e9 divisor in analytics.mjs',
		file: 'workers/kofra-api/cost-telemetry/analytics.mjs',
		from: 'const units = storageGbMonthsFromDailyBytes(amount(max.payloadSize) + amount(max.metadataSize));',
		to: 'const units = (amount(max.payloadSize) + amount(max.metadataSize)) / 30e9;',
		expect: { lint: true, typecheck: false, test: false }
	},
	{
		name: 'change contracted storage month from 30 days to 28 days in storage-units.mjs',
		file: 'workers/kofra-api/cost-telemetry/storage-units.mjs',
		from: 'const CONTRACTED_STORAGE_MONTH_DAYS = 30;',
		to: 'const CONTRACTED_STORAGE_MONTH_DAYS = 28;',
		expect: { lint: false, typecheck: false, test: true }
	},
	{
		name: 'prorate fixed monthly plans over 30 days instead of calendarMonthDays',
		file: 'workers/kofra-api/cost-telemetry/unit-costs.mjs',
		from: 'const prorate = (monthlyUsd) => (monthlyUsd * dayCount) / calendarMonthDays;',
		to: 'const prorate = (monthlyUsd) => (monthlyUsd * dayCount) / 30;',
		expect: { lint: false, typecheck: false, test: true }
	}
];

function copyRepo() {
	rmSync(tree, { recursive: true, force: true });
	const paths = [
		'package.json',
		'eslint.config.js',
		'migrations',
		'tools',
		'test',
		'workers/kofra-api/cost-telemetry',
		'workers/kofra-api/package.json',
		'workers/kofra-api/private-fetch.mjs',
		'workers/kofra-api/src/cost_samples'
	];
	const files = execFileSync('git', ['ls-files', '-z', '-co', '--exclude-standard', '--', ...paths], {
		cwd: root,
		encoding: 'utf8'
	});
	for (const file of files.split('\0').filter((item) => item && existsSync(join(root, item)))) {
		mkdirSync(dirname(join(tree, file)), { recursive: true });
		cpSync(join(root, file), join(tree, file));
	}
	for (const modulesDir of ['node_modules', 'workers/kofra-api/node_modules']) {
		const target = join(root, modulesDir);
		const dest = join(tree, modulesDir);
		if (existsSync(target) && !existsSync(dest)) {
			mkdirSync(dirname(dest), { recursive: true });
			symlinkSync(target, dest);
		}
	}
}

const eslintBin = join(root, 'node_modules/.bin/eslint');
const tscBin = join(root, 'sdk/typescript/node_modules/.bin/tsc');

function runCheck(cmd, args) {
	const result = spawnSync(cmd, args, { cwd: tree, encoding: 'utf8', maxBuffer: 1 << 24 });
	return { passed: result.status === 0, output: `${result.stdout}\n${result.stderr}`.trim() };
}

function runAll() {
	return {
		lint: runCheck(eslintBin, ['workers/kofra-api/cost-telemetry']),
		typecheck: runCheck(tscBin, ['-p', 'tools/tsconfig.cost-telemetry.json']),
		test: runCheck(process.execPath, [
			'--test',
			'--test-name-pattern',
			'uses 30 days|storageUnitRates rejects|lint rule rejects|reports marginal',
			'test/cost-telemetry.test.mjs'
		])
	};
}

copyRepo();
const baseline = runAll();
if (!baseline.lint.passed || !baseline.typecheck.passed || !baseline.test.passed) {
	console.log('BROKEN  the code as it is');
	for (const [name, res] of Object.entries(baseline)) {
		if (!res.passed) console.log(`--- ${name} ---\n${res.output}`);
	}
	process.exit(1);
}
console.log('ok      the code as it is (lint, typecheck, test)');

let failed = false;
for (const entry of BREAKS) {
	const filePath = join(tree, entry.file);
	const original = readFileSync(filePath, 'utf8');
	const matches = original.split(entry.from).length - 1;
	if (matches !== 1) {
		console.log(`GONE    ${entry.name} (${matches} matches in ${entry.file})`);
		failed = true;
		continue;
	}
	writeFileSync(filePath, original.replace(entry.from, entry.to));
	try {
		const results = runAll();
		const caughtBy = [];
		const missedBy = [];
		for (const [layer, shouldFail] of Object.entries(entry.expect)) {
			if (shouldFail) {
				if (!results[layer].passed) caughtBy.push(layer);
				else missedBy.push(layer);
			}
		}
		if (missedBy.length === 0) {
			console.log(`caught  ${entry.name} [${caughtBy.join(', ')}]`);
		} else {
			console.log(`MISSED  ${entry.name} [missed: ${missedBy.join(', ')}; caught: ${caughtBy.join(', ') || 'none'}]`);
			failed = true;
		}
	} finally {
		writeFileSync(filePath, original);
	}
}

process.exit(failed ? 2 : 0);
