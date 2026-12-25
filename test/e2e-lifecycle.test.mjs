import assert from 'node:assert/strict';
import { EventEmitter } from 'node:events';
import { existsSync, mkdirSync, mkdtempSync, readdirSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import path from 'node:path';
import { DatabaseSync } from 'node:sqlite';
import { test } from 'node:test';
import { ESLint } from 'eslint';
import {
	assertLifecycleScope,
	createLocalWorkerLifecycle,
	withJourneyFixture,
	withLifecycle,
	withLocalWorker,
	withTempDir,
	withTempDirSync,
	withTrigger
} from '../workers/kofra-api/e2e/lifecycle.mjs';

function makeSqliteAdapter(db) {
	return {
		prepare(sql) {
			return {
				async run() {
					return db.prepare(sql).run();
				}
			};
		},
		async batch(statements) {
			const results = [];
			for (const statement of statements) results.push(await statement.run());
			return results;
		}
	};
}

function makeFakeChild({ exitOn = 'SIGINT', exitImmediately = null } = {}) {
	const child = new EventEmitter();
	child.exitCode = null;
	child.signalCode = null;
	child.signals = [];
	child.kill = (signal) => {
		child.signals.push(signal);
		if (signal === exitOn || signal === 'SIGKILL') {
			child.signalCode = signal;
			queueMicrotask(() => child.emit('exit', null, signal));
		}
		return true;
	};
	if (exitImmediately !== null) {
		queueMicrotask(() => {
			child.exitCode = exitImmediately;
			child.emit('exit', exitImmediately, null);
		});
	}
	return child;
}

function makeFakeRoot(dir) {
	const root = path.join(dir, 'workers/kofra-api');
	mkdirSync(root, { recursive: true });
	writeFileSync(
		path.join(root, 'wrangler.toml'),
		[
			'name = "kofra-api"',
			'main = "entry.mjs"',
			'migrations_dir = "../../migrations"',
			'[observability]',
			'enabled = false'
		].join('\n') + '\n'
	);
	return root;
}

test('withLifecycle runs cleanups in LIFO order on partial setup, body throw, and cleanup errors', async () => {
	const events = [];
	await assert.rejects(
		() =>
			withLifecycle(async (scope) => {
				assertLifecycleScope(scope);
				scope.defer('step-1', () => events.push('undo-1'));
				scope.defer('step-2', () => {
					events.push('undo-2-throws');
					throw new Error('undo 2 failed');
				});
				scope.defer('step-3', () => events.push('undo-3'));
				throw new Error('partial setup boom');
			}),
		(error) => {
			assert.ok(error instanceof AggregateError);
			assert.equal(error.errors.length, 2);
			assert.match(error.errors[0].message, /partial setup boom/);
			assert.match(error.errors[1].message, /undo 2 failed/);
			return true;
		}
	);
	assert.deepEqual(events, ['undo-3', 'undo-2-throws', 'undo-1']);
});

test('assertLifecycleScope rejects unbranded and forged objects', () => {
	for (const bad of [null, undefined, 42, {}, { defer() {}, tempDir() {}, trigger() {} }]) {
		assert.throws(() => assertLifecycleScope(bad), TypeError);
	}
});

test('withTempDir and withTempDirSync remove directories even when the body throws', async () => {
	let asyncDir;
	await assert.rejects(
		() =>
			withTempDir('kofra-async-tmp-', async (dir) => {
				asyncDir = dir;
				writeFileSync(path.join(dir, 'probe.txt'), 'ok');
				assert.equal(existsSync(dir), true);
				throw new Error('async body failed');
			}),
		/async body failed/
	);
	assert.equal(existsSync(asyncDir), false);

	let syncDir;
	assert.throws(
		() =>
			withTempDirSync('kofra-sync-tmp-', (dir) => {
				syncDir = dir;
				writeFileSync(path.join(dir, 'probe.txt'), 'ok');
				assert.equal(existsSync(dir), true);
				throw new Error('sync body failed');
			}),
		/sync body failed/
	);
	assert.equal(existsSync(syncDir), false);
});

test('withTrigger drops injected SQLite triggers on failure and rejects unsafe names', async () => {
	const sqlite = new DatabaseSync(':memory:');
	sqlite.exec('CREATE TABLE items (id INTEGER PRIMARY KEY)');
	const db = makeSqliteAdapter(sqlite);

	await assert.rejects(
		() =>
			withTrigger(db, 'injected', 'BEFORE INSERT ON items', async () => {
				assert.throws(() => sqlite.exec('INSERT INTO items VALUES (1)'), /injected/);
				throw new Error('assertion blew up');
			}),
		/assertion blew up/
	);
	sqlite.exec('INSERT INTO items VALUES (1)');
	assert.equal(sqlite.prepare('SELECT COUNT(*) AS n FROM items').get().n, 1);

	await assert.rejects(
		() => withTrigger(db, 'bad; DROP TABLE items', 'BEFORE INSERT ON items', () => {}),
		TypeError
	);
	sqlite.close();
});

test('createLocalWorkerLifecycle isolates config and .dev.vars inside temp dir and cleans up on every partial setup failure', async () => {
	const sandbox = mkdtempSync(path.join(tmpdir(), 'kofra-lc-test-'));
	try {
		const root = makeFakeRoot(sandbox);
		const preExistingVars = path.join(root, '.dev.vars');
		writeFileSync(preExistingVars, 'KEEP_ME=1\n');
		const tempBase = path.join(sandbox, 'tmp');
		mkdirSync(tempBase, { recursive: true });

		await test('migration failure cleans temp state dir, keeps checkout untouched, and skips /__test/cleanup', async () => {
			const fetched = [];
			const signals = new EventEmitter();
			const lifecycle = createLocalWorkerLifecycle({
				base: 'http://127.0.0.1:19991',
				port: 19991,
				runId: 'deadbeef',
				root,
				wrangler: '/bin/wrangler',
				envVars: { ACCOUNT_SECRET_KEY: 'abc' },
				baseDir: tempBase,
				deps: {
					execFileSync() {
						throw new Error('migration boom');
					},
					spawn() {
						assert.fail('spawn must not run after migration failure');
					},
					fetch: async (url) => {
						fetched.push(url);
						return new Response(null, { status: 204 });
					},
					sleep: async () => {},
					signals
				}
			});
			await assert.rejects(() => lifecycle.start(), /migration boom/);
			await lifecycle.stop();
			assert.deepEqual(fetched, [], 'must not call /__test/cleanup when server never became ready');
			assert.deepEqual(readdirSync(tempBase), [], 'temp state dir removed after partial setup');
			assert.equal(existsSync(preExistingVars), true, 'pre-existing checkout .dev.vars untouched');
			assert.deepEqual(
				readdirSync(root).filter((f) => f.startsWith('.e2e-')),
				[],
				'no config files written into checkout'
			);
			assert.equal(signals.listenerCount('SIGINT'), 0);
			assert.equal(signals.listenerCount('SIGTERM'), 0);
		});

		await test('early child exit fails immediately instead of polling all attempts', async () => {
			let polls = 0;
			const signals = new EventEmitter();
			const lifecycle = createLocalWorkerLifecycle({
				base: 'http://127.0.0.1:19992',
				port: 19992,
				runId: 'deadbeef',
				root,
				wrangler: '/bin/wrangler',
				envVars: { ACCOUNT_SECRET_KEY: 'abc' },
				baseDir: tempBase,
				readyAttempts: 240,
				deps: {
					execFileSync() {},
					spawn: () => makeFakeChild({ exitImmediately: 1 }),
					fetch: async () => {
						polls += 1;
						throw new Error('ECONNREFUSED');
					},
					sleep: async () => {},
					signals
				}
			});
			await assert.rejects(() => lifecycle.start(), /exited before becoming ready \(code=1/);
			await lifecycle.stop();
			assert.ok(polls <= 1, `stopped polling immediately (polls=${polls})`);
			assert.deepEqual(readdirSync(tempBase), []);
		});

		await test('unresponsive child escalates SIGINT to SIGKILL before removing stateDir, and stop is idempotent', async () => {
			const order = [];
			const child = makeFakeChild({ exitOn: 'SIGKILL' });
			const signals = new EventEmitter();
			const fetched = [];
			const realFs = await import('node:fs');
			const wrappedFs = {
				mkdtempSync: realFs.mkdtempSync,
				readFileSync: realFs.readFileSync,
				writeFileSync: realFs.writeFileSync,
				rmSync(target, options) {
					order.push(`rm:${child.signalCode}`);
					return realFs.rmSync(target, options);
				}
			};
			await withLocalWorker(
				{
					base: 'http://127.0.0.1:19993',
					port: 19993,
					runId: 'cafebabe',
					root,
					wrangler: '/bin/wrangler',
					envVars: { ACCOUNT_SECRET_KEY: 'abc' },
					baseDir: tempBase,
					killGraceMs: 5,
					deps: {
						fs: wrappedFs,
						execFileSync() {},
						spawn: () => child,
						fetch: async (url) => {
							fetched.push(url);
							if (url.endsWith('/public/')) return new Response(null, { status: 404 });
							return new Response(null, { status: 204 });
						},
						sleep: (ms) => new Promise((resolve) => setTimeout(resolve, Math.min(ms, 5))),
						signals
					}
				},
				async (handle) => {
					assert.equal(handle.ready, true);
					assert.equal(existsSync(path.join(handle.stateDir, '.dev.vars')), true);
					assert.equal(existsSync(path.join(handle.stateDir, 'wrangler.toml')), true);
				}
			);
			assert.deepEqual(child.signals, ['SIGINT', 'SIGKILL']);
			assert.deepEqual(order, ['rm:SIGKILL'], 'rmSync waits until child exited');
			assert.deepEqual(fetched, [
				'http://127.0.0.1:19993/public/',
				'http://127.0.0.1:19993/__test/cleanup'
			]);
			assert.deepEqual(readdirSync(tempBase), []);
		});

		await test('SIGINT during active run escalates to SIGKILL before removing stateDir and exits', async () => {
			const order = [];
			const child = makeFakeChild({ exitOn: 'SIGKILL' });
			const signals = new EventEmitter();
			const exitedWith = [];
			const realFs = await import('node:fs');
			const wrappedFs = {
				mkdtempSync: realFs.mkdtempSync,
				readFileSync: realFs.readFileSync,
				writeFileSync: realFs.writeFileSync,
				rmSync(target, options) {
					order.push(`rm:${child.signalCode}`);
					return realFs.rmSync(target, options);
				}
			};
			const lifecycle = createLocalWorkerLifecycle({
				base: 'http://127.0.0.1:19994',
				port: 19994,
				runId: '12345678',
				root,
				wrangler: '/bin/wrangler',
				envVars: { ACCOUNT_SECRET_KEY: 'abc' },
				baseDir: tempBase,
				killGraceMs: 5,
				deps: {
					fs: wrappedFs,
					execFileSync() {},
					spawn: () => child,
					fetch: async (url) =>
						new Response(null, { status: url.endsWith('/public/') ? 404 : 204 }),
					sleep: (ms) => new Promise((resolve) => setTimeout(resolve, Math.min(ms, 5))),
					signals,
					exit: (signal) => exitedWith.push(signal)
				}
			});
			await lifecycle.start();
			signals.emit('SIGINT', 'SIGINT');
			await new Promise((resolve) => setTimeout(resolve, 40));
			assert.equal(lifecycle.closed, true);
			assert.deepEqual(child.signals, ['SIGINT', 'SIGKILL']);
			assert.deepEqual(order, ['rm:SIGKILL']);
			assert.deepEqual(exitedWith, ['SIGINT']);
			assert.deepEqual(readdirSync(tempBase), []);
			assert.equal(signals.listenerCount('SIGINT'), 0);
			assert.equal(signals.listenerCount('SIGTERM'), 0);
			assert.equal(signals.listenerCount('exit'), 0);
		});
	} finally {
		rmSync(sandbox, { recursive: true, force: true });
	}
});

test('withJourneyFixture runs teardown and onReset on partial setup throw, body throw, and teardown error', async () => {
	const log = [];
	await assert.rejects(
		() =>
			withJourneyFixture(
				{
					setup: async () => {
						log.push('setup:partial');
						throw new Error('partial setup failed');
					},
					teardown: async () => {
						log.push('teardown');
					},
					onReset: () => {
						log.push('reset');
					}
				},
				() => {
					log.push('body');
				}
			),
		/partial setup failed/
	);
	assert.deepEqual(log, ['setup:partial', 'teardown', 'reset']);

	const log2 = [];
	await assert.rejects(
		() =>
			withJourneyFixture(
				{
					setup: async () => ({ id: 'fx' }),
					teardown: async () => {
						log2.push('teardown-fail');
						throw new Error('stripe 503');
					},
					onReset: () => {
						log2.push('reset-still-runs');
					}
				},
				async () => {
					log2.push('body-fail');
					throw new Error('body assertion failed');
				}
			),
		(error) => {
			assert.ok(error instanceof AggregateError);
			assert.match(error.errors[0].message, /body assertion failed/);
			assert.match(error.errors[1].message, /stripe 503/);
			return true;
		}
	);
	assert.deepEqual(log2, ['body-fail', 'teardown-fail', 'reset-still-runs']);
});

test('kofra/e2e-fixture-lifecycle ESLint rule rejects unscoped resources and names replacements', async () => {
	const eslint = new ESLint({ cwd: process.cwd() });
	const bad = [
		[
			'raw mkdtempSync',
			"import { mkdtempSync } from 'node:fs';\nexport const d = mkdtempSync('/tmp/x');\n",
			/withTempDir/
		],
		[
			'raw spawn',
			"import { spawn } from 'node:child_process';\nexport const p = spawn('wrangler', []);\n",
			/createLocalWorkerLifecycle/
		],
		[
			'raw Miniflare',
			'export function f(Miniflare) { return new Miniflare({}); }\n',
			/withBillingWorker/
		],
		[
			'legacy startBillingWorker',
			'export async function f(startBillingWorker, t) { return await startBillingWorker(t); }\n',
			/withBillingWorker/
		],
		[
			'raw CREATE TRIGGER',
			"export const sql = 'CREATE TRIGGER injected BEFORE INSERT ON x BEGIN SELECT 1; END';\n",
			/withTrigger/
		],
		[
			'direct .dev.vars write',
			"import { writeFileSync } from 'node:fs';\nexport function f() { writeFileSync('.dev.vars', 'A=1'); }\n",
			/createLocalWorkerLifecycle/
		],
		[
			'variable-indirected .dev.vars path',
			"import { writeFileSync } from 'node:fs';\nexport function f() { const target = '.dev.vars'; writeFileSync(target, 'A=1'); }\n",
			/createLocalWorkerLifecycle/
		]
	];
	for (const [label, code, pattern] of bad) {
		const [result] = await eslint.lintText(code, {
			filePath: path.resolve('workers/kofra-api/e2e/tests/sample-probe.mjs')
		});
		const errors = result.messages.filter((m) => m.ruleId === 'kofra/e2e-fixture-lifecycle');
		assert.equal(
			errors.length,
			1,
			`${label}: expected 1 lint error, got ${JSON.stringify(errors)}`
		);
		assert.match(errors[0].message, pattern, label);
	}

	const good = [
		"import { withTempDir, withTrigger } from '../lifecycle.mjs';",
		"import { withBillingWorker } from './checkout-guard.mjs';",
		'export async function ok() {',
		"\treturn await withTempDir('p-', async () => {",
		'\t\treturn await withBillingWorker({}, async ({ db }) => {',
		"\t\t\treturn await withTrigger(db, 'injected', 'BEFORE INSERT ON x', () => true);",
		'\t\t});',
		'\t});',
		'}'
	].join('\n');
	const [clean] = await eslint.lintText(good, {
		filePath: path.resolve('workers/kofra-api/e2e/tests/sample-probe.mjs')
	});
	assert.deepEqual(
		clean.messages.filter((m) => m.ruleId === 'kofra/e2e-fixture-lifecycle'),
		[]
	);
});
