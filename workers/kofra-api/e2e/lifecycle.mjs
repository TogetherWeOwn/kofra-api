import assert from 'node:assert/strict';
import { execFile, spawn } from 'node:child_process';
import * as nodeFs from 'node:fs';
import { tmpdir } from 'node:os';
import path from 'node:path';

/** @type {unique symbol} */
const SCOPE_BRAND = Symbol('kofra.e2e.lifecycleScope');
const TRIGGER_NAME = /^[A-Za-z_][A-Za-z0-9_]*$/;

/**
 * @typedef {{
 *   prepare(sql: string): { run(): Promise<unknown> };
 *   batch(statements: unknown[]): Promise<unknown>;
 * }} D1Like
 */

/**
 * @typedef {{
 *   readonly [SCOPE_BRAND]: true;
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
 *   external?: string;
 *   base: string;
 *   port: number;
 *   runId: string;
 *   root: string;
 *   wrangler: string;
 *   envVars: Record<string, string>;
 *   baseDir?: string;
 *   killGraceMs?: number;
 *   readyPollMs?: number;
 *   readyAttempts?: number;
 *   deps?: {
 *     fs?: FsLike;
 *     execFile?: (command: string, args: string[], options: Record<string, unknown>) => Promise<void>;
 *     execFileSync?: (command: string, args: string[], options: Record<string, unknown>) => unknown;
 *     spawn?: (command: string, args: string[], options: Record<string, unknown>) => ChildLike;
 *     fetch?: typeof fetch;
 *     sleep?: (ms: number) => Promise<void>;
 *     signals?: Pick<NodeJS.Process, 'on' | 'off'>;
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
 * @param {{ fs?: FsLike; baseDir?: string }} [options]
 * @returns {Promise<T>}
 */
export async function withLifecycle(fn, { fs = nodeFs, baseDir = tmpdir() } = {}) {
	/** @type {Array<{ label: string; undo: () => void | Promise<void> }>} */
	const cleanups = [];
	let closed = false;

	/** @returns {Promise<unknown[]>} */
	async function runCleanups() {
		if (closed) return [];
		closed = true;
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
	}

	/** @type {LifecycleScope} */
	const scope = Object.freeze({
		[SCOPE_BRAND]: true,
		defer(label, undo) {
			if (closed) {
				throw new Error(`Cannot register cleanup "${label}" after lifecycle closed`);
			}
			cleanups.push({ label, undo });
		},
		tempDir(prefix) {
			const dir = fs.mkdtempSync(path.join(baseDir, prefix));
			scope.defer(`rm:${prefix}`, () => {
				fs.rmSync(dir, { recursive: true, force: true });
			});
			return dir;
		},
		async trigger(db, name, clause) {
			assertTriggerName(name);
			scope.defer(`drop-trigger:${name}`, async () => {
				await db.prepare(`DROP TRIGGER IF EXISTS ${name}`).run();
			});
			await db
				.prepare(`CREATE TRIGGER ${name} ${clause} BEGIN SELECT RAISE(ABORT, 'injected'); END`)
				.run();
		}
	});

	/** @type {{ ok: true; value: T } | { ok: false; error: unknown }} */
	let outcome;
	try {
		outcome = { ok: true, value: await fn(scope) };
	} catch (error) {
		outcome = { ok: false, error };
	}
	const cleanupErrors = await runCleanups();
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
	/** @type {{ ok: true; value: T } | { ok: false; error: unknown }} */
	let outcome;
	/** @type {unknown[]} */
	const cleanupErrors = [];
	try {
		outcome = { ok: true, value: fn(dir) };
	} catch (error) {
		outcome = { ok: false, error };
	} finally {
		try {
			fs.rmSync(dir, { recursive: true, force: true });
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
 * }} hooks
 * @param {(fixture: T, scope: LifecycleScope) => Promise<R> | R} body
 * @returns {Promise<R>}
 */
export function withJourneyFixture({ setup, teardown, onReset }, body) {
	return withLifecycle(async (scope) => {
		if (onReset) scope.defer('journey.reset', onReset);
		scope.defer('journey.teardown', teardown);
		const fixture = await setup(scope);
		return await body(fixture, scope);
	});
}

/**
 * @param {ChildLike} child
 * @param {NodeJS.Signals} signal
 * @param {boolean} detached
 */
function signalChild(child, signal, detached) {
	if (detached && process.platform !== 'win32' && typeof child.pid === 'number' && child.pid > 0) {
		process.kill(-child.pid, signal);
		return;
	}
	child.kill(signal);
}

/**
 * @param {ChildLike} child
 * @param {number} graceMs
 * @param {(ms: number) => Promise<void>} sleep
 * @param {boolean} detached
 */
async function stopChild(child, graceMs, sleep, detached) {
	if (child.exitCode !== null || child.signalCode !== null) return;
	/** @type {Promise<void>} */
	const exited = new Promise((resolve) => {
		child.once('exit', () => resolve());
		child.once('error', () => resolve());
	});
	try {
		signalChild(child, 'SIGINT', detached);
	} catch {
		return;
	}
	const winner = await Promise.race([
		exited.then(() => 'exited'),
		sleep(graceMs).then(() => 'timeout')
	]);
	if (winner === 'timeout' && child.exitCode === null && child.signalCode === null) {
		try {
			signalChild(child, 'SIGKILL', detached);
		} catch {
			return;
		}
		await Promise.race([exited, sleep(graceMs)]);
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
 * @param {LocalWorkerOptions} options
 * @returns {LocalWorkerLifecycle}
 */
export function createLocalWorkerLifecycle({
	external,
	base,
	port,
	runId,
	root,
	wrangler,
	envVars,
	baseDir = tmpdir(),
	killGraceMs = 5_000,
	readyPollMs = 500,
	readyAttempts = 240,
	deps = {}
}) {
	const fs = deps.fs ?? nodeFs;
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
						const killMigrator = () => {
							if (child.exitCode === null && child.signalCode === null) {
								try {
									child.kill('SIGKILL');
								} catch {
									void 0;
								}
							}
						};
						const stopMigrator = () => stopChild(child, killGraceMs, sleep, false);
						cleanups.push({ label: 'migrator', undo: stopMigrator });
						syncCleanups.push(killMigrator);
						child.once('exit', () => {
							const syncIdx = syncCleanups.indexOf(killMigrator);
							if (syncIdx !== -1) syncCleanups.splice(syncIdx, 1);
							const asyncIdx = cleanups.findIndex((entry) => entry.undo === stopMigrator);
							if (asyncIdx !== -1) cleanups.splice(asyncIdx, 1);
						});
					}));
	const runSpawn = deps.spawn ?? spawn;
	const runFetch = deps.fetch ?? fetch;
	const sleep = deps.sleep ?? ((ms) => new Promise((resolve) => setTimeout(resolve, ms)));
	const signals = deps.signals ?? process;
	const exitOnSignal =
		deps.exit ??
		((signal) => {
			if (signals === process) {
				try {
					process.kill(process.pid, signal);
				} catch {
					process.exit(signal === 'SIGINT' ? 130 : 143);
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
	/** @type {Promise<void> | null} */
	let stopping = null;

	const cleanupSync = () => {
		if (closed) return;
		closed = true;
		for (let i = syncCleanups.length - 1; i >= 0; i--) {
			try {
				syncCleanups[i]();
			} catch {
				void 0;
			}
		}
	};

	/** @param {NodeJS.Signals} signal */
	const onSignal = (signal) => {
		signals.off('SIGINT', onSignal);
		signals.off('SIGTERM', onSignal);
		void stop({ failedSetup: true })
			.catch(() => undefined)
			.finally(() => {
				exitOnSignal(signal);
			});
	};

	/** @param {{ failedSetup?: boolean }} [stopOptions] */
	async function stop({ failedSetup = false } = {}) {
		if (stopping) return await stopping;
		if (closed) return;
		stopping = (async () => {
			closed = true;
			/** @type {unknown[]} */
			const cleanupErrors = [];
			/** @type {Response | null} */
			let cleaned = null;
			const shouldCleanRows = Boolean(external) || (ready && !failedSetup);
			if (shouldCleanRows) {
				cleaned = await runFetch(`${base}/__test/cleanup`, {
					method: 'POST',
					body: JSON.stringify({ run: runId })
				}).catch(() => null);
			}
			for (let i = cleanups.length - 1; i >= 0; i--) {
				try {
					await cleanups[i].undo();
				} catch (error) {
					cleanupErrors.push(error);
				}
			}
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
		signals.on('exit', cleanupSync);
		cleanups.push({
			label: 'signals',
			undo: () => {
				signals.off('SIGINT', onSignal);
				signals.off('SIGTERM', onSignal);
				signals.off('exit', cleanupSync);
			}
		});
		syncCleanups.push(() => {
			signals.off('SIGINT', onSignal);
			signals.off('SIGTERM', onSignal);
			signals.off('exit', cleanupSync);
		});
		try {
			stateDir = fs.mkdtempSync(path.join(baseDir, 'kofra-api-e2e-'));
			const ownedState = stateDir;
			const removeState = () => {
				fs.rmSync(ownedState, { recursive: true, force: true });
			};
			cleanups.push({ label: 'stateDir', undo: removeState });
			syncCleanups.push(removeState);
			const apiConfig = path.join(ownedState, 'wrangler.toml');
			fs.writeFileSync(apiConfig, buildIsolatedApiConfig(root, ownedState, fs), { flag: 'wx' });
			fs.writeFileSync(
				path.join(ownedState, '.dev.vars'),
				Object.entries(envVars)
					.map(([k, v]) => `${k}=${v}`)
					.join('\n') + '\n',
				{ mode: 0o600, flag: 'wx' }
			);
			await runExec(
				wrangler,
				[
					'd1',
					'migrations',
					'apply',
					'DB',
					'--local',
					'--persist-to',
					ownedState,
					'-c',
					'wrangler.toml'
				],
				{ cwd: root, env: { ...process.env, CI: '1' } }
			);
			const detachedGroup = !deps.spawn && process.platform !== 'win32';
			const server = runSpawn(
				wrangler,
				[
					'dev',
					'-c',
					'e2e/caller.wrangler.toml',
					'-c',
					apiConfig,
					'-c',
					'e2e/storage.wrangler.toml',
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
					detached: detachedGroup,
					stdio: ['ignore', 'ignore', 'inherit'],
					env: { ...process.env, CI: '1', X_LOCAL_OBSERVABILITY: 'true', X_LOCAL_EXPLORER: 'true' }
				}
			);
			cleanups.push({
				label: 'server',
				undo: () => stopChild(server, killGraceMs, sleep, detachedGroup)
			});
			syncCleanups.push(() => {
				if (server.exitCode === null && server.signalCode === null) {
					try {
						signalChild(server, 'SIGKILL', detachedGroup);
					} catch {
						void 0;
					}
				}
			});
			/** @type {string | null} */
			let exitDetail = null;
			server.once('exit', (code, signal) => {
				exitDetail = `code=${code ?? 'null'} signal=${signal ?? 'null'}`;
			});
			server.once('error', (error) => {
				exitDetail = error instanceof Error ? error.message : String(error);
			});
			for (let i = 0; i < readyAttempts; i++) {
				if (exitDetail !== null) {
					throw new Error(`the local Worker exited before becoming ready (${exitDetail})`);
				}
				try {
					const r = await runFetch(`${base}/public/`);
					if (r.status === 404) {
						ready = true;
						return { base, stateDir: ownedState, ready: true };
					}
				} catch {
					if (exitDetail !== null) {
						throw new Error(`the local Worker exited before becoming ready (${exitDetail})`);
					}
				}
				await sleep(readyPollMs);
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
	const lifecycle = createLocalWorkerLifecycle(options);
	/** @type {{ ok: true; value: T } | { ok: false; error: unknown }} */
	let outcome;
	/** @type {unknown[]} */
	const cleanupErrors = [];
	try {
		const handle = await lifecycle.start();
		outcome = { ok: true, value: await fn(handle) };
	} catch (error) {
		outcome = { ok: false, error };
	} finally {
		try {
			await lifecycle.stop({ failedSetup: !lifecycle.ready });
		} catch (error) {
			cleanupErrors.push(error);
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
