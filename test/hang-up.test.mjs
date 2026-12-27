import assert from 'node:assert/strict';
import { readdirSync, readFileSync } from 'node:fs';
import { createRequire } from 'node:module';
import net from 'node:net';
import { test } from 'node:test';
import { setTimeout as sleep } from 'node:timers/promises';
import { pathToFileURL } from 'node:url';

const root = new URL('../workers/kofra-api/', import.meta.url);
const source = (path) => readFileSync(new URL(path, root), 'utf8');

test('after its client hangs up a revoke finishes and a create does not', async (t) => {
	// Only workerd cancels a request like this. Node and `wrangler dev` hide it.
	const worker = createRequire(new URL('package.json', root));
	const { Miniflare } = await import(
		pathToFileURL(createRequire(worker.resolve('wrangler')).resolve('miniflare'))
	);
	const files = [
		'entry.mjs',
		'private-fetch.mjs',
		'request-log.mjs',
		...readdirSync(new URL('cost-telemetry', root)).map((file) => `cost-telemetry/${file}`)
	];
	const modules = {
		// Two storage calls in a row, without the Rust build.
		'build/index.js': {
			type: 'esm',
			contents: `export default class {
				constructor(ctx, env) { this.env = env; }
				async fetch({ method }) {
					await this.env.STORAGE_MGMT.fetch('http://storage.invalid/first', { method });
					return this.env.STORAGE_MGMT.fetch('http://storage.invalid/second', { method });
				}
			}`
		}
	};
	for (const file of files)
		if (/\.(mjs|json)$/.test(file))
			modules[file] = { type: file.endsWith('.json') ? 'json' : 'esm', contents: source(file) };
	const steps = () => ({ first: Promise.withResolvers(), hungUp: Promise.withResolvers() });
	const calls = { POST: steps(), DELETE: steps() };
	const finished = [];
	const revoked = Promise.withResolvers();
	const mf = new Miniflare({
		workers: [
			{
				config: {
					name: 'api',
					compatibilityDate: /^compatibility_date = "(.+)"$/m.exec(source('wrangler.toml'))[1],
					manifest: { mainModule: 'entry.mjs', modulesRoot: '/', modules },
					env: {
						KOFRA_ENV: { type: 'text', value: 'local' },
						STORAGE_MGMT: {
							type: 'fetcher',
							handler: async ({ method, url }) => {
								if (new URL(url).pathname === '/first') {
									calls[method].first.resolve();
									await calls[method].hungUp.promise;
								} else {
									finished.push(method);
									if (method === 'DELETE') revoked.resolve();
								}
								return new Response(null, { status: 204 });
							}
						}
					}
				}
			}
		],
		cf: false,
		logRequests: false,
		handleStructuredLogs() {}
	});
	t.after(() => mf.dispose());
	const { hostname, port } = await mf.ready;
	// The create goes first, so it has had more time than the revoke.
	for (const [method, path] of [
		['POST', '/v1/keys'],
		['DELETE', '/v1/keys/AKVL000000000001']
	]) {
		const client = net.connect(Number(port), hostname);
		client.on('error', () => {});
		client.write(
			`${method} ${path} HTTP/1.1\r\nHost: api.example.test\r\nContent-Length: 0\r\n\r\n`
		);
		await calls[method].first.promise;
		client.resetAndDestroy();
		await sleep(500); // The runtime needs a moment to see the reset.
		calls[method].hungUp.resolve();
	}
	await Promise.race([revoked.promise, sleep(5000, undefined, { ref: false })]);
	assert.deepEqual(finished, ['DELETE']);
});
