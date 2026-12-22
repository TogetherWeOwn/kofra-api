import { readdirSync, readFileSync } from 'node:fs';
import { createRequire } from 'node:module';
import { dirname, extname, join, relative } from 'node:path';
import { pathToFileURL } from 'node:url';

const moduleTypes = { '.js': 'esm', '.mjs': 'esm', '.json': 'json', '.wasm': 'wasm' };

/**
 * Runs the API Worker beside a Wrangler configuration, offline, with that configuration's
 * variables and these secrets. Returns why the Worker would refuse every request, or null.
 */
export async function workerRefusal(configFile, secrets) {
	const { main, compatibility_date, vars } = JSON.parse(readFileSync(configFile, 'utf8'));
	const bundle = dirname(configFile);
	const worker = createRequire(new URL('../../workers/kofra-api/package.json', import.meta.url));
	const { Miniflare } = await import(
		pathToFileURL(createRequire(worker.resolve('wrangler')).resolve('miniflare'))
	);
	const modules = {};
	for (const entry of readdirSync(bundle, { recursive: true, withFileTypes: true })) {
		const type = entry.isFile() && moduleTypes[extname(entry.name)];
		const file = join(entry.parentPath, entry.name);
		if (type)
			modules[relative(bundle, file)] = {
				type,
				contents: readFileSync(file, type === 'wasm' ? undefined : 'utf8')
			};
	}
	const offline = { type: 'fetcher', handler: () => new Response(null, { status: 503 }) };
	const host = 'release.invalid';
	let refused;
	const mf = new Miniflare({
		workers: [
			{
				config: {
					name: 'api',
					compatibilityDate: compatibility_date,
					manifest: { mainModule: main, modulesRoot: '/', modules },
					env: {
						DB: { type: 'd1', id: 'DB' },
						STORAGE_MGMT: offline,
						...Object.fromEntries(
							Object.entries({ ...vars, ...secrets, PUBLIC_API_HOST: host }).map(
								([name, value]) => [name, { type: 'text', value }]
							)
						)
					}
				},
				dev: { outboundService: offline }
			}
		],
		// Otherwise Miniflare downloads a sample `request.cf` object when it starts.
		cf: false,
		logRequests: false,
		handleStructuredLogs({ message }) {
			refused ??= /^config: refused setting (\w+)$/.exec(message)?.[1];
		}
	});
	let status;
	try {
		({ status } = await mf.dispatchFetch(`https://${host}/v1/tokens/verify`));
	} finally {
		await mf.dispose();
	}
	if (refused) return `Invalid setting ${refused}`;
	// Without a token, a Worker that accepts its settings answers 401.
	return status === 401 ? null : `The API Worker answered ${status} with these settings`;
}
