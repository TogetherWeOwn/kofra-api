#!/usr/bin/env node
import { spawn, spawnSync } from 'node:child_process';
import {
	cpSync,
	existsSync,
	mkdirSync,
	mkdtempSync,
	readFileSync,
	rmSync,
	symlinkSync,
	writeFileSync
} from 'node:fs';
import { tmpdir } from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '../../..');

const BREAKS = [
	{
		name: 'skip-remaining-cleanups-on-error',
		file: 'workers/kofra-api/e2e/lifecycle.mjs',
		from: '\t\t\ttry {\n\t\t\t\tawait entry.undo();\n\t\t\t} catch (error) {\n\t\t\t\terrors.push(error);\n\t\t\t}',
		to: '\t\t\tawait entry.undo();',
		check: 'unit'
	},
	{
		name: 'call-cleanup-when-worker-unready',
		file: 'workers/kofra-api/e2e/lifecycle.mjs',
		from: 'const shouldCleanRows = Boolean(external) || (ready && !failedSetup);',
		to: 'const shouldCleanRows = true;',
		check: 'unit'
	},
	{
		name: 'write-dev-vars-into-checkout',
		file: 'workers/kofra-api/e2e/lifecycle.mjs',
		from: "path.join(ownedState, '.dev.vars'),",
		to: "path.join(root, '.dev.vars'),",
		check: 'unit'
	},
	{
		name: 'defer-journey-teardown-after-setup',
		file: 'workers/kofra-api/e2e/lifecycle.mjs',
		from: "\t\tif (onReset) scope.defer('journey.reset', onReset);\n\t\tscope.defer('journey.teardown', teardown);\n\t\tconst fixture = await setup(scope);",
		to: "\t\tif (onReset) scope.defer('journey.reset', onReset);\n\t\tconst fixture = await setup(scope);\n\t\tscope.defer('journey.teardown', teardown);",
		check: 'unit'
	},
	{
		name: 'drop-scope-brand-check',
		file: 'workers/kofra-api/e2e/lifecycle.mjs',
		from: "if (!value || typeof value !== 'object' || !(SCOPE_BRAND in value)) {",
		to: "if (!value || typeof value !== 'object') {",
		check: 'unit'
	},
	{
		name: 'raw-mkdtemp-in-e2e-test',
		file: 'workers/kofra-api/e2e/tests/external-mode.mjs',
		from: "import { withTempDir } from '../lifecycle.mjs';",
		to: "import { mkdtempSync } from 'node:fs';\nimport { withTempDir } from '../lifecycle.mjs';\nvoid mkdtempSync;",
		check: 'lint',
		extraFrom: "await withTempDir('kofra-external-mode-', async (dir) => {",
		extraTo: "const leaked = mkdtempSync('/tmp/x');\n\t\tvoid leaked;\n\t\tawait withTempDir('kofra-external-mode-', async (dir) => {"
	},
	{
		name: 'raw-create-trigger-in-journey-teardown',
		file: 'workers/kofra-api/e2e/tests/journey-teardown.mjs',
		from: 'const UNAVAILABLE = [503, { error: \'service_unavailable\' }];',
		to: "const UNAVAILABLE = [503, { error: 'service_unavailable' }];\nvoid 'CREATE TRIGGER leaked BEFORE INSERT ON api_audit BEGIN SELECT 1; END';",
		check: 'lint'
	},
	{
		name: 'type-mismatch-in-lifecycle',
		file: 'workers/kofra-api/e2e/lifecycle.mjs',
		from: 'return { base, stateDir: ownedState, ready: true };',
		to: 'return { base, stateDir: 12345, ready: true };',
		check: 'typecheck'
	}
];

function copyWorkspace(dest) {
	for (const rel of [
		'package.json',
		'eslint.config.js',
		'tools/lint/e2e-fixture-lifecycle.mjs',
		'tools/tsconfig.e2e-lifecycle.json',
		'test/e2e-lifecycle.test.mjs',
		'workers/kofra-api/e2e'
	]) {
		const target = path.join(dest, rel);
		mkdirSync(path.dirname(target), { recursive: true });
		cpSync(path.join(root, rel), target, { recursive: true });
	}
	symlinkSync(path.join(root, 'node_modules'), path.join(dest, 'node_modules'));
	mkdirSync(path.join(dest, 'sdk/typescript'), { recursive: true });
	symlinkSync(
		path.join(root, 'sdk/typescript/node_modules'),
		path.join(dest, 'sdk/typescript/node_modules')
	);
}

function runCheck(cwd, kind) {
	if (kind === 'unit') {
		return spawnSync(process.execPath, ['--test', 'test/e2e-lifecycle.test.mjs'], {
			cwd,
			encoding: 'utf8'
		});
	}
	if (kind === 'lint') {
		return spawnSync(
			path.join(cwd, 'node_modules/.bin/eslint'),
			['workers/kofra-api/e2e/'],
			{ cwd, encoding: 'utf8' }
		);
	}
	return spawnSync(
		path.join(cwd, 'sdk/typescript/node_modules/.bin/tsc'),
		['-p', 'tools/tsconfig.e2e-lifecycle.json', '--noEmit'],
		{ cwd, encoding: 'utf8' }
	);
}

async function runWorkerDisposeMutation() {
	if (!existsSync(path.join(root, 'workers/kofra-api/build'))) return 'skipped';
	const scratch = mkdtempSync(path.join(tmpdir(), 'kofra-dispose-break-'));
	try {
		cpSync(path.join(root, 'workers/kofra-api/e2e'), path.join(scratch, 'workers/kofra-api/e2e'), {
			recursive: true
		});
		for (const rel of [
			'workers/kofra-api/build',
			'workers/kofra-api/entry.mjs',
			'workers/kofra-api/private-fetch.mjs',
			'workers/kofra-api/request-log.mjs',
			'workers/kofra-api/cost-telemetry',
			'workers/kofra-api/wrangler.toml',
			'workers/kofra-api/node_modules',
			'node_modules',
			'tools',
			'test',
			'migrations'
		]) {
			const target = path.join(scratch, rel);
			mkdirSync(path.dirname(target), { recursive: true });
			symlinkSync(path.join(root, rel), target);
		}
		const guardFile = path.join(scratch, 'workers/kofra-api/e2e/tests/checkout-guard.mjs');
		const source = readFileSync(guardFile, 'utf8');
		const line = "scope.defer('miniflare.dispose', () => mf.dispose());";
		if (!source.includes(line)) return 'gone';
		writeFileSync(guardFile, source.replace(line, 'void mf;'));
		const badDir = path.join(scratch, 'bad-migrations');
		mkdirSync(badDir, { recursive: true });
		writeFileSync(path.join(badDir, '0001_bad.sql'), 'THIS IS NOT VALID SQL;');
		const probe = path.join(scratch, 'probe.mjs');
		writeFileSync(
			probe,
			[
				`import { withBillingWorker } from './workers/kofra-api/e2e/tests/checkout-guard.mjs';`,
				`try {`,
				`\tawait withBillingWorker({ migrationsDir: ${JSON.stringify(badDir)} }, () => {});`,
				`} catch {`,
				`\tconsole.log('CAUGHT_WITHOUT_DISPOSE');`,
				`}`
			].join('\n')
		);
		const child = spawn(process.execPath, [probe], {
			cwd: scratch,
			stdio: 'ignore',
			detached: process.platform !== 'win32'
		});
		let timedOut = false;
		try {
			await new Promise((resolve) => {
				const timer = setTimeout(() => {
					timedOut = true;
					resolve();
				}, 3_000);
				child.once('exit', () => {
					clearTimeout(timer);
					resolve();
				});
			});
		} finally {
			if (child.exitCode === null && child.signalCode === null && child.pid) {
				try {
					if (process.platform !== 'win32') process.kill(-child.pid, 'SIGKILL');
					else child.kill('SIGKILL');
				} catch {
					void 0;
				}
				await new Promise((resolve) => child.once('exit', resolve));
			}
		}
		return timedOut ? 'caught' : 'missed';
	} finally {
		rmSync(scratch, { recursive: true, force: true });
	}
}

const base = mkdtempSync(path.join(tmpdir(), 'kofra-verify-e2e-lifecycle-'));
let exitCode = 0;
try {
	copyWorkspace(base);
	for (const kind of ['unit', 'lint', 'typecheck']) {
		const res = runCheck(base, kind);
		if (res.status !== 0) {
			console.error(`BROKEN ${kind}\n${res.stdout}\n${res.stderr}`);
			process.exitCode = 1;
			exitCode = 1;
		} else {
			console.log(`ok ${kind}`);
		}
	}
	if (exitCode === 0) {
		for (const item of BREAKS) {
			const dir = mkdtempSync(path.join(tmpdir(), `kofra-break-${item.name}-`));
			try {
				copyWorkspace(dir);
				const file = path.join(dir, item.file);
				let text = readFileSync(file, 'utf8');
				if (!text.includes(item.from)) {
					console.error(`GONE ${item.name} (${item.file})`);
					exitCode = 2;
					continue;
				}
				text = text.replace(item.from, item.to);
				if (item.extraFrom) {
					if (!text.includes(item.extraFrom)) {
						console.error(`GONE ${item.name} extra (${item.file})`);
						exitCode = 2;
						continue;
					}
					text = text.replace(item.extraFrom, item.extraTo);
				}
				writeFileSync(file, text);
				const res = runCheck(dir, item.check);
				if (res.status === 0) {
					console.error(`MISSED ${item.name} (${item.check})`);
					exitCode = 2;
				} else {
					console.log(`caught ${item.name} (${item.check})`);
				}
			} finally {
				rmSync(dir, { recursive: true, force: true });
			}
		}
		const disposeResult = await runWorkerDisposeMutation();
		if (disposeResult === 'caught') {
			console.log('caught drop-miniflare-dispose (worker-exit)');
		} else if (disposeResult === 'skipped') {
			console.log('skipped drop-miniflare-dispose (workers/kofra-api/build absent)');
		} else {
			console.error(`${disposeResult.toUpperCase()} drop-miniflare-dispose`);
			exitCode = 2;
		}
	}
} finally {
	rmSync(base, { recursive: true, force: true });
}
process.exit(exitCode);
