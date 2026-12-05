// TEST SITE ONLY. Operator steps for the temporary storage fixture of the staging dunning probe:
//
//   node workers/kofra-api/test-site/dunning-storage/dunning-storage.mjs --deploy
//       deploy the fixture with new random tokens and point the staging environment at it
//   node workers/kofra-api/test-site/dunning-storage/dunning-storage.mjs --unset
//       remove the four staging storage settings again
//   node workers/kofra-api/test-site/dunning-storage/dunning-storage.mjs --delete
//       delete the fixture Worker (after the staging release without it) and read back its absence
//
// Needs CLOUDFLARE_API_TOKEN and CLOUDFLARE_ACCOUNT_ID for Wrangler and a gh login that can edit
// the staging environment. The tokens are generated here and reach Wrangler and gh only on stdin;
// nothing prints them or any command output.
import { spawnSync } from 'node:child_process';
import { randomBytes } from 'node:crypto';
import { dirname, resolve } from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';

export const WORKER = 'ts-kofra-api-dunning-storage';
export const ENTRYPOINT = 'DunningStorage';
export const SETTINGS = [
	'STORAGE_SERVICE',
	'STORAGE_ENTRYPOINT',
	'STORAGE_MGMT_TOKEN',
	'STORAGE_MGMT_TOKEN_CONFIRMED'
];
const REPO = 'TogetherWeOwn/kofra-api';
const here = dirname(fileURLToPath(import.meta.url));
const config = resolve(here, 'wrangler.toml');
const wrangler = resolve(here, '../../node_modules/.bin/wrangler');

export function newTokens(random = randomBytes) {
	const standard = random(32).toString('hex');
	const confirmed = random(32).toString('hex');
	if (standard === confirmed) throw new Error('The fixture tokens must differ');
	return { standard, confirmed };
}

/** The deploy commands. Each value travels in `input`, never in the argument list. */
export function deploySteps(tokens) {
	const secrets = JSON.stringify({
		STORAGE_MGMT_TOKEN: tokens.standard,
		STORAGE_MGMT_TOKEN_CONFIRMED: tokens.confirmed
	});
	const setSecret = (name, input) => ({
		label: `Set staging secret ${name}`,
		command: ['gh', 'secret', 'set', name, '--env', 'staging', '-R', REPO],
		input
	});
	return [
		{
			label: 'Deploy the fixture Worker',
			// A POSIX pipe for Wrangler's /dev/stdin reader, as tools/release/deploy.mjs does.
			command: [
				'bash',
				'-o',
				'pipefail',
				'-c',
				'cat | "$@"',
				'--',
				wrangler,
				'deploy',
				'--config',
				config,
				'--secrets-file',
				'/dev/stdin'
			],
			input: secrets,
			cloudflare: true
		},
		setSecret('STORAGE_SERVICE', WORKER),
		setSecret('STORAGE_ENTRYPOINT', ENTRYPOINT),
		setSecret('STORAGE_MGMT_TOKEN', tokens.standard),
		setSecret('STORAGE_MGMT_TOKEN_CONFIRMED', tokens.confirmed)
	];
}

export function unsetSteps() {
	return SETTINGS.map((name) => ({
		label: `Remove staging secret ${name}`,
		command: ['gh', 'secret', 'delete', name, '--env', 'staging', '-R', REPO]
	}));
}

export function deleteSteps() {
	return [
		{
			label: 'Delete the fixture Worker',
			command: [wrangler, 'delete', '--config', config, '--force'],
			cloudflare: true
		}
	];
}

function cloudflareEnv(env) {
	for (const name of ['CLOUDFLARE_API_TOKEN', 'CLOUDFLARE_ACCOUNT_ID'])
		if (!env[name]) throw new Error(`Set ${name}`);
	return {
		PATH: env.PATH,
		HOME: env.HOME,
		CI: '1',
		CLOUDFLARE_API_TOKEN: env.CLOUDFLARE_API_TOKEN,
		CLOUDFLARE_ACCOUNT_ID: env.CLOUDFLARE_ACCOUNT_ID,
		WRANGLER_SEND_METRICS: 'false',
		WRANGLER_LOG_SANITIZE: 'true'
	};
}

function spawn(step, env) {
	const [program, ...args] = step.command;
	const result = spawnSync(program, args, {
		env: step.cloudflare ? cloudflareEnv(env) : env,
		input: step.input ?? '',
		encoding: 'utf8',
		maxBuffer: 4 * 1024 * 1024,
		timeout: 180_000
	});
	return result.status === 0;
}

/** Reads the fixture Worker from the Cloudflare API: true while it exists. */
export async function workerExists(env, fetch = globalThis.fetch) {
	const response = await fetch(
		`https://api.cloudflare.com/client/v4/accounts/${env.CLOUDFLARE_ACCOUNT_ID}/workers/scripts/${WORKER}/settings`,
		{
			headers: { Authorization: `Bearer ${env.CLOUDFLARE_API_TOKEN}` },
			signal: AbortSignal.timeout(20_000)
		}
	);
	if (response.status === 404) return false;
	if (response.ok) return true;
	throw new Error(`The fixture read-back failed (HTTP ${response.status})`);
}

export async function main(
	mode,
	env,
	{ run = spawn, fetch = globalThis.fetch, log = console.log } = {}
) {
	const steps =
		mode === '--deploy'
			? deploySteps(newTokens())
			: mode === '--unset'
				? unsetSteps()
				: mode === '--delete'
					? deleteSteps()
					: null;
	if (!steps) throw new Error('Usage: dunning-storage.mjs --deploy | --unset | --delete');
	if (steps.some((step) => step.cloudflare)) cloudflareEnv(env);
	let failed = 0;
	for (const step of steps) {
		const ok = run(step, env);
		log(`${step.label}: ${ok ? 'success' : 'failed'}`);
		if (!ok) {
			failed++;
			// A half-deployed fixture must not be pointed at; stop at the first deploy failure.
			if (mode === '--deploy') break;
		}
	}
	if (mode === '--delete') {
		const exists = await workerExists(env, fetch);
		log(`Read back the fixture Worker: ${exists ? 'still present' : 'absent (HTTP 404)'}`);
		if (exists) failed++;
	}
	if (failed) throw new Error(`${failed} fixture step(s) failed`);
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
	try {
		await main(process.argv[2], process.env);
	} catch (error) {
		console.error(error.message);
		process.exitCode = 1;
	}
}
