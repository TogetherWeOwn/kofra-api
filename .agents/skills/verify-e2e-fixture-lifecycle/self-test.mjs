#!/usr/bin/env node
import { execFileSync, spawn } from 'node:child_process';
import {
	cpSync,
	existsSync,
	lstatSync,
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

const activeDetachedPids = new Set();
const activeTempDirs = new Set();
let shuttingDown = false;
let shutdownPromise = null;

function makeTempDir(prefix) {
	const dir = mkdtempSync(path.join(tmpdir(), prefix));
	activeTempDirs.add(dir);
	return dir;
}

function removeTempDir(dir) {
	activeTempDirs.delete(dir);
	rmSync(dir, { recursive: true, force: true, maxRetries: 10, retryDelay: 50 });
}

function signalDetachedPid(pid, signal) {
	if (!pid || pid <= 0) return;
	try {
		if (process.platform !== 'win32') process.kill(-pid, signal);
		else process.kill(pid, signal);
	} catch {
		void 0;
	}
}

function isDetachedTreeAlive(pid) {
	if (!pid || pid <= 0) return false;
	try {
		if (process.platform !== 'win32') process.kill(-pid, 0);
		else process.kill(pid, 0);
		return true;
	} catch {
		return false;
	}
}

function trackDetachedChild(child) {
	if (child.pid) activeDetachedPids.add(child.pid);
	return child;
}

function untrackDetachedChild(child) {
	if (child.pid) activeDetachedPids.delete(child.pid);
}

function readLinuxProcStat(pid, { strict = false } = {}) {
	try {
		const stat = readFileSync(`/proc/${pid}/stat`, 'utf8');
		const closeParen = stat.lastIndexOf(')');
		if (closeParen === -1) return null;
		const fields = stat.slice(closeParen + 2).split(' ');
		const state = fields[0];
		const ppid = Number(fields[1]);
		const pgrp = Number(fields[2]);
		const startTime = fields[19] ?? '';
		if (!Number.isFinite(ppid) || !Number.isFinite(pgrp)) return null;
		return { state, ppid, pgrp, startTime };
	} catch (error) {
		const code = error && typeof error === 'object' && 'code' in error ? error.code : '';
		if (strict && code !== 'ENOENT' && code !== 'ESRCH') {
			throw new InconclusiveError(
				`process stat failed for ${pid} (${error instanceof Error ? error.message : String(error)})`,
				{ cause: error }
			);
		}
		return null;
	}
}

function readLinuxCmdline(pid) {
	try {
		const raw = readFileSync(`/proc/${pid}/cmdline`, 'utf8');
		return raw.replaceAll('\0', ' ').trim();
	} catch (error) {
		const code = error && typeof error === 'object' && 'code' in error ? error.code : '';
		if (code === 'ENOENT' || code === 'ESRCH') return null;
		throw new InconclusiveError(
			`process cmdline failed for ${pid} (${error instanceof Error ? error.message : String(error)})`,
			{ cause: error }
		);
	}
}

function getSelfPgid() {
	if (process.platform !== 'linux') return 0;
	return readLinuxProcStat(process.pid)?.pgrp ?? 0;
}

function isOwnedPidAlive(pid) {
	if (!pid || pid <= 0) return false;
	if (process.platform === 'linux') {
		const info = readLinuxProcStat(pid);
		return info !== null && info.state !== 'Z';
	}
	try {
		process.kill(pid, 0);
		return true;
	} catch {
		return false;
	}
}

function signalOwnedPid(pid, signal) {
	if (!pid || pid <= 0 || pid === process.pid || pid === process.ppid) return;
	try {
		process.kill(pid, signal);
	} catch {
		void 0;
	}
}

function collectOwnedTree(seedPids, ownedGroups, ownedPids) {
	if (process.platform !== 'linux' || seedPids.size === 0) return;
	const selfPgid = getSelfPgid();
	const childrenByParent = new Map();
	let entries;
	try {
		entries = readdirSync('/proc');
	} catch {
		return;
	}
	for (const entry of entries) {
		if (!/^\d+$/.test(entry)) continue;
		const pid = Number(entry);
		if (!pid || pid === process.pid || pid === process.ppid) continue;
		const info = readLinuxProcStat(pid);
		if (!info || info.state === 'Z') continue;
		const list = childrenByParent.get(info.ppid);
		if (list) list.push({ pid, pgrp: info.pgrp });
		else childrenByParent.set(info.ppid, [{ pid, pgrp: info.pgrp }]);
	}
	const queue = [...seedPids];
	const visited = new Set(queue);
	while (queue.length > 0) {
		const parent = queue.shift();
		const kids = childrenByParent.get(parent);
		if (!kids) continue;
		for (const { pid, pgrp } of kids) {
			if (visited.has(pid)) continue;
			visited.add(pid);
			ownedPids.add(pid);
			if (pgrp === pid && pgrp !== selfPgid) {
				ownedGroups.add(pgrp);
			}
			queue.push(pid);
		}
	}
}

function cleanupSelfSync() {
	const ownedGroups = new Set(activeDetachedPids);
	const ownedPids = new Set(activeDetachedPids);
	collectOwnedTree(ownedPids, ownedGroups, ownedPids);
	for (const pgid of ownedGroups) {
		signalDetachedPid(pgid, 'SIGKILL');
	}
	for (const pid of ownedPids) {
		signalOwnedPid(pid, 'SIGKILL');
	}
	activeDetachedPids.clear();
	for (const dir of [...activeTempDirs]) {
		try {
			rmSync(dir, { recursive: true, force: true, maxRetries: 10, retryDelay: 50 });
		} catch {
			void 0;
		}
	}
	activeTempDirs.clear();
}

async function stopActiveChildren() {
	const ownedGroups = new Set(activeDetachedPids);
	const ownedPids = new Set(activeDetachedPids);
	const signaledGroups = new Set();
	const signaledPids = new Set();
	const signalOwned = (signal, force = false) => {
		collectOwnedTree(ownedPids, ownedGroups, ownedPids);
		let alive = false;
		for (const pgid of ownedGroups) {
			if (!isDetachedTreeAlive(pgid)) continue;
			alive = true;
			if (force || !signaledGroups.has(pgid)) {
				signaledGroups.add(pgid);
				signalDetachedPid(pgid, signal);
			}
		}
		for (const pid of ownedPids) {
			if (!isOwnedPidAlive(pid)) continue;
			alive = true;
			if (force || !signaledPids.has(pid)) {
				signaledPids.add(pid);
				signalOwnedPid(pid, signal);
			}
		}
		return alive;
	};
	if (!signalOwned('SIGINT')) return;
	const graceDeadline = Date.now() + 2_500;
	while (Date.now() < graceDeadline && signalOwned('SIGINT')) {
		await new Promise((r) => setTimeout(r, 25));
	}
	if (signalOwned('SIGKILL', true)) {
		const killDeadline = Date.now() + 500;
		while (Date.now() < killDeadline && signalOwned('SIGKILL', true)) {
			await new Promise((r) => setTimeout(r, 25));
		}
	}
}

function onSelfSignal(signal) {
	if (shuttingDown) return;
	shuttingDown = true;
	shutdownPromise = stopActiveChildren()
		.catch(() => undefined)
		.finally(() => {
			cleanupSelfSync();
			process.off('SIGINT', onSelfSignal);
			process.off('SIGTERM', onSelfSignal);
			process.off('SIGHUP', onSelfSignal);
			process.off('exit', cleanupSelfSync);
			try {
				process.kill(process.pid, signal);
			} catch {
				process.exit(signal === 'SIGINT' ? 130 : signal === 'SIGHUP' ? 129 : 143);
			}
		});
}

const isMain =
	Boolean(process.argv[1]) && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url);

class InconclusiveError extends Error {}

const BREAKS = [
	{
		name: 'skip-remaining-cleanups-on-error',
		file: 'workers/kofra-api/e2e/lifecycle.mjs',
		from: '\t\t\t\ttry {\n\t\t\t\t\tawait entry.undo();\n\t\t\t\t} catch (error) {\n\t\t\t\t\terrors.push(error);\n\t\t\t\t}',
		to: '\t\t\t\tawait entry.undo();',
		check: 'unit',
		expect:
			/✖ withLifecycle runs cleanups in LIFO order on partial setup, body throw, and cleanup errors[\s\S]*ERR_ASSERTION/
	},
	{
		name: 'drop-test-context-cleanup',
		file: 'workers/kofra-api/e2e/lifecycle.mjs',
		from: '\tconst unregisterTest = registerTestCleanup(activeTest, runCleanups);',
		to: '\tvoid activeTest;\n\tconst unregisterTest = () => {};',
		check: 'unit',
		expect:
			/✖ withLifecycle runs deferred cleanups when a node:test case times out[\s\S]*(ERR_ASSERTION|timed out)/
	},
	{
		name: 'unregister-test-cleanup-before-await',
		file: 'workers/kofra-api/e2e/lifecycle.mjs',
		from: '\t/** @type {unknown[]} */\n\tlet cleanupErrors;\n\ttry {\n\t\tcleanupErrors = await runCleanups();\n\t} finally {\n\t\tunregisterTest();\n\t}',
		to: '\tunregisterTest();\n\tconst cleanupErrors = await runCleanups();',
		check: 'unit',
		expect:
			/✖ withLifecycle keeps test cleanup registered until deferred cleanups finish on timeout[\s\S]*ERR_ASSERTION/
	},
	{
		name: 'drop-trigger-before-create',
		file: 'workers/kofra-api/e2e/lifecycle.mjs',
		from: "\t\t\tawait db\n\t\t\t\t.prepare(`CREATE TRIGGER ${name} ${clause} BEGIN SELECT RAISE(ABORT, 'injected'); END`)\n\t\t\t\t.run();\n\t\t\tconst drop = async () => {\n\t\t\t\tawait db.prepare(`DROP TRIGGER IF EXISTS ${name}`).run();\n\t\t\t};\n\t\t\tif (closed) {\n\t\t\t\tawait drop();\n\t\t\t\tthrow new Error(`Cannot register cleanup \"drop-trigger:${name}\" after lifecycle closed`);\n\t\t\t}\n\t\t\tscope.defer(`drop-trigger:${name}`, drop);",
		to: "\t\t\tscope.defer(`drop-trigger:${name}`, async () => {\n\t\t\t\tawait db.prepare(`DROP TRIGGER IF EXISTS ${name}`).run();\n\t\t\t});\n\t\t\tawait db\n\t\t\t\t.prepare(`CREATE TRIGGER ${name} ${clause} BEGIN SELECT RAISE(ABORT, 'injected'); END`)\n\t\t\t\t.run();",
		check: 'unit',
		expect:
			/✖ withTrigger preserves an enclosing trigger when a duplicate CREATE TRIGGER fails[\s\S]*ERR_ASSERTION/
	},
	{
		name: 'skip-ready-token-check',
		file: 'workers/kofra-api/e2e/lifecycle.mjs',
		from: "\t\t\t\t\t\t\tif (\n\t\t\t\t\t\t\t\tbody.ready_token === readyToken &&\n\t\t\t\t\t\t\t\t'public_status' in body &&\n\t\t\t\t\t\t\t\tbody.public_status === 404\n\t\t\t\t\t\t\t) {",
		to: '\t\t\t\t\t\t\tif (true) {',
		check: 'unit',
		expect:
			/✖ refuses a competing listener that answers 404 or a different run token and skips cleanup[\s\S]*ERR_ASSERTION/
	},
	{
		name: 'call-cleanup-when-worker-unready',
		file: 'workers/kofra-api/e2e/lifecycle.mjs',
		from: 'const shouldCleanRows = Boolean(external) || (ready && !failedSetup);',
		to: 'const shouldCleanRows = true;',
		check: 'unit',
		expect:
			/✖ migration failure cleans temp state dir, keeps checkout untouched, and skips \/__test\/cleanup[\s\S]*ERR_ASSERTION/
	},
	{
		name: 'write-dev-vars-into-checkout',
		file: 'workers/kofra-api/e2e/lifecycle.mjs',
		from: "path.join(ownedState, '.dev.vars'),",
		to: "path.join(root, '.dev.vars'),",
		check: 'unit',
		expect:
			/✖ migration failure cleans temp state dir, keeps checkout untouched, and skips \/__test\/cleanup[\s\S]*ERR_ASSERTION/
	},
	{
		name: 'defer-journey-teardown-after-setup',
		file: 'workers/kofra-api/e2e/lifecycle.mjs',
		from: "\t\tif (onReset) scope.defer('journey.reset', onReset);\n\t\tscope.defer('journey.teardown', async () => {",
		to: "\t\tif (onReset) scope.defer('journey.reset', onReset);\n\t\tif (false) scope.defer('journey.teardown', async () => {",
		check: 'unit',
		expect:
			/✖ withJourneyFixture runs teardown and onReset on partial setup throw, body throw, and teardown error[\s\S]*ERR_ASSERTION/
	},
	{
		name: 'run-journey-body-after-cancel',
		file: 'workers/kofra-api/e2e/lifecycle.mjs',
		from: "\t\tif (scope.closed) {\n\t\t\tthrow new Error('journey fixture cancelled during setup');\n\t\t}",
		to: '\t\tvoid scope.closed;',
		check: 'unit',
		expect:
			/✖ withJourneyFixture coordinates teardown with slow setup and skips body after timeout[\s\S]*ERR_ASSERTION/
	},
	{
		name: 'drop-scope-brand-check',
		file: 'workers/kofra-api/e2e/lifecycle.mjs',
		from: "if (!value || typeof value !== 'object' || !(SCOPE_BRAND in value)) {",
		to: "if (!value || typeof value !== 'object') {",
		check: 'unit',
		expect: /✖ assertLifecycleScope rejects unbranded and forged objects[\s\S]*ERR_ASSERTION/
	},
	{
		name: 'detach-local-worker-process',
		file: 'workers/kofra-api/e2e/lifecycle.mjs',
		from: '\t\t\t\t\tdetached: false,',
		to: '\t\t\t\t\tdetached: true,',
		check: 'unit',
		expect:
			/✖ unresponsive child escalates SIGINT to SIGKILL before removing stateDir, spawns attached, and stop is idempotent[\s\S]*ERR_ASSERTION/
	},
	{
		name: 'drop-signal-handlers-early',
		file: 'workers/kofra-api/e2e/lifecycle.mjs',
		from: '\tconst onSignal = (signal) => {\n\t\tif (signalHandled) return;\n\t\tsignalHandled = true;',
		to: '\tconst onSignal = (signal) => {\n\t\tdetachSignals();\n\t\tif (signalHandled) return;\n\t\tsignalHandled = true;',
		check: 'unit',
		expect:
			/✖ SIGINT followed by SIGTERM keeps handlers until cleanup finishes and exits once[\s\S]*ERR_ASSERTION/
	},
	{
		name: 'drop-sighup-handler',
		file: 'workers/kofra-api/e2e/lifecycle.mjs',
		from: "\t\tsignals.on('SIGHUP', onSignal);",
		to: "\t\tvoid 'SIGHUP';",
		check: 'unit',
		expect:
			/✖ SIGINT followed by SIGHUP \(session-leader exit\) finishes cleanup before exiting[\s\S]*ERR_ASSERTION/
	},
	{
		name: 'detach-signals-before-exit-cleanups',
		file: 'workers/kofra-api/e2e/lifecycle.mjs',
		from: '\t\t\t\tif (signalHandled && signals === process) runActiveExitCleanups();\n\t\t\t\tdetachSignals();',
		to: '\t\t\t\tdetachSignals();\n\t\t\t\tif (signalHandled && signals === process) runActiveExitCleanups();',
		check: 'unit',
		expect:
			/✖ signal handlers stay attached through stop\(\) and active exit cleanups before detaching[\s\S]*ERR_ASSERTION/
	},
	{
		name: 'drop-cleanup-abort',
		file: 'workers/kofra-api/e2e/lifecycle.mjs',
		from: '\t\tcleanupAbort?.abort();',
		to: '\t\tvoid cleanupAbort;',
		check: 'unit',
		expect: /✖ stalled cleanup fetch times out and aborts immediately on SIGINT[\s\S]*ERR_ASSERTION/
	},
	{
		name: 'skip-exit-fallback-when-stopping',
		file: 'workers/kofra-api/e2e/lifecycle.mjs',
		from: '\tconst cleanupSync = () => {\n\t\tif (syncCleaned) return;\n\t\tsyncCleaned = true;',
		to: '\tconst cleanupSync = () => {\n\t\tif (closed) return;\n\t\tsyncCleaned = true;',
		check: 'unit',
		expect:
			/✖ exit event firing mid-stop still runs cleanupSync and removes \.dev\.vars and stateDir[\s\S]*ERR_ASSERTION/
	},
	{
		name: 'skip-shutdown-fence-before-spawn',
		file: 'workers/kofra-api/e2e/lifecycle.mjs',
		from: '\t\t\tassertOpen();\n\t\t\tawait checkPort(port);\n\t\t\tassertOpen();',
		to: '\t\t\tawait checkPort(port);',
		check: 'unit',
		expect:
			/✖ shutdown fences prevent spawning after migration or accepting readiness after stop begins[\s\S]*ERR_ASSERTION/
	},
	{
		name: 'skip-epipe-guard',
		file: 'workers/kofra-api/e2e/lifecycle.mjs',
		from: "\t\tif (error?.code === 'EPIPE' || error?.code === 'EIO') {\n\t\t\tonSignal('SIGTERM');\n\t\t\treturn;\n\t\t}",
		to: "\t\tif (error?.code === 'NEVER_MATCH') {\n\t\t\tonSignal('SIGTERM');\n\t\t\treturn;\n\t\t}",
		check: 'unit',
		expect:
			/✖ EPIPE on closed runner stdout\/stderr triggers shutdown cleanup instead of aborting[\s\S]*ERR_ASSERTION/
	},
	{
		name: 'raw-mkdtemp-in-e2e-test',
		file: 'workers/kofra-api/e2e/tests/external-mode.mjs',
		from: "import { withTempDir } from '../lifecycle.mjs';",
		to: "import { mkdtempSync } from 'node:fs';\nimport { withTempDir } from '../lifecycle.mjs';\nvoid mkdtempSync;",
		check: 'lint',
		extraFrom: "await withTempDir('kofra-external-mode-', async (dir) => {",
		extraTo:
			"const leaked = mkdtempSync('/tmp/x');\n\t\tvoid leaked;\n\t\tawait withTempDir('kofra-external-mode-', async (dir) => {",
		expect: /withTempDir[\s\S]*kofra\/e2e-fixture-lifecycle/
	},
	{
		name: 'aliased-mkdtemp-in-e2e-test',
		file: 'workers/kofra-api/e2e/tests/external-mode.mjs',
		from: "import { withTempDir } from '../lifecycle.mjs';",
		to: "import { mkdtempSync as makeTemp } from 'node:fs';\nimport { withTempDir } from '../lifecycle.mjs';\nvoid makeTemp;",
		check: 'lint',
		extraFrom: "await withTempDir('kofra-external-mode-', async (dir) => {",
		extraTo:
			"const leaked = makeTemp('/tmp/x');\n\t\tvoid leaked;\n\t\tawait withTempDir('kofra-external-mode-', async (dir) => {",
		expect: /withTempDir[\s\S]*kofra\/e2e-fixture-lifecycle/
	},
	{
		name: 'destructured-param-spawn-in-e2e-test',
		file: 'workers/kofra-api/e2e/tests/external-mode.mjs',
		from: "import { withTempDir } from '../lifecycle.mjs';",
		to: "import { withTempDir } from '../lifecycle.mjs';\nfunction leakedSpawn({ spawn: launch }) { return launch('wrangler', ['dev']); }\nvoid leakedSpawn;",
		check: 'lint',
		expect: /createLocalWorkerLifecycle[\s\S]*kofra\/e2e-fixture-lifecycle/
	},
	{
		name: 'raw-create-trigger-in-journey-teardown',
		file: 'workers/kofra-api/e2e/tests/journey-teardown.mjs',
		from: "const UNAVAILABLE = [503, { error: 'service_unavailable' }];",
		to: "const UNAVAILABLE = [503, { error: 'service_unavailable' }];\nvoid 'CREATE TRIGGER leaked BEFORE INSERT ON api_audit BEGIN SELECT 1; END';",
		check: 'lint',
		expect: /withTrigger[\s\S]*kofra\/e2e-fixture-lifecycle/
	},
	{
		name: 'type-mismatch-in-lifecycle',
		file: 'workers/kofra-api/e2e/lifecycle.mjs',
		from: 'return { base, stateDir: ownedState, ready: true };',
		to: 'return { base, stateDir: 12345, ready: true };',
		check: 'typecheck',
		expect: /error TS2322:.*Type 'number' is not assignable to type 'string'/s
	}
];

export function copyWorkspace(dest) {
	for (const rel of [
		'package.json',
		'eslint.config.js',
		'tools/lint',
		'tools/tsconfig.e2e-lifecycle.json',
		'test/e2e-lifecycle.test.mjs',
		'.agents/skills/verify-e2e-fixture-lifecycle/self-test.mjs',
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

async function runCheck(cwd, kind) {
	if (shuttingDown) return { status: null, signal: 'SIGINT', error: null, stdout: '', stderr: '' };
	const [cmd, args] =
		kind === 'unit'
			? [process.execPath, ['--test', '--test-reporter=spec', 'test/e2e-lifecycle.test.mjs']]
			: kind === 'lint'
				? [path.join(cwd, 'node_modules/.bin/eslint'), ['workers/kofra-api/e2e/']]
				: [
						path.join(cwd, 'sdk/typescript/node_modules/.bin/tsc'),
						['-p', 'tools/tsconfig.e2e-lifecycle.json', '--noEmit']
					];
	const checkTmp = makeTempDir('kofra-check-tmp-');
	const child = trackDetachedChild(
		spawn(cmd, args, {
			cwd,
			detached: process.platform !== 'win32',
			stdio: ['ignore', 'pipe', 'pipe'],
			env: { ...process.env, TMPDIR: checkTmp }
		})
	);
	let stdout = '';
	let stderr = '';
	child.stdout.on('data', (chunk) => {
		stdout += chunk.toString();
	});
	child.stderr.on('data', (chunk) => {
		stderr += chunk.toString();
	});
	try {
		return await new Promise((resolve) => {
			child.once('error', (error) => {
				resolve({
					status: null,
					signal: null,
					error: error.message,
					stdout,
					stderr: `${stderr}\n${error.message}`.trim()
				});
			});
			child.once('close', (code, signal) => {
				resolve({ status: code, signal, error: null, stdout, stderr });
			});
		});
	} finally {
		if (!shuttingDown) {
			signalDetachedPid(child.pid, 'SIGKILL');
			untrackDetachedChild(child);
			removeTempDir(checkTmp);
		}
	}
}

export function allocatePort() {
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

export function collectOwnedProcesses(ownedGroups, ownedPids, { requireArgs = false } = {}) {
	if (process.platform === 'win32') return [];
	if (ownedGroups.size === 0 && ownedPids.size === 0) return [];
	const selfPgid = getSelfPgid();
	if (process.platform === 'linux') {
		let entries;
		try {
			entries = readdirSync('/proc');
		} catch (error) {
			throw new InconclusiveError(
				`process inspection failed (${error instanceof Error ? error.message : String(error)})`,
				{ cause: error }
			);
		}
		const procByPid = new Map();
		const childrenByParent = new Map();
		for (const entry of entries) {
			if (!/^\d+$/.test(entry)) continue;
			const pid = Number(entry);
			if (!pid || pid === process.pid || pid === process.ppid) continue;
			const info = readLinuxProcStat(pid, { strict: true });
			if (!info || info.state === 'Z') continue;
			procByPid.set(pid, info);
			const list = childrenByParent.get(info.ppid);
			if (list) list.push(pid);
			else childrenByParent.set(info.ppid, [pid]);
		}
		const queue = [];
		const visited = new Set();
		for (const [pid, recordedStart] of [...ownedPids.entries()]) {
			const info = procByPid.get(pid);
			if (!info) continue;
			if (recordedStart && recordedStart !== info.startTime) {
				ownedPids.delete(pid);
				continue;
			}
			if (!recordedStart) ownedPids.set(pid, info.startTime);
			visited.add(pid);
			queue.push(pid);
		}
		for (const [pid, info] of procByPid.entries()) {
			if (visited.has(pid)) continue;
			if (ownedGroups.has(info.pgrp)) {
				visited.add(pid);
				ownedPids.set(pid, info.startTime);
				queue.push(pid);
			}
		}
		const live = [];
		while (queue.length > 0) {
			const pid = queue.shift();
			const info = procByPid.get(pid);
			if (!info) continue;
			ownedPids.set(pid, info.startTime);
			if (info.pgrp === pid && info.pgrp !== selfPgid) {
				ownedGroups.add(info.pgrp);
			}
			const args = requireArgs ? (readLinuxCmdline(pid) ?? '') : '';
			live.push({ pid, pgrp: info.pgrp, args });
			const kids = childrenByParent.get(pid);
			if (!kids) continue;
			for (const kid of kids) {
				if (visited.has(kid)) continue;
				visited.add(kid);
				queue.push(kid);
			}
		}
		return live;
	}
	let out;
	try {
		out = execFileSync('ps', ['-eo', 'pid=,ppid=,pgid=,args='], {
			encoding: 'utf8',
			maxBuffer: 64 * 1024 * 1024
		});
	} catch (error) {
		throw new InconclusiveError(
			`process inspection failed (${error instanceof Error ? error.message : String(error)})`,
			{ cause: error }
		);
	}
	const procByPid = new Map();
	const childrenByParent = new Map();
	for (const line of out.split('\n')) {
		const match = /^\s*(\d+)\s+(\d+)\s+(\d+)\s*(.*)$/.exec(line);
		if (!match) continue;
		const pid = Number(match[1]);
		const ppid = Number(match[2]);
		const pgrp = Number(match[3]);
		if (!pid || pid === process.pid || pid === process.ppid) continue;
		procByPid.set(pid, { ppid, pgrp, args: match[4].trim() });
		const list = childrenByParent.get(ppid);
		if (list) list.push(pid);
		else childrenByParent.set(ppid, [pid]);
	}
	const queue = [];
	const visited = new Set();
	for (const pid of ownedPids.keys()) {
		if (!procByPid.has(pid)) continue;
		visited.add(pid);
		queue.push(pid);
	}
	for (const [pid, info] of procByPid.entries()) {
		if (visited.has(pid)) continue;
		if (ownedGroups.has(info.pgrp)) {
			visited.add(pid);
			ownedPids.set(pid, '');
			queue.push(pid);
		}
	}
	const live = [];
	while (queue.length > 0) {
		const pid = queue.shift();
		const info = procByPid.get(pid);
		if (!info) continue;
		ownedPids.set(pid, '');
		if (info.pgrp === pid && info.pgrp !== selfPgid) {
			ownedGroups.add(info.pgrp);
		}
		live.push({ pid, pgrp: info.pgrp, args: info.args });
		const kids = childrenByParent.get(pid);
		if (!kids) continue;
		for (const kid of kids) {
			if (visited.has(kid)) continue;
			visited.add(kid);
			queue.push(kid);
		}
	}
	return live;
}

function localWorkerEnv(extra) {
	const env = { ...process.env, ...extra };
	delete env.KOFRA_E2E_URL;
	delete env.KOFRA_E2E_API;
	delete env.KOFRA_E2E_OPERATOR;
	delete env.KOFRA_E2E_OPERATOR_TOKEN;
	delete env.NODE_TEST_CONTEXT;
	return env;
}

export function snapshotDir(dir) {
	if (!existsSync(dir)) return null;
	const entries = [];
	const walk = (current, prefix) => {
		for (const entry of readdirSync(current, { withFileTypes: true }).sort((a, b) =>
			a.name.localeCompare(b.name)
		)) {
			const rel = prefix ? `${prefix}/${entry.name}` : entry.name;
			const full = path.join(current, entry.name);
			const stat = lstatSync(full);
			entries.push(`${rel}:${stat.mode}:${stat.size}:${stat.mtimeMs}`);
			if (entry.isDirectory()) walk(full, rel);
		}
	};
	walk(dir, '');
	return entries.join('\n');
}

export async function runRealInterruptCheck({ port: requestedPort } = {}) {
	if (process.platform === 'win32') return { ok: true, detail: 'windows skipped' };
	if (!existsSync(path.join(root, 'workers/kofra-api/build'))) {
		return {
			ok: false,
			status: 2,
			label: 'UNBUILT',
			detail: 'workers/kofra-api/build absent; run ./workers/kofra-api/build.sh'
		};
	}
	const workerDir = path.join(root, 'workers/kofra-api');
	const initialWrangler = snapshotDir(path.join(workerDir, '.wrangler'));
	const initialE2eWrangler = snapshotDir(path.join(workerDir, 'e2e/.wrangler'));
	const port = requestedPort ?? (await allocatePort());
	const cases = [
		{
			name: 'migration',
			wait: async ({ child, ownedGroups, ownedPids }) => {
				for (let i = 0; i < 400; i++) {
					if (shuttingDown) return;
					if (child.exitCode !== null || child.signalCode !== null) {
						throw new InconclusiveError(
							'migration: runner exited before active wrangler d1 migrations apply was observed'
						);
					}
					const owned = collectOwnedProcesses(ownedGroups, ownedPids, { requireArgs: true });
					if (owned.some(({ args }) => /\bd1\s+migrations\s+apply\b/.test(args))) {
						return;
					}
					if (owned.some(({ args }) => /\bwrangler\b.*\bdev\b/.test(args))) {
						throw new InconclusiveError(
							'migration: wrangler dev started before active d1 migrations apply was observed'
						);
					}
					await new Promise((r) => setTimeout(r, 25));
				}
				throw new InconclusiveError(
					'migration: did not observe active wrangler d1 migrations apply process'
				);
			}
		},
		{
			name: 'after-ready',
			wait: async ({ child, ownedGroups, ownedPids }) => {
				for (let i = 0; i < 300; i++) {
					if (shuttingDown) return;
					if (child.exitCode !== null || child.signalCode !== null) {
						throw new Error('local Worker runner exited before becoming ready');
					}
					collectOwnedProcesses(ownedGroups, ownedPids);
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
			wait: async ({ out, child, ownedGroups, ownedPids }) => {
				for (let i = 0; i < 900; i++) {
					if (shuttingDown) return;
					if (child.exitCode !== null || child.signalCode !== null) {
						throw new Error('runner exited before reaching active Miniflare billing tests');
					}
					const text = out();
					if (
						text.includes('refused when the fixture owns the workspace') ||
						text.includes('retries after:')
					) {
						collectOwnedProcesses(ownedGroups, ownedPids);
						return;
					}
					await new Promise((r) => setTimeout(r, 50));
				}
				throw new Error('suite did not reach active Miniflare billing tests');
			}
		}
	];

	for (const item of cases) {
		if (shuttingDown) return { ok: false, status: 2, label: 'INTERRUPTED', detail: 'interrupted' };
		const isoTmp = makeTempDir(`kofra-self-int-${item.name}-`);
		const child = trackDetachedChild(
			spawn(process.execPath, ['--test', 'e2e/run.mjs'], {
				cwd: workerDir,
				detached: true,
				stdio: ['ignore', 'pipe', 'pipe'],
				env: localWorkerEnv({ TMPDIR: isoTmp, KOFRA_E2E_PORT: String(port) })
			})
		);
		const ownedGroups = new Set(child.pid ? [child.pid] : []);
		const ownedPids = new Map(child.pid ? [[child.pid, '']] : []);
		let stdout = '';
		child.stdout.on('data', (chunk) => {
			stdout += chunk.toString();
		});
		child.stderr.resume();
		try {
			await item.wait({ isoTmp, out: () => stdout, child, ownedGroups, ownedPids });
			if (shuttingDown) {
				return { ok: false, status: 2, label: 'INTERRUPTED', detail: 'interrupted' };
			}
			collectOwnedProcesses(ownedGroups, ownedPids);
			signalDetachedPid(child.pid, 'SIGINT');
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
				lastProcs = collectOwnedProcesses(ownedGroups, ownedPids, { requireArgs: true });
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
				for (const pgid of ownedGroups) {
					signalDetachedPid(pgid, 'SIGKILL');
				}
				for (const proc of lastProcs) {
					signalOwnedPid(proc.pid, 'SIGKILL');
				}
				return {
					ok: false,
					detail: `${item.name}: leftTmp=${JSON.stringify(lastLeft)} leftProcs=${lastProcs.length} portOpen=${portOpen}`
				};
			}
		} catch (error) {
			if (error instanceof InconclusiveError) {
				return { ok: false, status: 2, label: 'INCONCLUSIVE', detail: error.message };
			}
			throw error;
		} finally {
			if (!shuttingDown) {
				for (const pgid of ownedGroups) {
					signalDetachedPid(pgid, 'SIGKILL');
				}
				for (const proc of collectOwnedProcesses(ownedGroups, ownedPids)) {
					signalOwnedPid(proc.pid, 'SIGKILL');
				}
				untrackDetachedChild(child);
				removeTempDir(isoTmp);
			}
		}
	}

	if (shuttingDown) return { ok: false, status: 2, label: 'INTERRUPTED', detail: 'interrupted' };
	const rerunTmp = makeTempDir('kofra-self-rerun-');
	const rerunChild = trackDetachedChild(
		spawn(process.execPath, ['--test', '--test-name-pattern', 'billing flag off', 'e2e/run.mjs'], {
			cwd: workerDir,
			detached: process.platform !== 'win32',
			stdio: 'ignore',
			env: localWorkerEnv({ TMPDIR: rerunTmp, KOFRA_E2E_PORT: String(port) })
		})
	);
	try {
		const rerunStatus = await new Promise((resolve) => {
			let done = false;
			const finish = (code) => {
				if (done) return;
				done = true;
				clearTimeout(timer);
				resolve(code);
			};
			const timer = setTimeout(() => {
				signalDetachedPid(rerunChild.pid, 'SIGKILL');
				finish(null);
			}, 30_000);
			rerunChild.once('close', (code) => finish(code));
		});
		if (shuttingDown) {
			return { ok: false, status: 2, label: 'INTERRUPTED', detail: 'interrupted' };
		}
		const left = readdirSync(rerunTmp).filter((f) => f !== 'update-check');
		const checkoutWrangler =
			snapshotDir(path.join(workerDir, '.wrangler')) !== initialWrangler ||
			snapshotDir(path.join(workerDir, 'e2e/.wrangler')) !== initialE2eWrangler;
		if (rerunStatus !== 0 || left.length > 0 || checkoutWrangler) {
			return {
				ok: false,
				detail: `same-port rerun failed (status=${rerunStatus}, left=${JSON.stringify(left)}, checkoutWrangler=${checkoutWrangler})`
			};
		}
		return { ok: true, detail: `3 phases + same-port rerun on ${port}` };
	} finally {
		if (!shuttingDown) {
			signalDetachedPid(rerunChild.pid, 'SIGKILL');
			untrackDetachedChild(rerunChild);
			removeTempDir(rerunTmp);
		}
	}
}

async function runWorkerDisposeMutation() {
	if (!existsSync(path.join(root, 'workers/kofra-api/build'))) return 'unbuilt';
	if (shuttingDown) return 'interrupted';
	const scratch = makeTempDir('kofra-dispose-break-');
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
		const scratchTmp = path.join(scratch, '.tmp');
		mkdirSync(scratchTmp, { recursive: true });
		const child = trackDetachedChild(
			spawn(process.execPath, [probe], {
				cwd: scratch,
				stdio: ['ignore', 'pipe', 'ignore'],
				detached: process.platform !== 'win32',
				env: { ...process.env, TMPDIR: scratchTmp }
			})
		);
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
			if (!shuttingDown) {
				if (child.exitCode === null && child.signalCode === null && child.pid) {
					signalDetachedPid(child.pid, 'SIGKILL');
					await new Promise((resolve) => child.once('exit', resolve));
				}
				untrackDetachedChild(child);
			}
		}
		if (shuttingDown) return 'interrupted';
		if (!caughtSqlError) return 'inconclusive';
		return hungAfterCatch ? 'caught' : 'missed';
	} finally {
		if (!shuttingDown) removeTempDir(scratch);
	}
}

async function main() {
	process.on('SIGINT', onSelfSignal);
	process.on('SIGTERM', onSelfSignal);
	process.on('SIGHUP', onSelfSignal);
	process.on('exit', cleanupSelfSync);
	const base = makeTempDir('kofra-verify-e2e-lifecycle-');
	let exitCode = 0;
	try {
		copyWorkspace(base);
		for (const kind of ['unit', 'lint', 'typecheck']) {
			if (shuttingDown) break;
			const res = await runCheck(base, kind);
			if (shuttingDown) break;
			if (res.signal || res.error) {
				const detail = res.signal ? `terminated by ${res.signal}` : `spawn error: ${res.error}`;
				console.error(`INCONCLUSIVE ${kind} (${detail})`);
				if (exitCode === 0) exitCode = 2;
			} else if (res.status !== 0) {
				console.error(`BROKEN ${kind}\n${res.stdout}\n${res.stderr}`);
				process.exitCode = 1;
				exitCode = 1;
			} else {
				console.log(`ok ${kind}`);
			}
		}
		if (exitCode === 0 && !shuttingDown) {
			const interruptResult = await runRealInterruptCheck();
			if (shuttingDown) {
				exitCode = 2;
			} else if (interruptResult.ok) {
				console.log(`ok real-interrupt (${interruptResult.detail})`);
			} else {
				console.error(
					`${interruptResult.label ?? 'BROKEN'} real-interrupt (${interruptResult.detail})`
				);
				exitCode = interruptResult.status ?? 1;
			}
		}
		if (exitCode === 0 && !shuttingDown) {
			for (const item of BREAKS) {
				if (shuttingDown) break;
				const dir = makeTempDir(`kofra-break-${item.name}-`);
				try {
					copyWorkspace(dir);
					if (shuttingDown) break;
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
					if (shuttingDown) break;
					const res = await runCheck(dir, item.check);
					if (shuttingDown) break;
					const output = `${res.stdout}\n${res.stderr}`;
					if (res.signal || res.error) {
						const detail = res.signal ? `terminated by ${res.signal}` : `spawn error: ${res.error}`;
						console.error(`INCONCLUSIVE ${item.name} (${item.check}, ${detail})`);
						exitCode = 2;
					} else if (res.status === 0) {
						console.error(`MISSED ${item.name} (${item.check})`);
						exitCode = 2;
					} else if (!item.expect.test(output)) {
						console.error(`INCONCLUSIVE ${item.name} (${item.check}, unexpected failure output)`);
						exitCode = 2;
					} else {
						console.log(`caught ${item.name} (${item.check})`);
					}
				} finally {
					if (!shuttingDown) removeTempDir(dir);
				}
			}
			if (!shuttingDown) {
				const disposeResult = await runWorkerDisposeMutation();
				if (!shuttingDown) {
					if (disposeResult === 'caught') {
						console.log('caught drop-miniflare-dispose (worker-exit)');
					} else {
						console.error(`${disposeResult.toUpperCase()} drop-miniflare-dispose`);
						exitCode = 2;
					}
				}
			}
		}
	} finally {
		if (shutdownPromise) {
			await shutdownPromise;
		} else {
			removeTempDir(base);
			process.off('SIGINT', onSelfSignal);
			process.off('SIGTERM', onSelfSignal);
			process.off('SIGHUP', onSelfSignal);
			process.off('exit', cleanupSelfSync);
		}
	}
	if (!shuttingDown) process.exit(exitCode);
}

if (isMain) {
	await main();
}
