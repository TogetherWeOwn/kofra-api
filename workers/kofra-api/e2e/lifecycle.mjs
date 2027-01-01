import assert from 'node:assert/strict';
import { execFile, spawn } from 'node:child_process';
import { randomBytes } from 'node:crypto';
import * as nodeFs from 'node:fs';
import net from 'node:net';
import { tmpdir } from 'node:os';
import path from 'node:path';
import { getTestContext } from 'node:test';

/** @type {unique symbol} */
const SCOPE_BRAND = Symbol('kofra.e2e.lifecycleScope');
const TRIGGER_NAME = /^[A-Za-z_][A-Za-z0-9_]*$/;
/** @type {Set<() => void>} */
const activeExitCleanups = new Set();
/** @typedef {{ after?: (fn: () => void | Promise<void>) => void; signal?: AbortSignal }} TestContextLike */
/** @type {WeakMap<object, Set<() => Promise<unknown>>>} */
const activeTestCleanups = new WeakMap();

/** @returns {TestContextLike | undefined} */
function currentTestContext() {
	const ctx = getTestContext();
	if (!ctx || typeof ctx !== 'object') return undefined;
	return /** @type {TestContextLike} */ (ctx);
}

/**
 * @param {TestContextLike | null | undefined} testContext
 * @param {() => Promise<unknown>} cleanup
 * @returns {() => void}
 */
function registerTestCleanup(testContext, cleanup) {
	if (!testContext || typeof testContext.after !== 'function') return () => {};
	let entries = activeTestCleanups.get(testContext);
	if (!entries) {
		entries = new Set();
		activeTestCleanups.set(testContext, entries);
		const owned = entries;
		testContext.after(async () => {
			activeTestCleanups.delete(testContext);
			const pending = [...owned];
			owned.clear();
			for (let i = pending.length - 1; i >= 0; i--) {
				try {
					await pending[i]();
				} catch {
					void 0;
				}
			}
		});
	}
	entries.add(cleanup);
	return () => {
		entries?.delete(cleanup);
	};
}

function runActiveExitCleanups() {
	const pending = [...activeExitCleanups];
	activeExitCleanups.clear();
	process.off('exit', runActiveExitCleanups);
	for (let i = pending.length - 1; i >= 0; i--) {
		try {
			pending[i]();
		} catch {
			void 0;
		}
	}
}

/**
 * @param {() => void} fn
 * @returns {() => void}
 */
function registerExitCleanup(fn) {
	if (activeExitCleanups.size === 0) {
		process.on('exit', runActiveExitCleanups);
	}
	activeExitCleanups.add(fn);
	return () => {
		activeExitCleanups.delete(fn);
		if (activeExitCleanups.size === 0) {
			process.off('exit', runActiveExitCleanups);
		}
	};
}

/**
 * @typedef {{
 *   prepare(sql: string): { run(): Promise<unknown> };
 *   batch(statements: unknown[]): Promise<unknown>;
 * }} D1Like
 */

/**
 * @typedef {{
 *   readonly [SCOPE_BRAND]: true;
 *   readonly closed: boolean;
 *   defer(label: string, undo: () => void | Promise<void>): void;
 *   tempDir(prefix: string): string;
 *   trigger(db: D1Like, name: string, clause: string): Promise<void>;
 * }} LifecycleScope
 */

/**
 * @typedef {{
 *   pid?: number;
 *   exitCode: number | null;
 *   signalCode: NodeJS.Signals | null;
 *   kill(signal?: NodeJS.Signals | number): boolean;
 *   once(event: 'exit' | 'error', listener: (...args: any[]) => void): unknown;
 *   off?(event: 'exit' | 'error', listener: (...args: any[]) => void): unknown;
 *   removeListener?(event: 'exit' | 'error', listener: (...args: any[]) => void): unknown;
 * }} ChildLike
 */

/**
 * @typedef {{
 *   mkdtempSync: typeof nodeFs.mkdtempSync;
 *   readFileSync: typeof nodeFs.readFileSync;
 *   rmSync: typeof nodeFs.rmSync;
 *   writeFileSync: typeof nodeFs.writeFileSync;
 * }} FsLike
 */

/**
 * @typedef {{
 *   emails: string[];
 *   user_ids: string[];
 *   workspace_ids: string[];
 *   invite_ids: string[];
 * }} CleanupTargets
 */

/**
 * @typedef {{
 *   external?: string;
 *   base: string;
 *   port: number;
 *   runId?: string;
 *   root: string;
 *   wrangler: string;
 *   envVars: Record<string, string>;
 *   readyToken?: string;
 *   cleanupToken?: string;
 *   cleanupTargets?: () => CleanupTargets;
 *   baseDir?: string;
 *   killGraceMs?: number;
 *   cleanupTimeoutMs?: number;
 *   readyPollMs?: number;
 *   readyAttempts?: number;
 *   testContext?: TestContextLike | null;
 *   deps?: {
 *     fs?: FsLike;
 *     checkPort?: (port: number) => Promise<void>;
 *     execFile?: (command: string, args: string[], options: Record<string, unknown>) => Promise<void>;
 *     execFileSync?: (command: string, args: string[], options: Record<string, unknown>) => unknown;
 *     spawn?: (command: string, args: string[], options: Record<string, unknown>) => ChildLike;
 *     fetch?: typeof fetch;
 *     sleep?: (ms: number) => Promise<void>;
 *     signals?: Pick<NodeJS.Process, 'on' | 'off'>;
 *     stdout?: Pick<NodeJS.Process['stdout'], 'on' | 'off'> | null;
 *     stderr?: Pick<NodeJS.Process['stderr'], 'on' | 'off'> | null;
 *     exit?: (signal: NodeJS.Signals) => void;
 *   };
 * }} LocalWorkerOptions
 */

/**
 * @typedef {{
 *   readonly base: string;
 *   readonly stateDir: string | null;
 *   readonly ready: boolean;
 * }} LocalWorkerHandle
 */

/**
 * @typedef {{
 *   start(): Promise<LocalWorkerHandle>;
 *   stop(options?: { failedSetup?: boolean }): Promise<void>;
 *   readonly ready: boolean;
 *   readonly closed: boolean;
 * }} LocalWorkerLifecycle
 */

/**
 * @param {unknown} value
 * @returns {asserts value is LifecycleScope}
 */
export function assertLifecycleScope(value) {
	if (!value || typeof value !== 'object' || !(SCOPE_BRAND in value)) {
		throw new TypeError(
			'Expected a LifecycleScope created by withLifecycle from workers/kofra-api/e2e/lifecycle.mjs'
		);
	}
}

/**
 * @param {string} name
 */
function assertTriggerName(name) {
	if (typeof name !== 'string' || !TRIGGER_NAME.test(name)) {
		throw new TypeError(`Invalid SQLite trigger identifier: ${String(name)}`);
	}
}

/**
 * @param {unknown} primary
 * @param {boolean} hasPrimary
 * @param {unknown[]} cleanupErrors
 * @param {string} context
 */
function combineErrors(primary, hasPrimary, cleanupErrors, context) {
	if (hasPrimary && cleanupErrors.length > 0) {
		throw new AggregateError([primary, ...cleanupErrors], `${context}: primary and cleanup failed`);
	}
	if (hasPrimary) throw primary;
	if (cleanupErrors.length === 1) throw cleanupErrors[0];
	if (cleanupErrors.length > 1) {
		throw new AggregateError(cleanupErrors, `${context}: multiple cleanup steps failed`);
	}
}

/**
 * @template T
 * @param {(scope: LifecycleScope) => Promise<T> | T} fn
 * @param {{ fs?: FsLike; baseDir?: string; testContext?: TestContextLike | null }} [options]
 * @returns {Promise<T>}
 */
export async function withLifecycle(fn, { fs = nodeFs, baseDir = tmpdir(), testContext } = {}) {
	const activeTest = testContext === undefined ? currentTestContext() : testContext;
	if (activeTest?.signal?.aborted) {
		throw (
			activeTest.signal.reason ?? new Error('lifecycle cancelled: test context already aborted')
		);
	}
	/** @type {Array<{ label: string; undo: () => void | Promise<void> }>} */
	const cleanups = [];
	let closed = false;
	/** @type {Promise<unknown[]> | null} */
	let closing = null;

	/** @returns {Promise<unknown[]>} */
	function runCleanups() {
		if (closing) return closing;
		closed = true;
		closing = (async () => {
			/** @type {unknown[]} */
			const errors = [];
			for (let i = cleanups.length - 1; i >= 0; i--) {
				const entry = cleanups[i];
				try {
					await entry.undo();
				} catch (error) {
					errors.push(error);
				}
			}
			return errors;
		})();
		return closing;
	}

	const unregisterTest = registerTestCleanup(activeTest, runCleanups);

	/** @type {LifecycleScope} */
	const scope = Object.freeze({
		[SCOPE_BRAND]: /** @type {const} */ (true),
		get closed() {
			return closed;
		},
		defer(label, undo) {
			if (closed) {
				throw new Error(`Cannot register cleanup "${label}" after lifecycle closed`);
			}
			cleanups.push({ label, undo });
		},
		tempDir(prefix) {
			if (closed) {
				throw new Error(`Cannot create tempDir "${prefix}" after lifecycle closed`);
			}
			const dir = fs.mkdtempSync(path.join(baseDir, prefix));
			const removeDir = () => {
				fs.rmSync(dir, { recursive: true, force: true, maxRetries: 10, retryDelay: 50 });
			};
			const unregister = registerExitCleanup(removeDir);
			scope.defer(`rm:${prefix}`, () => {
				unregister();
				removeDir();
			});
			return dir;
		},
		async trigger(db, name, clause) {
			assertTriggerName(name);
			if (closed) {
				throw new Error(`Cannot create trigger "${name}" after lifecycle closed`);
			}
			await db
				.prepare(`CREATE TRIGGER ${name} ${clause} BEGIN SELECT RAISE(ABORT, 'injected'); END`)
				.run();
			const drop = async () => {
				await db.prepare(`DROP TRIGGER IF EXISTS ${name}`).run();
			};
			if (closed) {
				await drop();
				throw new Error(`Cannot register cleanup "drop-trigger:${name}" after lifecycle closed`);
			}
			scope.defer(`drop-trigger:${name}`, drop);
		}
	});

	/** @type {{ ok: true; value: T } | { ok: false; error: unknown }} */
	let outcome;
	try {
		outcome = { ok: true, value: await fn(scope) };
	} catch (error) {
		outcome = { ok: false, error };
	}
	/** @type {unknown[]} */
	let cleanupErrors;
	try {
		cleanupErrors = await runCleanups();
	} finally {
		unregisterTest();
	}
	combineErrors(
		outcome.ok ? undefined : outcome.error,
		!outcome.ok,
		cleanupErrors,
		'withLifecycle'
	);
	if (!outcome.ok) throw outcome.error;
	return outcome.value;
}

/**
 * @template T
 * @param {string} prefix
 * @param {(dir: string) => T} fn
 * @param {{ fs?: FsLike; baseDir?: string }} [options]
 * @returns {T}
 */
export function withTempDirSync(prefix, fn, { fs = nodeFs, baseDir = tmpdir() } = {}) {
	const dir = fs.mkdtempSync(path.join(baseDir, prefix));
	const removeDir = () => {
		fs.rmSync(dir, { recursive: true, force: true, maxRetries: 10, retryDelay: 50 });
	};
	const unregister = registerExitCleanup(removeDir);
	/** @type {{ ok: true; value: T } | { ok: false; error: unknown }} */
	let outcome;
	/** @type {unknown[]} */
	const cleanupErrors = [];
	try {
		outcome = { ok: true, value: fn(dir) };
	} catch (error) {
		outcome = { ok: false, error };
	} finally {
		unregister();
		try {
			removeDir();
		} catch (error) {
			cleanupErrors.push(error);
		}
	}
	combineErrors(
		outcome.ok ? undefined : outcome.error,
		!outcome.ok,
		cleanupErrors,
		'withTempDirSync'
	);
	if (!outcome.ok) throw outcome.error;
	return outcome.value;
}

/**
 * @template T
 * @param {string} prefix
 * @param {(dir: string) => Promise<T> | T} fn
 * @param {{ fs?: FsLike; baseDir?: string }} [options]
 * @returns {Promise<T>}
 */
export function withTempDir(prefix, fn, options) {
	return withLifecycle((scope) => fn(scope.tempDir(prefix)), options);
}

/**
 * @template T
 * @param {D1Like} db
 * @param {string} name
 * @param {string} clause
 * @param {() => Promise<T> | T} fn
 * @returns {Promise<T>}
 */
export function withTrigger(db, name, clause, fn) {
	return withLifecycle(async (scope) => {
		await scope.trigger(db, name, clause);
		if (scope.closed) {
			throw new Error(`trigger "${name}" cancelled before body`);
		}
		return await fn();
	});
}

/**
 * @template T
 * @template R
 * @param {{
 *   setup: (scope: LifecycleScope) => Promise<T> | T;
 *   teardown: () => Promise<void> | void;
 *   onReset?: () => Promise<void> | void;
 *   setupDrainMs?: number;
 * }} hooks
 * @param {(fixture: T, scope: LifecycleScope) => Promise<R> | R} body
 * @returns {Promise<R>}
 */
export function withJourneyFixture({ setup, teardown, onReset, setupDrainMs = 5_000 }, body) {
	return withLifecycle(async (scope) => {
		let setupSettled = false;
		/** @type {Promise<T> | null} */
		let setupPromise = null;
		if (onReset) scope.defer('journey.reset', onReset);
		scope.defer('journey.teardown', async () => {
			if (setupPromise && !setupSettled) {
				/** @type {ReturnType<typeof setTimeout> | null} */
				let drainTimer = null;
				await Promise.race([
					setupPromise.catch(() => undefined),
					new Promise((resolve) => {
						drainTimer = setTimeout(resolve, setupDrainMs);
						drainTimer.unref?.();
					})
				]);
				if (drainTimer !== null) clearTimeout(drainTimer);
			}
			await teardown();
		});
		setupPromise = Promise.resolve()
			.then(() => setup(scope))
			.finally(() => {
				setupSettled = true;
			});
		const fixture = await setupPromise;
		if (scope.closed) {
			throw new Error('journey fixture cancelled during setup');
		}
		return await body(fixture, scope);
	});
}

/**
 * @param {number} ms
 */
function sleepSync(ms) {
	Atomics.wait(new Int32Array(new SharedArrayBuffer(4)), 0, 0, ms);
}

/**
 * @param {number} pid
 * @returns {boolean}
 */
function isChildRunningSync(pid) {
	if (process.platform === 'linux') {
		try {
			const stat = nodeFs.readFileSync(`/proc/${pid}/stat`, 'utf8');
			const closeParen = stat.lastIndexOf(')');
			if (closeParen !== -1 && stat.slice(closeParen + 2, closeParen + 3) === 'Z') {
				return false;
			}
			return true;
		} catch {
			return false;
		}
	}
	try {
		process.kill(pid, 0);
		return true;
	} catch {
		return false;
	}
}

/**
 * @param {number} rootPid
 * @param {NodeJS.Signals} signal
 */
function killDescendantsSync(rootPid, signal) {
	if (process.platform !== 'linux' || rootPid <= 0) return;
	/** @type {Map<number, number[]>} */
	const childrenByParent = new Map();
	try {
		for (const entry of nodeFs.readdirSync('/proc')) {
			if (!/^\d+$/.test(entry)) continue;
			const pid = Number(entry);
			try {
				const stat = nodeFs.readFileSync(`/proc/${pid}/stat`, 'utf8');
				const closeParen = stat.lastIndexOf(')');
				if (closeParen === -1) continue;
				const fields = stat.slice(closeParen + 2).split(' ');
				const ppid = Number(fields[1]);
				if (Number.isFinite(ppid) && ppid > 0) {
					const list = childrenByParent.get(ppid);
					if (list) list.push(pid);
					else childrenByParent.set(ppid, [pid]);
				}
			} catch {
				void 0;
			}
		}
	} catch {
		return;
	}
	/** @type {number[]} */
	const order = [];
	/** @type {number[]} */
	const stack = [rootPid];
	while (stack.length > 0) {
		const current = stack.pop();
		if (current === undefined) continue;
		const kids = childrenByParent.get(current);
		if (!kids) continue;
		for (const kid of kids) {
			order.push(kid);
			stack.push(kid);
		}
	}
	for (let i = order.length - 1; i >= 0; i--) {
		try {
			process.kill(order[i], signal);
		} catch {
			void 0;
		}
	}
}

/**
 * @param {ChildLike} child
 * @param {number} maxWaitMs
 */
function signalAndWaitSync(child, maxWaitMs) {
	if (child.exitCode !== null || child.signalCode !== null) return;
	try {
		child.kill('SIGINT');
	} catch {
		return;
	}
	if (typeof child.pid !== 'number' || child.pid <= 0) return;
	const deadline = Date.now() + maxWaitMs;
	while (Date.now() < deadline && isChildRunningSync(child.pid)) {
		sleepSync(20);
	}
	if (isChildRunningSync(child.pid)) {
		killDescendantsSync(child.pid, 'SIGKILL');
		try {
			child.kill('SIGKILL');
		} catch {
			return;
		}
		const killDeadline = Date.now() + 200;
		while (Date.now() < killDeadline && isChildRunningSync(child.pid)) {
			sleepSync(20);
		}
	}
}

/**
 * @param {number} port
 * @returns {Promise<void>}
 */
function assertPortFree(port) {
	return new Promise((resolve, reject) => {
		const probe = net.createServer();
		probe.unref();
		probe.once('error', (error) => {
			reject(
				new Error(`local Worker port 127.0.0.1:${port} is already in use (${error.message})`, {
					cause: error
				})
			);
		});
		probe.listen({ host: '127.0.0.1', port }, () => {
			probe.close((closeError) => {
				if (closeError) reject(closeError);
				else resolve();
			});
		});
	});
}

/**
 * @param {number} ms
 * @param {((ms: number) => Promise<void>) | undefined} customSleep
 * @returns {{ promise: Promise<'timeout'>; cancel: () => void }}
 */
function startGraceTimer(ms, customSleep) {
	if (customSleep) {
		return { promise: customSleep(ms).then(() => 'timeout'), cancel: () => {} };
	}
	/** @type {ReturnType<typeof setTimeout> | null} */
	let timer = null;
	/** @type {Promise<'timeout'>} */
	const promise = new Promise((resolve) => {
		timer = setTimeout(() => {
			timer = null;
			resolve('timeout');
		}, ms);
	});
	return {
		promise,
		cancel: () => {
			if (timer !== null) {
				clearTimeout(timer);
				timer = null;
			}
		}
	};
}

/**
 * @param {ChildLike} child
 * @param {number} graceMs
 * @param {((ms: number) => Promise<void>) | undefined} customSleep
 */
async function stopChild(child, graceMs, customSleep) {
	if (child.exitCode !== null || child.signalCode !== null) return;
	/** @type {Promise<void>} */
	const exited = new Promise((resolve) => {
		child.once('exit', () => resolve());
		child.once('error', () => resolve());
	});
	try {
		child.kill('SIGINT');
	} catch {
		return;
	}
	const grace = startGraceTimer(graceMs, customSleep);
	const winner = await Promise.race([exited.then(() => 'exited'), grace.promise]);
	grace.cancel();
	if (winner === 'timeout' && child.exitCode === null && child.signalCode === null) {
		if (typeof child.pid === 'number' && child.pid > 0) {
			killDescendantsSync(child.pid, 'SIGKILL');
		}
		try {
			child.kill('SIGKILL');
		} catch {
			return;
		}
		const killWait = startGraceTimer(graceMs, customSleep);
		await Promise.race([exited, killWait.promise]);
		killWait.cancel();
	}
}

/**
 * @param {string} root
 * @param {string} stateDir
 * @param {FsLike} fs
 */
function buildIsolatedApiConfig(root, stateDir, fs) {
	const relEntry = path.relative(stateDir, path.join(root, 'entry.mjs'));
	const relMigrations = path.relative(stateDir, path.resolve(root, '../../migrations'));
	const base = fs.readFileSync(path.join(root, 'wrangler.toml'), 'utf8');
	return (
		base
			.replace('main = "entry.mjs"', `main = ${JSON.stringify(relEntry)}`)
			.replace(
				'migrations_dir = "../../migrations"',
				`migrations_dir = ${JSON.stringify(relMigrations)}`
			)
			.replace('[observability]\nenabled = false', '[observability]\nenabled = true') +
		'\n[[services]]\nbinding = "STORAGE_MGMT"\nservice = "kofra-api-e2e-storage"\n'
	);
}

/**
 * @param {string} root
 * @param {string} stateDir
 * @param {FsLike} fs
 * @param {string} configName
 * @param {string} mainFile
 * @param {Record<string, string>} [vars]
 */
function buildIsolatedSidecarConfig(root, stateDir, fs, configName, mainFile, vars) {
	const relMain = path.relative(stateDir, path.join(root, 'e2e', mainFile));
	const base = fs.readFileSync(path.join(root, 'e2e', configName), 'utf8');
	let rendered = base.replace(`main = "${mainFile}"`, `main = ${JSON.stringify(relMain)}`);
	if (vars && Object.keys(vars).length > 0) {
		const entries = Object.entries(vars)
			.map(([k, v]) => `${k} = ${JSON.stringify(v)}`)
			.join('\n');
		if (/^\[vars\]\s*$/m.test(rendered)) {
			rendered = rendered.replace(/^\[vars\]\s*$/m, `[vars]\n${entries}`);
		} else {
			rendered = `${rendered.trimEnd()}\n\n[vars]\n${entries}\n`;
		}
	}
	return rendered;
}

/**
 * @param {LocalWorkerOptions} options
 * @returns {LocalWorkerLifecycle}
 */
export function createLocalWorkerLifecycle({
	external,
	base,
	port,
	root,
	wrangler,
	envVars,
	readyToken = randomBytes(16).toString('hex'),
	cleanupToken = external ? undefined : readyToken,
	cleanupTargets = () => ({ emails: [], user_ids: [], workspace_ids: [], invite_ids: [] }),
	baseDir = tmpdir(),
	killGraceMs = 5_000,
	cleanupTimeoutMs = 30_000,
	readyPollMs = 500,
	readyAttempts = 240,
	deps = {}
}) {
	const fs = deps.fs ?? nodeFs;
	const checkPort = deps.checkPort ?? (deps.spawn ? async () => {} : assertPortFree);
	const runExec =
		deps.execFile ??
		(deps.execFileSync
			? async (command, args, options) => {
					deps.execFileSync?.(command, args, options);
				}
			: (command, args, options) =>
					new Promise((resolve, reject) => {
						const child = execFile(command, args, options, (error) => {
							if (error) reject(error);
							else resolve();
						});
						const signalMigrator = () => signalAndWaitSync(child, 1_000);
						const stopMigrator = () => stopChild(child, killGraceMs, deps.sleep);
						cleanups.push({ label: 'migrator', undo: stopMigrator });
						syncCleanups.push(signalMigrator);
						child.once('exit', () => {
							const syncIdx = syncCleanups.indexOf(signalMigrator);
							if (syncIdx !== -1) syncCleanups.splice(syncIdx, 1);
							const asyncIdx = cleanups.findIndex((entry) => entry.undo === stopMigrator);
							if (asyncIdx !== -1) cleanups.splice(asyncIdx, 1);
						});
					}));
	const runSpawn = deps.spawn ?? spawn;
	const runFetch = deps.fetch ?? fetch;
	const sleep = deps.sleep ?? ((ms) => new Promise((resolve) => setTimeout(resolve, ms)));
	const signals = deps.signals ?? process;
	const stdoutStream =
		deps.stdout !== undefined ? deps.stdout : signals === process ? process.stdout : null;
	const stderrStream =
		deps.stderr !== undefined ? deps.stderr : signals === process ? process.stderr : null;
	/** @param {NodeJS.Signals} signal */
	const exitCodeForSignal = (signal) =>
		signal === 'SIGINT' ? 130 : signal === 'SIGHUP' ? 129 : 143;
	const exitOnSignal =
		deps.exit ??
		((signal) => {
			if (signals === process) {
				if (process.listenerCount(signal) > 0) {
					process.exit(exitCodeForSignal(signal));
				}
				try {
					process.kill(process.pid, signal);
				} catch {
					process.exit(exitCodeForSignal(signal));
				}
			}
		});

	/** @type {Array<{ label: string; undo: () => void | Promise<void> }>} */
	const cleanups = [];
	/** @type {Array<() => void>} */
	const syncCleanups = [];
	/** @type {string | null} */
	let stateDir = null;
	let ready = false;
	let closed = false;
	let started = false;
	let shutdownRequested = false;
	let syncCleaned = false;
	let signalHandled = false;
	/** @type {Promise<void> | null} */
	let stopping = null;
	/** @type {AbortController | null} */
	let cleanupAbort = null;
	/** @type {AbortController | null} */
	let readyAbort = null;

	const detachSignals = () => {
		signals.off('SIGINT', onSignal);
		signals.off('SIGTERM', onSignal);
		signals.off('SIGHUP', onSignal);
		signals.off('exit', cleanupSync);
		stdoutStream?.off('error', onPipeError);
		stderrStream?.off('error', onPipeError);
	};

	/** @param {NodeJS.ErrnoException} error */
	const onPipeError = (error) => {
		if (error?.code === 'EPIPE' || error?.code === 'EIO') {
			onSignal('SIGTERM');
			return;
		}
		throw error;
	};

	const cleanupSync = () => {
		if (syncCleaned) return;
		syncCleaned = true;
		shutdownRequested = true;
		closed = true;
		for (let i = syncCleanups.length - 1; i >= 0; i--) {
			try {
				syncCleanups[i]();
			} catch {
				void 0;
			}
		}
		if (signals === process) runActiveExitCleanups();
	};

	/** @param {NodeJS.Signals} signal */
	const onSignal = (signal) => {
		if (signalHandled) return;
		signalHandled = true;
		shutdownRequested = true;
		readyAbort?.abort();
		cleanupAbort?.abort();
		void stop({ failedSetup: true })
			.catch(() => undefined)
			.finally(() => {
				if (signals === process) runActiveExitCleanups();
				detachSignals();
				exitOnSignal(signal);
			});
	};

	const assertOpen = () => {
		if (shutdownRequested || closed) {
			throw new Error('the local Worker startup was cancelled by shutdown');
		}
	};

	/** @param {{ failedSetup?: boolean }} [stopOptions] */
	async function stop({ failedSetup = false } = {}) {
		if (stopping) return await stopping;
		if (closed) return;
		shutdownRequested = true;
		stopping = (async () => {
			closed = true;
			/** @type {unknown[]} */
			const cleanupErrors = [];
			/** @type {Response | null} */
			let cleaned = null;
			const shouldCleanRows = Boolean(external) || (ready && !failedSetup);
			if (shouldCleanRows) {
				const controller = new AbortController();
				cleanupAbort = controller;
				const timer = setTimeout(
					() => controller.abort(new Error('cleanup request timed out')),
					cleanupTimeoutMs
				);
				timer.unref?.();
				try {
					/** @type {Record<string, string>} */
					const headers = { 'Content-Type': 'application/json' };
					if (cleanupToken) headers.Authorization = `Bearer ${cleanupToken}`;
					cleaned = await runFetch(`${base}/__test/cleanup`, {
						method: 'POST',
						headers,
						body: JSON.stringify(cleanupTargets()),
						signal: controller.signal
					}).catch(() => null);
				} finally {
					clearTimeout(timer);
					if (cleanupAbort === controller) cleanupAbort = null;
				}
			}
			for (let i = cleanups.length - 1; i >= 0; i--) {
				try {
					await cleanups[i].undo();
				} catch (error) {
					cleanupErrors.push(error);
				}
			}
			syncCleaned = true;
			if (shouldCleanRows) {
				try {
					assert.equal(cleaned?.status, 204, 'the run removes the rows it made');
				} catch (error) {
					cleanupErrors.push(error);
				}
			}
			combineErrors(undefined, false, cleanupErrors, 'localWorker.stop');
		})();
		return await stopping;
	}

	async function start() {
		if (started) {
			return { base, stateDir, ready };
		}
		started = true;
		if (external) {
			ready = true;
			return { base, stateDir: null, ready: true };
		}
		signals.on('SIGINT', onSignal);
		signals.on('SIGTERM', onSignal);
		signals.on('SIGHUP', onSignal);
		signals.on('exit', cleanupSync);
		stdoutStream?.on('error', onPipeError);
		stderrStream?.on('error', onPipeError);
		cleanups.push({
			label: 'signals',
			undo: () => {
				if (signalHandled && signals === process) runActiveExitCleanups();
				detachSignals();
			}
		});
		try {
			stateDir = fs.mkdtempSync(path.join(baseDir, 'kofra-api-e2e-'));
			const ownedState = stateDir;
			const removeState = () => {
				for (const file of ['.dev.vars', 'wrangler.toml']) {
					try {
						fs.rmSync(path.join(ownedState, file), { force: true });
					} catch {
						void 0;
					}
				}
				fs.rmSync(ownedState, { recursive: true, force: true, maxRetries: 20, retryDelay: 50 });
				if (fs === nodeFs && nodeFs.existsSync(ownedState)) {
					const deadline = Date.now() + 500;
					while (Date.now() < deadline && nodeFs.existsSync(ownedState)) {
						sleepSync(25);
						try {
							nodeFs.rmSync(ownedState, { recursive: true, force: true });
						} catch {
							void 0;
						}
					}
				}
			};
			cleanups.push({ label: 'stateDir', undo: removeState });
			syncCleanups.push(removeState);
			const apiConfig = path.join(ownedState, 'wrangler.toml');
			const callerConfig = path.join(ownedState, 'caller.wrangler.toml');
			const storageConfig = path.join(ownedState, 'storage.wrangler.toml');
			fs.writeFileSync(apiConfig, buildIsolatedApiConfig(root, ownedState, fs), { flag: 'wx' });
			fs.writeFileSync(
				callerConfig,
				buildIsolatedSidecarConfig(root, ownedState, fs, 'caller.wrangler.toml', 'caller.mjs', {
					KOFRA_E2E_READY_TOKEN: readyToken,
					...(cleanupToken ? { KOFRA_E2E_CLEANUP_TOKEN: cleanupToken } : {})
				}),
				{ flag: 'wx' }
			);
			fs.writeFileSync(
				storageConfig,
				buildIsolatedSidecarConfig(root, ownedState, fs, 'storage.wrangler.toml', 'storage.mjs'),
				{ flag: 'wx' }
			);
			fs.writeFileSync(
				path.join(ownedState, '.dev.vars'),
				Object.entries(envVars)
					.map(([k, v]) => `${k}=${v}`)
					.join('\n') + '\n',
				{ mode: 0o600, flag: 'wx' }
			);
			assertOpen();
			await runExec(
				wrangler,
				['d1', 'migrations', 'apply', 'DB', '--local', '--persist-to', ownedState, '-c', apiConfig],
				{ cwd: root, env: { ...process.env, CI: '1' } }
			);
			assertOpen();
			await checkPort(port);
			assertOpen();
			const server = runSpawn(
				wrangler,
				[
					'dev',
					'-c',
					callerConfig,
					'-c',
					apiConfig,
					'-c',
					storageConfig,
					'--ip',
					'127.0.0.1',
					'--port',
					String(port),
					'--persist-to',
					ownedState,
					'--inspector-port',
					String(port + 550)
				],
				{
					cwd: root,
					detached: false,
					stdio: ['ignore', 'ignore', 'inherit'],
					env: { ...process.env, CI: '1', X_LOCAL_OBSERVABILITY: 'true', X_LOCAL_EXPLORER: 'true' }
				}
			);
			cleanups.push({
				label: 'server',
				undo: () => stopChild(server, killGraceMs, deps.sleep)
			});
			syncCleanups.push(() => signalAndWaitSync(server, 1_000));
			/** @type {string | null} */
			let exitDetail = null;
			server.once('exit', (code, signal) => {
				exitDetail = `code=${code ?? 'null'} signal=${signal ?? 'null'}`;
				readyAbort?.abort();
			});
			server.once('error', (error) => {
				exitDetail = error instanceof Error ? error.message : String(error);
				readyAbort?.abort();
			});
			for (let i = 0; i < readyAttempts; i++) {
				assertOpen();
				if (exitDetail !== null) {
					throw new Error(`the local Worker exited before becoming ready (${exitDetail})`);
				}
				const probeController = new AbortController();
				readyAbort = probeController;
				/** @type {boolean} */
				let foreignOwner = false;
				try {
					const r = await runFetch(`${base}/__test/ready`, { signal: probeController.signal });
					assertOpen();
					if (exitDetail !== null || server.exitCode !== null || server.signalCode !== null) {
						throw new Error(
							`the local Worker exited before becoming ready (${exitDetail ?? `code=${server.exitCode ?? 'null'} signal=${server.signalCode ?? 'null'}`})`
						);
					}
					if (r.status === 200) {
						/** @type {unknown} */
						const body = await r.json().catch(() => null);
						assertOpen();
						if (exitDetail !== null || server.exitCode !== null || server.signalCode !== null) {
							throw new Error(
								`the local Worker exited before becoming ready (${exitDetail ?? `code=${server.exitCode ?? 'null'} signal=${server.signalCode ?? 'null'}`})`
							);
						}
						if (body && typeof body === 'object' && 'ready_token' in body) {
							if (
								body.ready_token === readyToken &&
								'public_status' in body &&
								body.public_status === 404
							) {
								ready = true;
								return { base, stateDir: ownedState, ready: true };
							}
							if (typeof body.ready_token === 'string' && body.ready_token !== readyToken) {
								foreignOwner = true;
							}
						}
					}
				} catch (probeError) {
					assertOpen();
					if (exitDetail !== null || server.exitCode !== null || server.signalCode !== null) {
						throw new Error(
							`the local Worker exited before becoming ready (${exitDetail ?? `code=${server.exitCode ?? 'null'} signal=${server.signalCode ?? 'null'}`})`,
							{ cause: probeError }
						);
					}
					void probeError;
				} finally {
					if (readyAbort === probeController) readyAbort = null;
				}
				if (foreignOwner) {
					throw new Error(`local Worker port 127.0.0.1:${port} answered for a different run`);
				}
				await sleep(readyPollMs);
				assertOpen();
			}
			throw new Error('the local Worker did not start');
		} catch (setupError) {
			/** @type {unknown[]} */
			const cleanupErrors = [];
			try {
				await stop({ failedSetup: true });
			} catch (error) {
				cleanupErrors.push(error);
			}
			combineErrors(setupError, true, cleanupErrors, 'localWorker.start');
			throw setupError;
		}
	}

	return {
		start,
		stop,
		get ready() {
			return ready;
		},
		get closed() {
			return closed;
		}
	};
}

/**
 * @template T
 * @param {LocalWorkerOptions} options
 * @param {(handle: LocalWorkerHandle) => Promise<T> | T} fn
 * @returns {Promise<T>}
 */
export async function withLocalWorker(options, fn) {
	const activeTest = options.testContext === undefined ? currentTestContext() : options.testContext;
	if (activeTest?.signal?.aborted) {
		throw (
			activeTest.signal.reason ?? new Error('lifecycle cancelled: test context already aborted')
		);
	}
	const lifecycle = createLocalWorkerLifecycle(options);
	const unregisterTest = registerTestCleanup(activeTest, () =>
		lifecycle.stop({ failedSetup: !lifecycle.ready })
	);
	/** @type {{ ok: true; value: T } | { ok: false; error: unknown }} */
	let outcome;
	/** @type {unknown[]} */
	const cleanupErrors = [];
	try {
		const handle = await lifecycle.start();
		if (lifecycle.closed) {
			throw new Error('local Worker cancelled before body');
		}
		outcome = { ok: true, value: await fn(handle) };
	} catch (error) {
		outcome = { ok: false, error };
	} finally {
		try {
			await lifecycle.stop({ failedSetup: !lifecycle.ready });
		} catch (error) {
			cleanupErrors.push(error);
		} finally {
			unregisterTest();
		}
	}
	combineErrors(
		outcome.ok ? undefined : outcome.error,
		!outcome.ok,
		cleanupErrors,
		'withLocalWorker'
	);
	if (!outcome.ok) throw outcome.error;
	return outcome.value;
}
