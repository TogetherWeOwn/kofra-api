#!/usr/bin/env node
import { execFileSync, spawn, spawnSync } from 'node:child_process';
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
import net from 'node:net';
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
		name: 'detach-local-worker-process',
		file: 'workers/kofra-api/e2e/lifecycle.mjs',
		from: '\t\t\t\t\tdetached: false,',
		to: '\t\t\t\t\tdetached: true,',
		check: 'unit'
	},
	{
		name: 'drop-signal-handlers-early',
		file: 'workers/kofra-api/e2e/lifecycle.mjs',
		from: '\tconst onSignal = (signal) => {\n\t\tif (signalHandled) return;\n\t\tsignalHandled = true;',
		to: '\tconst onSignal = (signal) => {\n\t\tdetachSignals();\n\t\tif (signalHandled) return;\n\t\tsignalHandled = true;',
		check: 'unit'
	},
	{
		name: 'skip-exit-fallback-when-stopping',
		file: 'workers/kofra-api/e2e/lifecycle.mjs',
		from: '\tconst cleanupSync = () => {\n\t\tif (syncCleaned) return;\n\t\tsyncCleaned = true;',
		to: '\tconst cleanupSync = () => {\n\t\tif (closed) return;\n\t\tsyncCleaned = true;',
		check: 'unit'
	},
	{
		name: 'skip-shutdown-fence-before-spawn',
		file: 'workers/kofra-api/e2e/lifecycle.mjs',
		from: '\t\t\tassertOpen();\n\t\t\tawait checkPort(port);\n\t\t\tassertOpen();',
		to: '\t\t\tawait checkPort(port);',
		check: 'unit'
	},
	{
		name: 'skip-epipe-guard',
		file: 'workers/kofra-api/e2e/lifecycle.mjs',
		from: "\t\tif (error?.code === 'EPIPE') {\n\t\t\tonSignal('SIGTERM');\n\t\t\treturn;\n\t\t}",
		to: "\t\tif (error?.code === 'NEVER_MATCH') {\n\t\t\tonSignal('SIGTERM');\n\t\t\treturn;\n\t\t}",
		check: 'unit'
	},
	{
		name: 'raw-mkdtemp-in-e2e-test',
		file: 'workers/kofra-api/e2e/tests/external-mode.mjs',
		from: "import { withTempDir } from '../lifecycle.mjs';",
		to: "import { mkdtempSync } from 'node:fs';\nimport { withTempDir } from '../lifecycle.mjs';\nvoid mkdtempSync;",
		check: 'lint',
		extraFrom: "await withTempDir('kofra-external-mode-', async (dir) => {",
		extraTo:
			"const leaked = mkdtempSync('/tmp/x');\n\t\tvoid leaked;\n\t\tawait withTempDir('kofra-external-mode-', async (dir) => {"
	},
	{
		name: 'aliased-mkdtemp-in-e2e-test',
		file: 'workers/kofra-api/e2e/tests/external-mode.mjs',
		from: "import { withTempDir } from '../lifecycle.mjs';",
		to: "import { mkdtempSync as makeTemp } from 'node:fs';\nimport { withTempDir } from '../lifecycle.mjs';\nvoid makeTemp;",
		check: 'lint',
		extraFrom: "await withTempDir('kofra-external-mode-', async (dir) => {",
		extraTo:
			"const leaked = makeTemp('/tmp/x');\n\t\tvoid leaked;\n\t\tawait withTempDir('kofra-external-mode-', async (dir) => {"
	},
	{
		name: 'raw-create-trigger-in-journey-teardown',
		file: 'workers/kofra-api/e2e/tests/journey-teardown.mjs',
		from: "const UNAVAILABLE = [503, { error: 'service_unavailable' }];",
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
		'workers/kofra-api/e2e',
		'workers/kofra-api/wrangler.toml'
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
		return spawnSync(path.join(cwd, 'node_modules/.bin/eslint'), ['workers/kofra-api/e2e/'], {
			cwd,
			encoding: 'utf8'
		});
	}
	return spawnSync(
		path.join(cwd, 'sdk/typescript/node_modules/.bin/tsc'),
		['-p', 'tools/tsconfig.e2e-lifecycle.json', '--noEmit'],
		{ cwd, encoding: 'utf8' }
	);
}

function allocatePort() {
	return new Promise((resolve, reject) => {
		const srv = net.createServer();
		srv.once('error', reject);
		srv.listen(0, '127.0.0.1', () => {
			const address = srv.address();
			const port = typeof address === 'object' && address ? address.port : 0;
			srv.close((err) => (err ? reject(err) : resolve(port)));
		});
	});
}

function listScopedProcesses(isoTmp, port) {
	if (process.platform === 'win32') return [];
	try {
		const out = execFileSync('ps', ['-eo', 'pid,args'], { encoding: 'utf8' });
		return out
			.split('\n')
			.filter((line) => {
				const pid = Number(line.trim().split(/\s+/)[0]);
				if (!pid || pid === process.pid) return false;
				return (
					/(wrangler|workerd|esbuild|e2e\/run\.mjs)/.test(line) &&
					(line.includes(isoTmp) || line.includes(String(port)))
				);
			})
			.map((line) => line.trim());
	} catch {
		return [];
	}
}

async function runRealInterruptCheck() {
	if (process.platform === 'win32') return { ok: true, detail: 'windows skipped' };
	if (!existsSync(path.join(root, 'workers/kofra-api/build'))) {
		return {
			ok: false,
			status: 2,
			detail: 'workers/kofra-api/build absent; run ./workers/kofra-api/build.sh'
		};
	}
	const workerDir = path.join(root, 'workers/kofra-api');
	const port = await allocatePort();
	const cases = [
		{
			name: 'migration',
			wait: async ({ isoTmp }) => {
				for (let i = 0; i < 200; i++) {
					if (readdirSync(isoTmp).some((f) => f.startsWith('kofra-api-e2e-'))) return;
					await new Promise((r) => setTimeout(r, 50));
				}
				throw new Error('migration state directory did not appear');
			}
		},
		{
			name: 'after-ready',
			wait: async () => {
				for (let i = 0; i < 200; i++) {
					try {
						if ((await fetch(`http://127.0.0.1:${port}/public/`)).status === 404) return;
					} catch {
						void 0;
					}
					await new Promise((r) => setTimeout(r, 100));
				}
				throw new Error('local Worker did not become ready');
			}
		},
		{
			name: 'during-billing',
			wait: async ({ out }) => {
				for (let i = 0; i < 300; i++) {
					const text = out();
					if (
						text.includes('refused when the fixture owns the workspace') ||
						text.includes('retries after:')
					) {
						return;
					}
					await new Promise((r) => setTimeout(r, 50));
				}
				throw new Error('suite did not reach active Miniflare billing tests');
			}
		}
	];

	for (const item of cases) {
		const isoTmp = mkdtempSync(path.join(tmpdir(), `kofra-self-int-${item.name}-`));
		const child = spawn(process.execPath, ['--test', 'e2e/run.mjs'], {
			cwd: workerDir,
			detached: true,
			stdio: ['ignore', 'pipe', 'pipe'],
			env: { ...process.env, TMPDIR: isoTmp, KOFRA_E2E_PORT: String(port) }
		});
		let stdout = '';
		child.stdout.on('data', (chunk) => {
			stdout += chunk.toString();
		});
		try {
			await item.wait({ isoTmp, out: () => stdout });
			process.kill(-child.pid, 'SIGINT');
			const runnerExited = await new Promise((resolve) => {
				const timer = setTimeout(() => resolve(false), 10_000);
				child.once('close', () => {
					clearTimeout(timer);
					resolve(true);
				});
			});
			if (!runnerExited) {
				return { ok: false, detail: `${item.name}: runner did not exit within 10s` };
			}
			let clean = false;
			let lastLeft = [];
			let lastProcs = [];
			let portOpen = false;
			for (let i = 0; i < 40; i++) {
				lastLeft = readdirSync(isoTmp).filter((f) => f !== 'update-check');
				lastProcs = listScopedProcesses(isoTmp, port);
				try {
					portOpen = (await fetch(`http://127.0.0.1:${port}/public/`)).status > 0;
				} catch {
					portOpen = false;
				}
				if (lastLeft.length === 0 && lastProcs.length === 0 && !portOpen) {
					clean = true;
					break;
				}
				await new Promise((r) => setTimeout(r, 100));
			}
			if (!clean) {
				for (const line of lastProcs) {
					const pid = Number(line.split(/\s+/)[0]);
					if (pid > 0 && pid !== process.pid) {
						try {
							process.kill(pid, 'SIGKILL');
						} catch {
							void 0;
						}
					}
				}
				return {
					ok: false,
					detail: `${item.name}: leftTmp=${JSON.stringify(lastLeft)} leftProcs=${lastProcs.length} portOpen=${portOpen}`
				};
			}
		} finally {
			try {
				process.kill(-child.pid, 'SIGKILL');
			} catch {
				void 0;
			}
			rmSync(isoTmp, { recursive: true, force: true });
		}
	}

	const rerunTmp = mkdtempSync(path.join(tmpdir(), 'kofra-self-rerun-'));
	try {
		const rerun = spawnSync(
			process.execPath,
			['--test', '--test-name-pattern', 'billing flag off', 'e2e/run.mjs'],
			{
				cwd: workerDir,
				encoding: 'utf8',
				timeout: 30_000,
				env: { ...process.env, TMPDIR: rerunTmp, KOFRA_E2E_PORT: String(port) }
			}
		);
		const left = readdirSync(rerunTmp).filter((f) => f !== 'update-check');
		const checkoutWrangler =
			existsSync(path.join(workerDir, '.wrangler')) ||
			existsSync(path.join(workerDir, 'e2e/.wrangler'));
		if (rerun.status !== 0 || left.length > 0 || checkoutWrangler) {
			return {
				ok: false,
				detail: `same-port rerun failed (status=${rerun.status}, left=${JSON.stringify(left)}, checkoutWrangler=${checkoutWrangler})`
			};
		}
		return { ok: true, detail: `3 phases + same-port rerun on ${port}` };
	} finally {
		rmSync(rerunTmp, { recursive: true, force: true });
	}
}

async function runWorkerDisposeMutation() {
	if (!existsSync(path.join(root, 'workers/kofra-api/build'))) return 'unbuilt';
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
				`} catch (error) {`,
				`\tconst msg = error instanceof Error ? error.message : String(error);`,
				`\tif (!/syntax error|SQLITE/i.test(msg)) {`,
				`\t\tconsole.error('UNEXPECTED_ERROR:' + msg);`,
				`\t\tprocess.exit(2);`,
				`\t}`,
				`\tconsole.log('CAUGHT_WITHOUT_DISPOSE');`,
				`}`
			].join('\n')
		);
		const child = spawn(process.execPath, [probe], {
			cwd: scratch,
			stdio: ['ignore', 'pipe', 'pipe'],
			detached: process.platform !== 'win32'
		});
		let stdout = '';
		let caughtSqlError = false;
		let hungAfterCatch = false;
		try {
			await new Promise((resolve) => {
				let exitTimer = null;
				const setupTimer = setTimeout(() => {
					resolve();
				}, 15_000);
				child.stdout.on('data', (chunk) => {
					stdout += chunk.toString();
					if (!caughtSqlError && stdout.includes('CAUGHT_WITHOUT_DISPOSE')) {
						caughtSqlError = true;
						clearTimeout(setupTimer);
						exitTimer = setTimeout(() => {
							hungAfterCatch = true;
							resolve();
						}, 2_500);
					}
				});
				child.once('exit', () => {
					clearTimeout(setupTimer);
					if (exitTimer) clearTimeout(exitTimer);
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
		if (!caughtSqlError) return 'inconclusive';
		return hungAfterCatch ? 'caught' : 'missed';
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
		const interruptResult = await runRealInterruptCheck();
		if (interruptResult.ok) {
			console.log(`ok real-interrupt (${interruptResult.detail})`);
		} else {
			console.error(
				`${interruptResult.status === 2 ? 'UNBUILT' : 'BROKEN'} real-interrupt (${interruptResult.detail})`
			);
			exitCode = interruptResult.status ?? 1;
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
		} else {
			console.error(`${disposeResult.toUpperCase()} drop-miniflare-dispose`);
			exitCode = 2;
		}
	}
} finally {
	rmSync(base, { recursive: true, force: true });
}
process.exit(exitCode);
