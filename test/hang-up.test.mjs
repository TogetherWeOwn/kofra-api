import assert from 'node:assert/strict';
import { readdirSync, readFileSync } from 'node:fs';
import { createRequire } from 'node:module';
import net from 'node:net';
import { test } from 'node:test';
import { setTimeout as sleep } from 'node:timers/promises';
import { pathToFileURL } from 'node:url';

const root = new URL('../workers/kofra-api/', import.meta.url);
const source = (path) => readFileSync(new URL(path, root), 'utf8');

test('a write that has started finishes after its client hangs up', async (t) => {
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
				async fetch() {
					await this.env.STORAGE_MGMT.fetch('http://storage.invalid/first');
					return this.env.STORAGE_MGMT.fetch('http://storage.invalid/second');
				}
			}`
		}
	};
	for (const file of files)
		if (/\.(mjs|json)$/.test(file))
			modules[file] = { type: file.endsWith('.json') ? 'json' : 'esm', contents: source(file) };
	const first = Promise.withResolvers();
	const hungUp = Promise.withResolvers();
	const second = Promise.withResolvers();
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
							handler: async (request) => {
								if (new URL(request.url).pathname === '/first') {
									first.resolve();
									await hungUp.promise;
								} else second.resolve('finished');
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
	const client = net.connect(Number(port), hostname);
	client.on('error', () => {});
	client.write('DELETE /v1/keys/AKVL000000000001 HTTP/1.1\r\nHost: api.example.test\r\n\r\n');
	await first.promise;
	client.resetAndDestroy();
	await sleep(500); // The runtime needs a moment to see the reset.
	hungUp.resolve();
	assert.equal(
		await Promise.race([second.promise, sleep(5000, 'stopped halfway', { ref: false })]),
		'finished'
	);
});
