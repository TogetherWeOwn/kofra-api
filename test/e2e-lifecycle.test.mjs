import assert from 'node:assert/strict';
import { spawn } from 'node:child_process';
import { EventEmitter } from 'node:events';
import {
	existsSync,
	mkdirSync,
	mkdtempSync,
	readdirSync,
	readFileSync,
	rmSync,
	writeFileSync
} from 'node:fs';
import net from 'node:net';
import { tmpdir } from 'node:os';
import path from 'node:path';
import { DatabaseSync } from 'node:sqlite';
import { test } from 'node:test';
import { pathToFileURL } from 'node:url';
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
import {
	collectOwnedProcesses,
	copyWorkspace,
	snapshotDir
} from '../.agents/skills/verify-e2e-fixture-lifecycle/self-test.mjs';
import caller from '../workers/kofra-api/e2e/caller.mjs';

function readyJson(readyToken) {
	return Response.json({ ready_token: readyToken, public_status: 404 });
}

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
	mkdirSync(path.join(root, 'e2e'), { recursive: true });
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
	writeFileSync(
		path.join(root, 'e2e/caller.wrangler.toml'),
		'name = "kofra-api-e2e-caller"\nmain = "caller.mjs"\n'
	);
	writeFileSync(
		path.join(root, 'e2e/storage.wrangler.toml'),
		'name = "kofra-api-e2e-storage"\nmain = "storage.mjs"\n'
	);
	return root;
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

function isPidAlive(pid) {
	try {
		process.kill(pid, 0);
		return true;
	} catch {
		return false;
	}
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

test('withLifecycle runs deferred cleanups when a node:test case times out', async () => {
	const lifecycleUrl = pathToFileURL(path.resolve('workers/kofra-api/e2e/lifecycle.mjs')).href;
	const script = [
		"import { test, after } from 'node:test';",
		`import { withLifecycle } from ${JSON.stringify(lifecycleUrl)};`,
		'let cleaned = false;',
		'test("stall", { timeout: 250 }, () =>',
		'\twithLifecycle(async (scope) => {',
		'\t\tscope.defer("cleanup", async () => {',
		'\t\t\tawait new Promise((r) => setTimeout(r, 20));',
		'\t\t\tcleaned = true;',
		'\t\t});',
		'\t\tawait new Promise(() => {});',
		'\t})',
		');',
		'after(() => {',
		'\tconsole.log(cleaned ? "CLEANED_BEFORE_ROOT_AFTER" : "STILL_OPEN_AFTER_TIMEOUT");',
		'});'
	].join('\n');
	const env = { ...process.env };
	delete env.NODE_TEST_CONTEXT;
	const child = spawn(process.execPath, ['-e', script], {
		stdio: ['ignore', 'pipe', 'pipe'],
		env
	});
	let stdout = '';
	let stderr = '';
	child.stdout.on('data', (chunk) => {
		stdout += chunk.toString();
	});
	child.stderr.on('data', (chunk) => {
		stderr += chunk.toString();
	});
	const result = await new Promise((resolve) => {
		const timer = setTimeout(() => {
			child.kill('SIGKILL');
			resolve({ code: null, timedOut: true });
		}, 4_000);
		child.once('close', (code) => {
			clearTimeout(timer);
			resolve({ code, timedOut: false });
		});
	});
	assert.equal(result.timedOut, false, `runner hung after test timeout:\n${stdout}\n${stderr}`);
	assert.equal(result.code, 1, `expected exit 1 after timeout:\n${stdout}\n${stderr}`);
	assert.match(stdout, /CLEANED_BEFORE_ROOT_AFTER/);
	assert.doesNotMatch(stdout, /STILL_OPEN_AFTER_TIMEOUT/);
});

test('withLifecycle keeps test cleanup registered until deferred cleanups finish on timeout', async () => {
	const lifecycleUrl = pathToFileURL(path.resolve('workers/kofra-api/e2e/lifecycle.mjs')).href;
	const script = [
		"import assert from 'node:assert/strict';",
		"import { DatabaseSync } from 'node:sqlite';",
		"import { test } from 'node:test';",
		"import { setTimeout as delay } from 'node:timers/promises';",
		`import { withLifecycle } from ${JSON.stringify(lifecycleUrl)};`,
		"const sqlite = new DatabaseSync(':memory:');",
		'sqlite.exec("CREATE TABLE sample(n INTEGER)");',
		'const db = { prepare(sql) { return { async run() { return sqlite.prepare(sql).run(); } }; }, async batch(stmts) { for (const s of stmts) await s.run(); } };',
		'test("shared sqlite", async (t) => {',
		'\tawait t.test("slow cleanup", { timeout: 100 }, () =>',
		'\t\twithLifecycle(async (s) => {',
		'\t\t\tawait s.trigger(db, "fault", "BEFORE INSERT ON sample");',
		'\t\t\ts.defer("finish", () => delay(250));',
		'\t\t})',
		'\t);',
		'\tawait t.test("next fixture", async () => {',
		'\t\tawait assert.doesNotReject(db.prepare("INSERT INTO sample VALUES (1)").run());',
		'\t\tconsole.log("NEXT_FIXTURE_PASSED");',
		'\t});',
		'});'
	].join('\n');
	const env = { ...process.env };
	delete env.NODE_TEST_CONTEXT;
	const child = spawn(process.execPath, ['-e', script], {
		stdio: ['ignore', 'pipe', 'pipe'],
		env
	});
	let stdout = '';
	let stderr = '';
	child.stdout.on('data', (chunk) => {
		stdout += chunk.toString();
	});
	child.stderr.on('data', (chunk) => {
		stderr += chunk.toString();
	});
	const result = await new Promise((resolve) => {
		const timer = setTimeout(() => {
			child.kill('SIGKILL');
			resolve({ code: null, timedOut: true });
		}, 5_000);
		child.once('close', (code) => {
			clearTimeout(timer);
			resolve({ code, timedOut: false });
		});
	});
	assert.equal(result.timedOut, false, `runner timed out:\n${stdout}\n${stderr}`);
	assert.match(stdout, /NEXT_FIXTURE_PASSED/, `next fixture failed:\n${stdout}\n${stderr}`);
	assert.doesNotMatch(stdout + stderr, /injected/);
});

test('withJourneyFixture coordinates teardown with slow setup and skips body after timeout', async () => {
	const lifecycleUrl = pathToFileURL(path.resolve('workers/kofra-api/e2e/lifecycle.mjs')).href;
	const script = [
		"import assert from 'node:assert/strict';",
		"import { DatabaseSync } from 'node:sqlite';",
		"import { test } from 'node:test';",
		"import { setTimeout as delay } from 'node:timers/promises';",
		`import { withJourneyFixture } from ${JSON.stringify(lifecycleUrl)};`,
		"const sqlite = new DatabaseSync(':memory:');",
		'sqlite.exec("CREATE TABLE fixture(id INTEGER)");',
		'const run = async (sql) => sqlite.prepare(sql).run();',
		'test("journeys", async (t) => {',
		'\tawait t.test("slow setup", { timeout: 100 }, () =>',
		'\t\twithJourneyFixture(',
		'\t\t\t{',
		'\t\t\t\tsetup: async () => {',
		'\t\t\t\t\tawait delay(220);',
		'\t\t\t\t\tawait run("INSERT INTO fixture VALUES (2)");',
		'\t\t\t\t},',
		'\t\t\t\tteardown: () => run("DELETE FROM fixture"),',
		'\t\t\t\tonReset: () => console.log("RESET_CALLED")',
		'\t\t\t},',
		'\t\t\t() => {',
		'\t\t\t\tconsole.log("BODY_CALLED");',
		'\t\t\t\treturn run("INSERT INTO fixture VALUES (1)");',
		'\t\t\t}',
		'\t\t)',
		'\t);',
		'\tawait t.test("next fixture", async () => {',
		'\t\tassert.equal(sqlite.prepare("SELECT count(*) AS n FROM fixture").get().n, 0);',
		'\t\tawait delay(100);',
		'\t\tassert.equal(sqlite.prepare("SELECT count(*) AS n FROM fixture").get().n, 0);',
		'\t\tconsole.log("JOURNEY_NEXT_CLEAN");',
		'\t});',
		'});'
	].join('\n');
	const env = { ...process.env };
	delete env.NODE_TEST_CONTEXT;
	const child = spawn(process.execPath, ['-e', script], {
		stdio: ['ignore', 'pipe', 'pipe'],
		env
	});
	let stdout = '';
	let stderr = '';
	child.stdout.on('data', (chunk) => {
		stdout += chunk.toString();
	});
	child.stderr.on('data', (chunk) => {
		stderr += chunk.toString();
	});
	const result = await new Promise((resolve) => {
		const timer = setTimeout(() => {
			child.kill('SIGKILL');
			resolve({ code: null, timedOut: true });
		}, 5_000);
		child.once('close', (code) => {
			clearTimeout(timer);
			resolve({ code, timedOut: false });
		});
	});
	assert.equal(result.timedOut, false, `runner timed out:\n${stdout}\n${stderr}`);
	assert.match(stdout, /RESET_CALLED/, `reset did not run:\n${stdout}\n${stderr}`);
	assert.doesNotMatch(stdout, /BODY_CALLED/, `body ran after cancellation:\n${stdout}\n${stderr}`);
	assert.match(stdout, /JOURNEY_NEXT_CLEAN/, `next fixture saw leaked rows:\n${stdout}\n${stderr}`);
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

test('withTrigger preserves an enclosing trigger when a duplicate CREATE TRIGGER fails', async () => {
	const sqlite = new DatabaseSync(':memory:');
	sqlite.exec('CREATE TABLE items (id INTEGER PRIMARY KEY)');
	const db = makeSqliteAdapter(sqlite);
	await withTrigger(db, 'injected', 'BEFORE INSERT ON items', async () => {
		await assert.rejects(
			() => withTrigger(db, 'injected', 'BEFORE INSERT ON items', () => {}),
			/already exists/
		);
		const count = sqlite
			.prepare("SELECT COUNT(*) AS n FROM sqlite_master WHERE type = 'trigger' AND name = ?")
			.get('injected').n;
		assert.equal(count, 1, 'duplicate trigger failure must not drop enclosing trigger');
		assert.throws(() => sqlite.exec('INSERT INTO items VALUES (1)'), /injected/);
	});
	const afterOuter = sqlite
		.prepare("SELECT COUNT(*) AS n FROM sqlite_master WHERE type = 'trigger' AND name = ?")
		.get('injected').n;
	assert.equal(afterOuter, 0, 'outer scope drops its trigger on exit');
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

		await test('unresponsive child escalates SIGINT to SIGKILL before removing stateDir, spawns attached, and stop is idempotent', async () => {
			const order = [];
			const spawnOptions = [];
			const child = makeFakeChild({ exitOn: 'SIGKILL' });
			const signals = new EventEmitter();
			const fetched = [];
			const realFs = await import('node:fs');
			const wrappedFs = {
				mkdtempSync: realFs.mkdtempSync,
				readFileSync: realFs.readFileSync,
				writeFileSync: realFs.writeFileSync,
				rmSync(target, options) {
					order.push(`${path.basename(String(target))}:${child.signalCode}`);
					return realFs.rmSync(target, options);
				}
			};
			const readyToken = 'tok-unresponsive-19993';
			const cleanupToken = 'tok-cleanup-19993';
			const cleanupTargets = () => ({
				emails: ['owner+cafebabe@example.com'],
				user_ids: ['usr_0123456789abcdefghjkmnpqrs'],
				workspace_ids: ['ws_0123456789abcdefghjkmnpqrs'],
				invite_ids: ['inv_conf_1']
			});
			const cleanupRequests = [];
			await withLocalWorker(
				{
					base: 'http://127.0.0.1:19993',
					port: 19993,
					runId: 'cafebabe',
					readyToken,
					cleanupToken,
					cleanupTargets,
					root,
					wrangler: '/bin/wrangler',
					envVars: { ACCOUNT_SECRET_KEY: 'abc' },
					baseDir: tempBase,
					killGraceMs: 5,
					deps: {
						fs: wrappedFs,
						execFileSync() {},
						spawn: (_cmd, _args, options) => {
							spawnOptions.push(options);
							return child;
						},
						fetch: async (url, init) => {
							fetched.push(url);
							if (url.endsWith('/__test/ready')) return readyJson(readyToken);
							cleanupRequests.push({
								headers: init?.headers,
								body: JSON.parse(String(init?.body ?? 'null'))
							});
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
					const callerToml = readFileSync(
						path.join(handle.stateDir, 'caller.wrangler.toml'),
						'utf8'
					);
					assert.match(callerToml, new RegExp(`KOFRA_E2E_READY_TOKEN = "${readyToken}"`));
					assert.match(callerToml, new RegExp(`KOFRA_E2E_CLEANUP_TOKEN = "${cleanupToken}"`));
				}
			);
			assert.deepEqual(cleanupRequests, [
				{
					headers: {
						'Content-Type': 'application/json',
						Authorization: `Bearer ${cleanupToken}`
					},
					body: cleanupTargets()
				}
			]);
			assert.equal(spawnOptions.length, 1);
			assert.equal(
				spawnOptions[0].detached,
				false,
				'server shares process fate with terminal Ctrl-C'
			);
			assert.deepEqual(child.signals, ['SIGINT', 'SIGKILL']);
			assert.equal(order.length, 3);
			assert.equal(order[0], '.dev.vars:SIGKILL', 'unlinks .dev.vars first after child exits');
			assert.equal(order[1], 'wrangler.toml:SIGKILL', 'unlinks wrangler.toml second');
			assert.match(order[2], /^kofra-api-e2e-.*:SIGKILL$/, 'removes stateDir after child exits');
			assert.deepEqual(fetched, [
				'http://127.0.0.1:19993/__test/ready',
				'http://127.0.0.1:19993/__test/cleanup'
			]);
			assert.deepEqual(readdirSync(tempBase), []);
		});

		await test('SIGINT followed by SIGTERM keeps handlers until cleanup finishes and exits once', async () => {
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
					order.push(`${path.basename(String(target))}:${child.signalCode}`);
					return realFs.rmSync(target, options);
				}
			};
			const readyToken = 'tok-sigint-sigterm-19994';
			const lifecycle = createLocalWorkerLifecycle({
				base: 'http://127.0.0.1:19994',
				port: 19994,
				runId: '12345678',
				readyToken,
				root,
				wrangler: '/bin/wrangler',
				envVars: { ACCOUNT_SECRET_KEY: 'abc' },
				baseDir: tempBase,
				killGraceMs: 15,
				deps: {
					fs: wrappedFs,
					execFileSync() {},
					spawn: () => child,
					fetch: async (url) =>
						url.endsWith('/__test/ready')
							? readyJson(readyToken)
							: new Response(null, { status: 204 }),
					sleep: (ms) => new Promise((resolve) => setTimeout(resolve, Math.min(ms, 15))),
					signals,
					exit: (signal) => exitedWith.push(signal)
				}
			});
			await lifecycle.start();
			signals.emit('SIGINT', 'SIGINT');
			assert.equal(
				signals.listenerCount('SIGTERM'),
				1,
				'keeps SIGTERM handler attached while async stop runs'
			);
			signals.emit('SIGTERM', 'SIGTERM');
			await new Promise((resolve) => setTimeout(resolve, 60));
			assert.equal(lifecycle.closed, true);
			assert.deepEqual(child.signals, ['SIGINT', 'SIGKILL']);
			assert.equal(order[0], '.dev.vars:SIGKILL');
			assert.equal(order[1], 'wrangler.toml:SIGKILL');
			assert.match(order[2], /^kofra-api-e2e-.*:SIGKILL$/);
			assert.deepEqual(exitedWith, ['SIGINT']);
			assert.deepEqual(readdirSync(tempBase), []);
			assert.equal(signals.listenerCount('SIGINT'), 0);
			assert.equal(signals.listenerCount('SIGTERM'), 0);
			assert.equal(signals.listenerCount('exit'), 0);
		});

		await test('exit event firing mid-stop still runs cleanupSync and removes .dev.vars and stateDir', async () => {
			const child = makeFakeChild({ exitOn: 'NEVER' });
			const signals = new EventEmitter();
			const readyToken = 'tok-exit-mid-stop-19995';
			const lifecycle = createLocalWorkerLifecycle({
				base: 'http://127.0.0.1:19995',
				port: 19995,
				runId: 'aabbccdd',
				readyToken,
				root,
				wrangler: '/bin/wrangler',
				envVars: { ACCOUNT_SECRET_KEY: 'abc' },
				baseDir: tempBase,
				killGraceMs: 5_000,
				deps: {
					execFileSync() {},
					spawn: () => child,
					fetch: async (url) =>
						url.endsWith('/__test/ready')
							? readyJson(readyToken)
							: new Response(null, { status: 204 }),
					signals,
					exit: () => {}
				}
			});
			const handle = await lifecycle.start();
			assert.equal(existsSync(path.join(handle.stateDir, '.dev.vars')), true);
			signals.emit('SIGINT', 'SIGINT');
			signals.emit('exit', 130);
			assert.equal(existsSync(path.join(handle.stateDir, '.dev.vars')), false);
			assert.deepEqual(readdirSync(tempBase), []);
			assert.ok(child.signals.includes('SIGINT'));
			assert.equal(
				signals.listenerCount('SIGTERM'),
				1,
				'keeps SIGTERM handler attached during exit so follow-up SIGTERM cannot abort other exit cleanups'
			);
			child.signalCode = 'SIGINT';
			child.emit('exit', null, 'SIGINT');
			await lifecycle.stop();
			assert.equal(signals.listenerCount('SIGINT'), 0);
			assert.equal(signals.listenerCount('SIGTERM'), 0);
			assert.equal(signals.listenerCount('exit'), 0);
		});

		await test('shutdown fences prevent spawning after migration or accepting readiness after stop begins', async () => {
			const signals1 = new EventEmitter();
			let resolveMigration;
			let spawned = false;
			const lifecycle1 = createLocalWorkerLifecycle({
				base: 'http://127.0.0.1:19996',
				port: 19996,
				runId: '11223344',
				root,
				wrangler: '/bin/wrangler',
				envVars: { ACCOUNT_SECRET_KEY: 'abc' },
				baseDir: tempBase,
				deps: {
					execFile: () =>
						new Promise((resolve) => {
							resolveMigration = resolve;
						}),
					spawn: () => {
						spawned = true;
						return makeFakeChild();
					},
					fetch: async () => new Response(null, { status: 404 }),
					sleep: async () => {},
					signals: signals1,
					exit: () => {}
				}
			});
			const startPromise = lifecycle1.start();
			await new Promise((resolve) => setTimeout(resolve, 10));
			signals1.emit('SIGINT', 'SIGINT');
			resolveMigration();
			await assert.rejects(() => startPromise, /cancelled by shutdown/);
			assert.equal(spawned, false, 'must not spawn Wrangler after shutdown began');
			assert.deepEqual(readdirSync(tempBase), []);

			const signals2 = new EventEmitter();
			let resolveFetch;
			const child2 = makeFakeChild({ exitOn: 'SIGINT' });
			const readyToken2 = 'tok-fence-19997';
			const lifecycle2 = createLocalWorkerLifecycle({
				base: 'http://127.0.0.1:19997',
				port: 19997,
				runId: '55667788',
				readyToken: readyToken2,
				root,
				wrangler: '/bin/wrangler',
				envVars: { ACCOUNT_SECRET_KEY: 'abc' },
				baseDir: tempBase,
				deps: {
					execFileSync() {},
					spawn: () => child2,
					fetch: () =>
						new Promise((resolve) => {
							resolveFetch = resolve;
						}),
					sleep: async () => {},
					signals: signals2,
					exit: () => {}
				}
			});
			const startPromise2 = lifecycle2.start();
			await new Promise((resolve) => setTimeout(resolve, 10));
			signals2.emit('SIGINT', 'SIGINT');
			resolveFetch(readyJson(readyToken2));
			await assert.rejects(() => startPromise2, /cancelled by shutdown/);
			assert.equal(lifecycle2.ready, false, 'must not mark ready after shutdown began');
			assert.deepEqual(readdirSync(tempBase), []);
		});

		await test('EPIPE on closed runner stdout/stderr triggers shutdown cleanup instead of aborting', async () => {
			const child = makeFakeChild({ exitOn: 'SIGINT' });
			const signals = new EventEmitter();
			const stdout = new EventEmitter();
			const stderr = new EventEmitter();
			const exitedWith = [];
			const readyToken = 'tok-epipe-19998';
			const lifecycle = createLocalWorkerLifecycle({
				base: 'http://127.0.0.1:19998',
				port: 19998,
				runId: '10203040',
				readyToken,
				root,
				wrangler: '/bin/wrangler',
				envVars: { ACCOUNT_SECRET_KEY: 'abc' },
				baseDir: tempBase,
				killGraceMs: 10,
				deps: {
					execFileSync() {},
					spawn: () => child,
					fetch: async (url) =>
						url.endsWith('/__test/ready')
							? readyJson(readyToken)
							: new Response(null, { status: 204 }),
					sleep: (ms) => new Promise((resolve) => setTimeout(resolve, Math.min(ms, 10))),
					signals,
					stdout,
					stderr,
					exit: (signal) => exitedWith.push(signal)
				}
			});
			await lifecycle.start();
			const epipe = Object.assign(new Error('write EPIPE'), { code: 'EPIPE' });
			stdout.emit('error', epipe);
			await new Promise((resolve) => setTimeout(resolve, 40));
			assert.equal(lifecycle.closed, true);
			assert.deepEqual(child.signals, ['SIGINT']);
			assert.deepEqual(exitedWith, ['SIGTERM']);
			assert.deepEqual(readdirSync(tempBase), []);
			assert.equal(stdout.listenerCount('error'), 0);
			assert.equal(stderr.listenerCount('error'), 0);
		});

		await test('stalled cleanup fetch times out and aborts immediately on SIGINT', async () => {
			const child1 = makeFakeChild({ exitOn: 'SIGINT' });
			const signals1 = new EventEmitter();
			const readyToken1 = 'tok-cleanup-19999';
			const lifecycle1 = createLocalWorkerLifecycle({
				base: 'http://127.0.0.1:19999',
				port: 19999,
				runId: 'deadbeef',
				readyToken: readyToken1,
				root,
				wrangler: '/bin/wrangler',
				envVars: { ACCOUNT_SECRET_KEY: 'abc' },
				baseDir: tempBase,
				cleanupTimeoutMs: 30,
				deps: {
					execFileSync() {},
					spawn: () => child1,
					fetch: (url, init) => {
						if (url.endsWith('/__test/ready')) return Promise.resolve(readyJson(readyToken1));
						return new Promise((_resolve, reject) => {
							init?.signal?.addEventListener('abort', () => reject(new Error('timeout abort')));
						});
					},
					sleep: async () => {},
					signals: signals1
				}
			});
			await lifecycle1.start();
			await assert.rejects(() => lifecycle1.stop(), /the run removes the rows it made/);
			assert.deepEqual(child1.signals, ['SIGINT']);
			assert.deepEqual(readdirSync(tempBase), []);

			const child2 = makeFakeChild({ exitOn: 'SIGINT' });
			const signals2 = new EventEmitter();
			const exitedWith = [];
			let cleanupSignal = null;
			const readyToken2 = 'tok-cleanup-20000';
			const lifecycle2 = createLocalWorkerLifecycle({
				base: 'http://127.0.0.1:20000',
				port: 20000,
				runId: 'feedface',
				readyToken: readyToken2,
				root,
				wrangler: '/bin/wrangler',
				envVars: { ACCOUNT_SECRET_KEY: 'abc' },
				baseDir: tempBase,
				cleanupTimeoutMs: 10_000,
				deps: {
					execFileSync() {},
					spawn: () => child2,
					fetch: (url, init) => {
						if (url.endsWith('/__test/ready')) return Promise.resolve(readyJson(readyToken2));
						cleanupSignal = init?.signal ?? null;
						return new Promise((_resolve, reject) => {
							init?.signal?.addEventListener('abort', () => reject(new Error('signal abort')));
						});
					},
					sleep: async () => {},
					signals: signals2,
					exit: (sig) => exitedWith.push(sig)
				}
			});
			await lifecycle2.start();
			const stopPromise = lifecycle2.stop();
			await new Promise((resolve) => setTimeout(resolve, 10));
			assert.equal(cleanupSignal?.aborted, false);
			const sigAt = Date.now();
			signals2.emit('SIGINT', 'SIGINT');
			assert.equal(cleanupSignal?.aborted, true);
			await assert.rejects(() => stopPromise, /the run removes the rows it made/);
			assert.ok(Date.now() - sigAt < 1_000, 'SIGINT aborts cleanup well before cleanupTimeoutMs');
			await new Promise((resolve) => setTimeout(resolve, 20));
			assert.deepEqual(child2.signals, ['SIGINT']);
			assert.deepEqual(exitedWith, ['SIGINT']);
			assert.deepEqual(readdirSync(tempBase), []);
		});

		await test('SIGINT followed by SIGHUP (session-leader exit) finishes cleanup before exiting', async () => {
			const child = makeFakeChild({ exitOn: 'SIGKILL' });
			const signals = new EventEmitter();
			const exitedWith = [];
			const readyToken = 'tok-sighup-20001';
			const lifecycle = createLocalWorkerLifecycle({
				base: 'http://127.0.0.1:20001',
				port: 20001,
				runId: 'cafe1234',
				readyToken,
				root,
				wrangler: '/bin/wrangler',
				envVars: { ACCOUNT_SECRET_KEY: 'abc' },
				baseDir: tempBase,
				killGraceMs: 15,
				deps: {
					execFileSync() {},
					spawn: () => child,
					fetch: async () => readyJson(readyToken),
					sleep: (ms) => new Promise((resolve) => setTimeout(resolve, Math.min(ms, 15))),
					signals,
					exit: (sig) => exitedWith.push(sig)
				}
			});
			await lifecycle.start();
			assert.equal(signals.listenerCount('SIGHUP'), 1);
			signals.emit('SIGINT', 'SIGINT');
			assert.equal(signals.listenerCount('SIGHUP'), 1);
			signals.emit('SIGHUP', 'SIGHUP');
			await new Promise((resolve) => setTimeout(resolve, 60));
			assert.deepEqual(child.signals, ['SIGINT', 'SIGKILL']);
			assert.deepEqual(exitedWith, ['SIGINT']);
			assert.deepEqual(readdirSync(tempBase), []);
			assert.equal(signals.listenerCount('SIGHUP'), 0);
		});

		await test('signal handlers stay attached through stop() and active exit cleanups before detaching', async () => {
			const baselineListeners = {
				SIGINT: process.listenerCount('SIGINT'),
				SIGTERM: process.listenerCount('SIGTERM'),
				SIGHUP: process.listenerCount('SIGHUP')
			};
			const child = makeFakeChild({ exitOn: 'SIGINT' });
			const exitedWith = [];
			let observedDuringActiveCleanup = null;
			let resolveDone;
			const done = new Promise((resolve) => {
				resolveDone = resolve;
			});
			const readyToken = 'tok-active-exit-20002';
			const lifecycle = createLocalWorkerLifecycle({
				base: 'http://127.0.0.1:20002',
				port: 20002,
				runId: 'babe5678',
				readyToken,
				root,
				wrangler: '/bin/wrangler',
				envVars: { ACCOUNT_SECRET_KEY: 'abc' },
				baseDir: tempBase,
				deps: {
					execFileSync() {},
					spawn: () => child,
					fetch: async () => readyJson(readyToken),
					sleep: async () => {},
					stdout: null,
					stderr: null,
					exit: (sig) => {
						exitedWith.push({
							sig,
							listenersAtExit: {
								SIGINT: process.listenerCount('SIGINT') - baselineListeners.SIGINT,
								SIGTERM: process.listenerCount('SIGTERM') - baselineListeners.SIGTERM,
								SIGHUP: process.listenerCount('SIGHUP') - baselineListeners.SIGHUP
							}
						});
						resolveDone();
					}
				}
			});
			await lifecycle.start();
			const watchedFs = {
				mkdtempSync,
				rmSync(target, options) {
					if (
						observedDuringActiveCleanup === null &&
						String(target).includes('kofra-active-cleanup-')
					) {
						observedDuringActiveCleanup = {
							SIGINT: process.listenerCount('SIGINT') - baselineListeners.SIGINT,
							SIGTERM: process.listenerCount('SIGTERM') - baselineListeners.SIGTERM,
							SIGHUP: process.listenerCount('SIGHUP') - baselineListeners.SIGHUP
						};
					}
					return rmSync(target, options);
				}
			};
			let releaseActiveDir;
			const activeDirReady = new Promise((resolve) => {
				releaseActiveDir = resolve;
			});
			const activeDirTask = withTempDir(
				'kofra-active-cleanup-',
				async () => {
					releaseActiveDir();
					await done;
				},
				{ fs: watchedFs, baseDir: tempBase }
			);
			await activeDirReady;
			process.emit('SIGINT', 'SIGINT');
			await done;
			await activeDirTask;
			assert.deepEqual(observedDuringActiveCleanup, { SIGINT: 1, SIGTERM: 1, SIGHUP: 1 });
			assert.deepEqual(exitedWith, [
				{ sig: 'SIGINT', listenersAtExit: { SIGINT: 0, SIGTERM: 0, SIGHUP: 0 } }
			]);
			assert.deepEqual(readdirSync(tempBase), []);
		});

		await test('rejects occupied port before spawning and never accepts an existing server as ready', async () => {
			const blocker = net.createServer();
			await new Promise((resolve) => blocker.listen(0, '127.0.0.1', resolve));
			const address = blocker.address();
			const busyPort = typeof address === 'object' && address ? address.port : 0;
			try {
				const lifecycle = createLocalWorkerLifecycle({
					base: `http://127.0.0.1:${busyPort}`,
					port: busyPort,
					runId: '99aabbcc',
					root,
					wrangler: '/nonexistent/wrangler',
					envVars: { ACCOUNT_SECRET_KEY: 'abc' },
					baseDir: tempBase,
					deps: {
						execFileSync() {},
						fetch: async () => new Response(null, { status: 404 }),
						sleep: async () => {},
						signals: new EventEmitter()
					}
				});
				await assert.rejects(() => lifecycle.start(), /already in use/);
				assert.equal(lifecycle.ready, false);
				assert.deepEqual(readdirSync(tempBase), []);
			} finally {
				await new Promise((resolve) => blocker.close(resolve));
			}
		});

		await test('refuses a competing listener that answers 404 or a different run token and skips cleanup', async () => {
			const seen404 = [];
			const child404 = makeFakeChild({ exitOn: 'SIGINT' });
			const lifecycle404 = createLocalWorkerLifecycle({
				base: 'http://127.0.0.1:20003',
				port: 20003,
				runId: 'deadbeef',
				readyToken: 'expected-token-1',
				root,
				wrangler: '/bin/wrangler',
				envVars: { ACCOUNT_SECRET_KEY: 'abc' },
				baseDir: tempBase,
				readyAttempts: 3,
				deps: {
					execFileSync() {},
					spawn: () => child404,
					fetch: async (url, init) => {
						seen404.push(`${init?.method ?? 'GET'} ${url}`);
						return new Response(null, { status: 404 });
					},
					sleep: async () => {},
					signals: new EventEmitter()
				}
			});
			await assert.rejects(() => lifecycle404.start(), /did not start/);
			assert.equal(lifecycle404.ready, false);
			assert.deepEqual(
				seen404.filter((entry) => entry.startsWith('POST ')),
				[],
				'must not send /__test/cleanup to a competing 404 listener'
			);
			assert.deepEqual(readdirSync(tempBase), []);

			const seenOther = [];
			const childOther = makeFakeChild({ exitOn: 'SIGINT' });
			const lifecycleOther = createLocalWorkerLifecycle({
				base: 'http://127.0.0.1:20004',
				port: 20004,
				runId: 'deadbeef',
				readyToken: 'expected-token-2',
				root,
				wrangler: '/bin/wrangler',
				envVars: { ACCOUNT_SECRET_KEY: 'abc' },
				baseDir: tempBase,
				readyAttempts: 5,
				deps: {
					execFileSync() {},
					spawn: () => childOther,
					fetch: async (url, init) => {
						seenOther.push(`${init?.method ?? 'GET'} ${url}`);
						return readyJson('foreign-run-token');
					},
					sleep: async () => {},
					signals: new EventEmitter()
				}
			});
			await assert.rejects(() => lifecycleOther.start(), /different run/);
			assert.equal(lifecycleOther.ready, false);
			assert.deepEqual(
				seenOther.filter((entry) => entry.startsWith('POST ')),
				[],
				'must not send /__test/cleanup to another run'
			);
			assert.deepEqual(childOther.signals, ['SIGINT']);
			assert.deepEqual(readdirSync(tempBase), []);
		});
	} finally {
		rmSync(sandbox, { recursive: true, force: true });
	}
});

test('real node --test Ctrl-C SIGINT cleans subprocesses, temp dirs, and allows immediate same-port rerun', async () => {
	if (process.platform === 'win32') return;
	const sandbox = mkdtempSync(path.join(tmpdir(), 'kofra-real-sigint-'));
	const lifecycleUrl = pathToFileURL(path.resolve('workers/kofra-api/e2e/lifecycle.mjs')).href;
	try {
		const root = makeFakeRoot(sandbox);
		const fakeWrangler = path.join(sandbox, 'fake-wrangler.mjs');
		writeFileSync(
			fakeWrangler,
			[
				"import http from 'node:http';",
				"import { readFileSync, writeFileSync } from 'node:fs';",
				'const mode = process.argv[2];',
				"if (mode === 'd1') {",
				'  const pidFile = process.env.FAKE_MIGRATOR_PID_FILE;',
				'  if (pidFile) writeFileSync(pidFile, String(process.pid));',
				'  const delayMs = Number(process.env.FAKE_MIGRATION_MS ?? 50);',
				'  setTimeout(() => process.exit(0), delayMs);',
				"} else if (mode === 'dev') {",
				"  const portIdx = process.argv.indexOf('--port');",
				'  const port = Number(process.argv[portIdx + 1]);',
				"  const cfgIdx = process.argv.indexOf('-c');",
				"  const cfg = cfgIdx !== -1 ? readFileSync(process.argv[cfgIdx + 1], 'utf8') : '';",
				'  const tokMatch = /KOFRA_E2E_READY_TOKEN\\s*=\\s*"([^"]+)"/.exec(cfg);',
				"  const readyToken = tokMatch ? tokMatch[1] : '';",
				'  const pidFile = process.env.FAKE_SERVER_PID_FILE;',
				'  if (pidFile) writeFileSync(pidFile, String(process.pid));',
				'  const srv = http.createServer((req, res) => {',
				"    if (req.url === '/__test/ready' && readyToken) {",
				"      res.writeHead(200, { 'Content-Type': 'application/json' });",
				'      res.end(JSON.stringify({ ready_token: readyToken, public_status: 404 }));',
				'      return;',
				'    }',
				'    res.statusCode = 404;',
				'    res.end();',
				'  });',
				'  srv.keepAliveTimeout = 1;',
				"  srv.listen(port, '127.0.0.1');",
				'  const stop = () => { srv.closeAllConnections?.(); srv.close(() => process.exit(0)); setTimeout(() => process.exit(0), 50); };',
				"  process.on('SIGINT', stop);",
				"  process.on('SIGTERM', stop);",
				'}'
			].join('\n'),
			{ mode: 0o755 }
		);
		const fakeWranglerBin = path.join(sandbox, 'fake-wrangler');
		writeFileSync(
			fakeWranglerBin,
			`#!/bin/sh\nexec ${JSON.stringify(process.execPath)} ${JSON.stringify(fakeWrangler)} "$@"\n`,
			{ mode: 0o755 }
		);

		const cleanEnv = (extra) => {
			const env = { ...process.env, ...extra };
			delete env.NODE_TEST_CONTEXT;
			return env;
		};

		const runInterruptScenario = async (scenarioName, { migrationMs, simulateMiniflareExit }) => {
			const port = await allocatePort();
			const isoTmp = path.join(sandbox, `tmp-${scenarioName}`);
			mkdirSync(isoTmp, { recursive: true });
			const pidFile = path.join(sandbox, `pid-${scenarioName}`);
			const testFile = path.join(sandbox, `suite-${scenarioName}.test.mjs`);
			writeFileSync(
				testFile,
				[
					"import { after, before, test } from 'node:test';",
					"import { writeFileSync } from 'node:fs';",
					"import path from 'node:path';",
					`import { createLocalWorkerLifecycle, withTempDir } from ${JSON.stringify(lifecycleUrl)};`,
					`const port = ${port};`,
					`const lifecycle = createLocalWorkerLifecycle({`,
					`  base: 'http://127.0.0.1:' + port,`,
					`  port,`,
					`  runId: 'deadbeef',`,
					`  root: ${JSON.stringify(root)},`,
					`  wrangler: ${JSON.stringify(fakeWranglerBin)},`,
					`  envVars: { ACCOUNT_SECRET_KEY: 'synthetic' },`,
					`  baseDir: ${JSON.stringify(isoTmp)},`,
					`  readyPollMs: 50,`,
					`  readyAttempts: 100`,
					`});`,
					`before(() => lifecycle.start());`,
					`after(() => lifecycle.stop());`,
					`test('active workload', async (t) => {`,
					`  await withTempDir('kofra-api-bundle-', async (bundleDir) => {`,
					`    writeFileSync(path.join(bundleDir, 'marker.txt'), 'ok');`,
					simulateMiniflareExit
						? `    process.on('SIGINT', () => process.exit(130));`
						: `    void 0;`,
					`    for (let i = 0; i < 40; i++) {`,
					`      await t.test('step ' + i, async () => {`,
					`        await new Promise((r) => setTimeout(r, 25));`,
					`      });`,
					`    }`,
					`  }, { baseDir: ${JSON.stringify(isoTmp)} });`,
					`});`
				].join('\n')
			);

			const runner = spawn(process.execPath, ['--test', testFile], {
				detached: true,
				stdio: ['ignore', 'pipe', 'pipe'],
				env: cleanEnv({
					FAKE_MIGRATION_MS: String(migrationMs),
					FAKE_MIGRATOR_PID_FILE: migrationMs > 1000 ? pidFile : '',
					FAKE_SERVER_PID_FILE: migrationMs <= 1000 ? pidFile : ''
				})
			});
			const killRunnerOnAbort = () => {
				try {
					if (existsSync(pidFile)) {
						const childPid = Number(readFileSync(pidFile, 'utf8').trim());
						if (childPid > 0 && childPid !== process.pid) {
							try {
								process.kill(-childPid, 'SIGKILL');
							} catch {
								void 0;
							}
							try {
								process.kill(childPid, 'SIGKILL');
							} catch {
								void 0;
							}
						}
					}
				} catch {
					void 0;
				}
				try {
					if (runner.pid) process.kill(-runner.pid, 'SIGKILL');
				} catch {
					void 0;
				}
			};
			process.on('SIGINT', killRunnerOnAbort);
			process.on('SIGTERM', killRunnerOnAbort);
			process.on('SIGHUP', killRunnerOnAbort);
			process.on('exit', killRunnerOnAbort);
			let runnerErr = '';
			runner.stderr.on('data', (chunk) => {
				runnerErr += chunk.toString();
			});
			try {
				if (migrationMs > 1000) {
					for (let i = 0; i < 100; i++) {
						if (existsSync(pidFile)) break;
						await new Promise((r) => setTimeout(r, 50));
					}
					assert.equal(
						existsSync(pidFile),
						true,
						`${scenarioName}: migrator started (${runnerErr})`
					);
				} else {
					for (let i = 0; i < 100; i++) {
						try {
							const res = await fetch(`http://127.0.0.1:${port}/public/`);
							if (res.status === 404) break;
						} catch {
							void 0;
						}
						await new Promise((r) => setTimeout(r, 50));
					}
					await new Promise((r) => setTimeout(r, 250));
				}
				const runnerClosed = new Promise((resolve) => runner.once('close', resolve));
				process.kill(-runner.pid, 'SIGINT');
				if (scenarioName === 'session-leader-sighup') {
					await new Promise((r) => setTimeout(r, 5));
					try {
						process.kill(-runner.pid, 'SIGHUP');
					} catch {
						void 0;
					}
				}
				await runnerClosed;
				let cleaned = false;
				let childPid = 0;
				for (let i = 0; i < 40; i++) {
					const left = readdirSync(isoTmp);
					let portOpen = false;
					try {
						portOpen = (await fetch(`http://127.0.0.1:${port}/public/`)).status > 0;
					} catch {
						portOpen = false;
					}
					if (!childPid && existsSync(pidFile)) {
						childPid = Number(readFileSync(pidFile, 'utf8').trim());
					}
					const childAlive = childPid > 0 && isPidAlive(childPid);
					if (left.length === 0 && !portOpen && !childAlive) {
						cleaned = true;
						break;
					}
					await new Promise((r) => setTimeout(r, 50));
				}
				assert.equal(
					cleaned,
					true,
					`${scenarioName}: left files ${JSON.stringify(readdirSync(isoTmp))}`
				);
				if (childPid > 0) {
					assert.equal(isPidAlive(childPid), false, `${scenarioName}: child ${childPid} exited`);
				}

				const rerunFile = path.join(sandbox, `rerun-${scenarioName}.test.mjs`);
				writeFileSync(
					rerunFile,
					[
						"import assert from 'node:assert/strict';",
						"import { after, before, test } from 'node:test';",
						`import { createLocalWorkerLifecycle } from ${JSON.stringify(lifecycleUrl)};`,
						`const port = ${port};`,
						`const lifecycle = createLocalWorkerLifecycle({`,
						`  base: 'http://127.0.0.1:' + port,`,
						`  port,`,
						`  runId: 'feedface',`,
						`  root: ${JSON.stringify(root)},`,
						`  wrangler: ${JSON.stringify(fakeWranglerBin)},`,
						`  envVars: { ACCOUNT_SECRET_KEY: 'synthetic' },`,
						`  baseDir: ${JSON.stringify(isoTmp)},`,
						`  readyPollMs: 50,`,
						`  readyAttempts: 100`,
						`});`,
						`before(() => lifecycle.start());`,
						`after(() => lifecycle.stop({ failedSetup: true }));`,
						`test('same-port rerun', async () => {`,
						`  const res = await fetch('http://127.0.0.1:' + port + '/public/');`,
						`  assert.equal(res.status, 404);`,
						`});`
					].join('\n')
				);
				const rerun = spawn(process.execPath, ['--test', rerunFile], {
					stdio: ['ignore', 'pipe', 'pipe'],
					env: cleanEnv({ FAKE_MIGRATION_MS: '10' })
				});
				const rerunCode = await new Promise((resolve) => rerun.once('close', resolve));
				assert.equal(rerunCode, 0, `${scenarioName}: same-port rerun succeeded`);
				assert.deepEqual(readdirSync(isoTmp), [], `${scenarioName}: rerun left no temp files`);
			} finally {
				process.off('SIGINT', killRunnerOnAbort);
				process.off('SIGTERM', killRunnerOnAbort);
				process.off('SIGHUP', killRunnerOnAbort);
				process.off('exit', killRunnerOnAbort);
				try {
					process.kill(-runner.pid, 'SIGKILL');
				} catch {
					void 0;
				}
			}
		};

		await runInterruptScenario('migration', { migrationMs: 5_000, simulateMiniflareExit: false });
		await runInterruptScenario('after-ready-epipe', {
			migrationMs: 10,
			simulateMiniflareExit: false
		});
		await runInterruptScenario('session-leader-sighup', {
			migrationMs: 10,
			simulateMiniflareExit: false
		});
		await runInterruptScenario('during-miniflare-exit', {
			migrationMs: 10,
			simulateMiniflareExit: true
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

test('kofra/e2e-fixture-lifecycle ESLint rule rejects unscoped and aliased resources and names replacements', async () => {
	const eslint = new ESLint({ cwd: process.cwd() });
	const bad = [
		[
			'raw mkdtempSync',
			"import { mkdtempSync } from 'node:fs';\nexport const d = mkdtempSync('/tmp/x');\n",
			/withTempDir/
		],
		[
			'aliased mkdtempSync',
			"import { mkdtempSync as make } from 'node:fs';\nexport const d = make('/tmp/x');\n",
			/withTempDir/
		],
		[
			'member-assigned mkdtempSync alias',
			"import * as fs from 'node:fs';\nconst make = fs.mkdtempSync;\nexport const d = make('/tmp/x');\n",
			/withTempDir/
		],
		[
			'computed member mkdtempSync',
			"import * as fs from 'node:fs';\nexport const d = fs['mkdtempSync']('/tmp/x');\n",
			/withTempDir/
		],
		[
			'aliased mkdtemp',
			"import { mkdtemp as makeAsync } from 'node:fs/promises';\nexport const d = makeAsync('/tmp/x');\n",
			/withTempDir/
		],
		[
			'raw spawn',
			"import { spawn } from 'node:child_process';\nexport const p = spawn('wrangler', []);\n",
			/createLocalWorkerLifecycle/
		],
		[
			'aliased spawn',
			"import { spawn as launch } from 'node:child_process';\nexport const p = launch('wrangler', []);\n",
			/createLocalWorkerLifecycle/
		],
		[
			'destructured renamed spawn parameter',
			"import * as cp from 'node:child_process';\nfunction start({ spawn: launch }) { return launch('wrangler', ['dev']); }\nexport const server = start(cp);\n",
			/createLocalWorkerLifecycle/
		],
		[
			'destructured parameter renamed to spawn',
			"export function start({ other: spawn }) { return spawn('wrangler', ['dev']); }\n",
			/createLocalWorkerLifecycle/
		],
		[
			'computed destructured renamed spawn parameter',
			"export function start({ ['spawn']: launch }) { return launch('wrangler', ['dev']); }\n",
			/createLocalWorkerLifecycle/
		],
		[
			'nested destructured renamed mkdtempSync parameter',
			"export function start({ fs: { mkdtempSync: make } }) { return make('/tmp/x'); }\n",
			/withTempDir/
		],
		[
			'default parameter assigned from cp.spawn',
			"import * as cp from 'node:child_process';\nexport function start(launch = cp.spawn) { return launch('wrangler', ['dev']); }\n",
			/createLocalWorkerLifecycle/
		],
		[
			'destructured default assigned from cp.spawn',
			"import * as cp from 'node:child_process';\nexport function start({ run: launch = cp.spawn }) { return launch('wrangler', ['dev']); }\n",
			/createLocalWorkerLifecycle/
		],
		[
			'catch-clause destructured spawn alias',
			"export function start() { try { throw {}; } catch ({ spawn: launch }) { return launch('wrangler', []); } }\n",
			/createLocalWorkerLifecycle/
		],
		[
			'raw Miniflare',
			'export function f(Miniflare) { return new Miniflare({}); }\n',
			/withBillingWorker/
		],
		[
			'aliased Miniflare import',
			"import { Miniflare as MF } from 'miniflare';\nexport function f() { return new MF({}); }\n",
			/withBillingWorker/
		],
		[
			'destructured dynamic Miniflare alias',
			"export async function f() { const { Miniflare: MF } = await import('miniflare'); return new MF({}); }\n",
			/withBillingWorker/
		],
		[
			'legacy startBillingWorker',
			'export async function f(startBillingWorker, t) { return await startBillingWorker(t); }\n',
			/withBillingWorker/
		],
		[
			'aliased startBillingWorker',
			"import { startBillingWorker as legacy } from './checkout-guard.mjs';\nexport async function f(t) { return await legacy(t); }\n",
			/withBillingWorker/
		],
		[
			'nested spawn shadow still rejects outer raw spawn',
			[
				"import { spawn, execFile } from 'node:child_process';",
				'export function probe(cb) {',
				'\tconst spawn = execFile;',
				"\treturn spawn(process.execPath, ['probe.mjs'], { timeout: 1000 }, cb);",
				'}',
				"export const leaked = spawn('wrangler', []);"
			].join('\n'),
			/createLocalWorkerLifecycle/
		],
		[
			'delayed assignment to spawn',
			"import * as cp from 'node:child_process';\nlet spawn;\nspawn = cp.spawn;\nexport const p = spawn('wrangler', []);\n",
			/createLocalWorkerLifecycle/
		],
		[
			'delayed assignment to mkdtempSync',
			"import * as fs from 'node:fs';\nlet mk;\nmk = fs.mkdtempSync;\nexport const d = mk('/tmp/x');\n",
			/withTempDir/
		],
		[
			'delayed destructured assignment to Miniflare',
			"import * as mfMod from 'miniflare';\nlet MF;\n({ Miniflare: MF } = mfMod);\nexport const mf = new MF({});\n",
			/withBillingWorker/
		],
		[
			'shadowed existsSync writing .dev.vars',
			"import { writeFileSync } from 'node:fs';\nconst existsSync = writeFileSync;\nexport const w = existsSync('.dev.vars', 'A=1');\n",
			/\.dev\.vars/
		],
		[
			'CREATE TRIGGER after quoted SQL comment token and apostrophe',
			"export const sql = \"SELECT 'it''s -- ok'; CREATE TRIGGER bad BEFORE INSERT ON x BEGIN SELECT 1; END\";\n",
			/withTrigger/
		],
		[
			'CREATE TRIGGER after bracket-quoted SQL identifier containing --',
			"export const sql = 'SELECT [--]; CREATE TRIGGER bad BEFORE INSERT ON x BEGIN SELECT 1; END';\n",
			/withTrigger/
		],
		[
			'CREATE TRIGGER after backtick-quoted SQL identifier containing -- and escaped backtick',
			'export const sql = "SELECT `a``--b`; CREATE TRIGGER bad BEFORE INSERT ON x BEGIN SELECT 1; END";\n',
			/withTrigger/
		],
		[
			'CREATE TRIGGER after bracket-quoted SQL identifier containing /*',
			"export const sql = 'SELECT [/*]; CREATE TRIGGER bad BEFORE INSERT ON x BEGIN SELECT 1; END';\n",
			/withTrigger/
		],
		[
			'CREATE TEMP TRIGGER with inline block comment',
			"export const sql = 'CREATE/*x*/TEMP TRIGGER bad BEFORE INSERT ON x BEGIN SELECT 1; END';\n",
			/withTrigger/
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
		"import { execFile } from 'node:child_process';",
		"import { withTempDir, withTrigger } from '../lifecycle.mjs';",
		"import { withBillingWorker } from './checkout-guard.mjs';",
		'export async function ok() {',
		'\tvoid execFile;',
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

	const reverseScope = [
		"import { spawn, execFile } from 'node:child_process';",
		"import { existsSync, readFileSync } from 'node:fs';",
		"import path from 'node:path';",
		'export function unused() {',
		'\tconst execFile = spawn;',
		'\treturn execFile;',
		'}',
		'export function delayedSafe(cb) {',
		'\tlet spawn;',
		'\tspawn = execFile;',
		"\treturn spawn(process.execPath, ['probe.mjs'], cb);",
		'}',
		"export function permitted(cb) { return execFile(process.execPath, ['probe.mjs'], cb); }",
		"export function safeParam({ execFile: run }) { return run(process.execPath, ['probe.mjs']); }",
		"export function safeDefault(run = execFile) { return run(process.execPath, ['probe.mjs']); }",
		"export const hasVars = existsSync('.dev.vars') || existsSync(path.join('/tmp', '.dev.vars'));",
		"export const readVars = readFileSync(path.resolve('/tmp', '.dev.vars'), 'utf8');",
		"export const sqlLineComment = '-- [note] CREATE TRIGGER is forbidden here\\nSELECT 1;';",
		"export const sqlBlockComment = '/* [CREATE TRIGGER] and `CREATE TRIGGER` */ SELECT 1;';"
	].join('\n');
	const [reverseClean] = await eslint.lintText(reverseScope, {
		filePath: path.resolve('workers/kofra-api/e2e/tests/sample-probe.mjs')
	});
	assert.deepEqual(
		reverseClean.messages.filter((m) => m.ruleId === 'kofra/e2e-fixture-lifecycle'),
		[]
	);
});

test('self-test copyWorkspace includes every lint module required by eslint.config.js', async () => {
	await withTempDir('kofra-selftest-copy-', async (dest) => {
		copyWorkspace(dest);
		const eslint = new ESLint({ cwd: dest });
		const [result] = await eslint.lintFiles([
			path.join(dest, 'workers/kofra-api/e2e/tests/external-mode.mjs')
		]);
		assert.deepEqual(result.messages, []);
	});
});

test('self-test collectOwnedProcesses ignores unrelated processes whose argv matches port or tmpdir', async () => {
	if (process.platform === 'win32') return;
	const owned = spawn(process.execPath, ['-e', 'setTimeout(() => {}, 20_000)'], {
		detached: true,
		stdio: 'ignore'
	});
	const unrelated = spawn(process.execPath, ['-e', 'setTimeout(() => {}, 20_000)'], {
		argv0: 'esbuild --define:PORT=41999 /tmp/kofra-self-int',
		stdio: 'ignore'
	});
	try {
		assert.ok(owned.pid && unrelated.pid);
		const ownedGroups = new Set([owned.pid]);
		const ownedPids = new Map([[owned.pid, '']]);
		const found = collectOwnedProcesses(ownedGroups, ownedPids, { requireArgs: true });
		const foundPids = found.map((proc) => proc.pid);
		assert.equal(foundPids.includes(owned.pid), true, 'owned process group member is tracked');
		assert.equal(
			foundPids.includes(unrelated.pid),
			false,
			'unrelated process matching argv substring must never be treated as owned'
		);
	} finally {
		try {
			if (owned.pid) process.kill(-owned.pid, 'SIGKILL');
		} catch {
			void 0;
		}
		try {
			unrelated.kill('SIGKILL');
		} catch {
			void 0;
		}
		await Promise.all([
			new Promise((resolve) => owned.once('close', resolve)),
			new Promise((resolve) => unrelated.once('close', resolve))
		]);
	}
});

test('self-test snapshotDir ignores unchanged pre-existing dirs and detects new wrangler writes', async () => {
	await withTempDir('kofra-snapshot-dir-', async (dir) => {
		const wranglerDir = path.join(dir, '.wrangler');
		assert.equal(snapshotDir(wranglerDir), null);
		mkdirSync(wranglerDir, { recursive: true });
		const emptyBefore = snapshotDir(wranglerDir);
		assert.notEqual(emptyBefore, null);
		assert.equal(snapshotDir(wranglerDir), emptyBefore, 'pre-existing empty dir stays unchanged');
		writeFileSync(path.join(wranglerDir, 'existing.txt'), 'keep');
		const populatedBefore = snapshotDir(wranglerDir);
		assert.notEqual(populatedBefore, emptyBefore, 'new file inside existing dir is detected');
		assert.equal(
			snapshotDir(wranglerDir),
			populatedBefore,
			'unchanged pre-existing populated dir stays equal'
		);
	});
});

test('caller cleanup enforces exact targets, strict email validation, and preserves unlisted shared workspaces', async () => {
	const db = new DatabaseSync(':memory:');
	db.exec('PRAGMA foreign_keys = ON;');
	const migrations = readdirSync('migrations')
		.filter((name) => name.endsWith('.sql'))
		.sort();
	for (const file of migrations) db.exec(readFileSync(path.join('migrations', file), 'utf8'));

	const env = {
		KOFRA_E2E_CLEANUP_TOKEN: 'secret-cleanup-token',
		DB: {
			prepare(sql) {
				let bound = [];
				return {
					bind(...args) {
						bound = args;
						return this;
					},
					async all() {
						return { results: db.prepare(sql).all(...bound) };
					},
					async run() {
						return db.prepare(sql).run(...bound);
					}
				};
			},
			async batch(statements) {
				const out = [];
				for (const stmt of statements) out.push(await stmt.run());
				return out;
			}
		}
	};

	const now = Date.now();
	const ownerId = 'usr_01arz3ndektsv4rrffq69g5fav';
	const viewerId = 'usr_01arz3ndektsv4rrffq69g5faw';
	const sharedWs = 'ws_01arz3ndektsv4rrffq69g5fav';
	const ownedWs = 'ws_01arz3ndektsv4rrffq69g5faw';
	const at = (local, domain) => `${local}${'@'}${domain}`;
	const ownerEmail = at('owner+run1', 'example.com');
	const viewerEmail = at('viewer+run1', 'example.com');
	const hash = new Uint8Array(32).fill(7);

	db.prepare(
		'INSERT INTO account_users (id, email, email_key, name, password_hash, created_at, updated_at) VALUES (?, ?, ?, ?, ?, ?, ?)'
	).run(ownerId, ownerEmail, ownerEmail, 'Owner', 'h', now, now);
	db.prepare(
		'INSERT INTO account_users (id, email, email_key, name, password_hash, created_at, updated_at) VALUES (?, ?, ?, ?, ?, ?, ?)'
	).run(viewerId, viewerEmail, viewerEmail, 'Viewer', 'h', now, now);
	db.prepare(
		'INSERT INTO api_workspaces (id, name, tenant_id, state, created_at) VALUES (?, ?, ?, ?, ?)'
	).run(sharedWs, 'Shared', 't_0000000000000001', 'active', now);
	db.prepare(
		'INSERT INTO api_workspaces (id, name, tenant_id, state, created_at) VALUES (?, ?, ?, ?, ?)'
	).run(ownedWs, 'Viewer Own', 't_0000000000000002', 'active', now);
	db.prepare(
		'INSERT INTO api_members (workspace_id, user_id, role, status, created_at) VALUES (?, ?, ?, ?, ?)'
	).run(sharedWs, ownerId, 'owner', 'active', now);
	db.prepare(
		'INSERT INTO api_members (workspace_id, user_id, role, status, created_at) VALUES (?, ?, ?, ?, ?)'
	).run(sharedWs, viewerId, 'viewer', 'active', now);
	db.prepare(
		'INSERT INTO api_members (workspace_id, user_id, role, status, created_at) VALUES (?, ?, ?, ?, ?)'
	).run(ownedWs, viewerId, 'owner', 'active', now);
	db.prepare(
		`INSERT INTO api_tokens (id, workspace_id, user_id, name, secret_hash, scopes, agent, created_at, expires_at)
		 VALUES (?, ?, ?, ?, ?, ?, 0, ?, ?)`
	).run('tok_owner', sharedWs, ownerId, 'owner-tok', hash, '["buckets:read"]', now, now + 60_000);
	db.prepare(
		`INSERT INTO api_tokens (id, workspace_id, user_id, name, secret_hash, scopes, agent, created_at, expires_at)
		 VALUES (?, ?, ?, ?, ?, ?, 0, ?, ?)`
	).run(
		'tok_viewer',
		sharedWs,
		viewerId,
		'viewer-tok',
		hash,
		'["buckets:read"]',
		now,
		now + 60_000
	);
	db.prepare(
		'INSERT INTO account_invites (id, token_hash, email_key, created_at, expires_at) VALUES (?, ?, ?, ?, ?)'
	).run('inv_viewer', hash, viewerEmail, now, now + 60_000);
	db.prepare(
		'INSERT INTO account_mail_outbox (to_addr, subject, text_body, created_at) VALUES (?, ?, ?, ?)'
	).run(viewerEmail, 'Hello', 'Body', now);

	const post = (body, headers = { Authorization: 'Bearer secret-cleanup-token' }) =>
		caller.fetch(
			new Request('http://127.0.0.1/__test/cleanup', {
				method: 'POST',
				headers: { 'Content-Type': 'application/json', ...headers },
				body: JSON.stringify(body)
			}),
			env
		);

	for (const badEmail of [
		at('a', 'b'),
		at('a..b', 'example.com'),
		at('a', '-example.com'),
		at('.a', 'example.com'),
		at('a', '1.2.3.4'),
		at('a%b', 'example.com')
	]) {
		const res = await post({
			emails: [badEmail],
			user_ids: [],
			workspace_ids: [],
			invite_ids: []
		});
		assert.equal(res.status, 400, `malformed email rejected: ${badEmail}`);
	}

	const ok = await post({
		emails: [viewerEmail],
		user_ids: [viewerId],
		workspace_ids: [ownedWs],
		invite_ids: ['inv_viewer']
	});
	assert.equal(ok.status, 204);

	assert.equal(
		db.prepare('SELECT id FROM api_workspaces WHERE id = ?').get(sharedWs)?.id,
		sharedWs,
		'unlisted shared workspace survives'
	);
	assert.equal(
		db.prepare('SELECT id FROM api_workspaces WHERE id = ?').get(ownedWs),
		undefined,
		'listed workspace deleted'
	);
	assert.equal(
		db.prepare('SELECT id FROM account_users WHERE id = ?').get(ownerId)?.id,
		ownerId,
		'unlisted owner survives'
	);
	assert.equal(
		db.prepare('SELECT id FROM account_users WHERE id = ?').get(viewerId),
		undefined,
		'targeted user deleted'
	);
	assert.equal(
		db.prepare('SELECT id FROM api_tokens WHERE id = ?').get('tok_owner')?.id,
		'tok_owner',
		'owner token on shared workspace survives'
	);
	assert.equal(
		db.prepare('SELECT id FROM api_tokens WHERE id = ?').get('tok_viewer'),
		undefined,
		'targeted user token deleted'
	);
	assert.equal(
		db.prepare('SELECT id FROM account_invites WHERE id = ?').get('inv_viewer'),
		undefined,
		'targeted invite deleted'
	);
	assert.equal(
		db.prepare('SELECT count(*) AS n FROM account_mail_outbox WHERE to_addr = ?').get(viewerEmail)
			.n,
		0,
		'targeted outbox mail deleted'
	);
	db.close();
});
