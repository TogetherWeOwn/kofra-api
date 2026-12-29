import assert from 'node:assert/strict';
import { registerHooks } from 'node:module';
import { test } from 'node:test';

const entryUrl = new URL('../workers/kofra-api/entry.mjs', import.meta.url).href;
const hooks = registerHooks({
	resolve(specifier, context, nextResolve) {
		if (context.parentURL === entryUrl) {
			if (specifier === 'cloudflare:workers')
				return nextResolve(
					'data:text/javascript,export class WorkerEntrypoint { constructor(env) { this.env = env } }',
					context
				);
			if (specifier === './build/index.js')
				return nextResolve('data:text/javascript,export default class Api {}', context);
		}
		return nextResolve(specifier, context);
	}
});
let entry;
try {
	entry = await import(entryUrl);
} finally {
	hooks.deregister();
}
const { CredentialEpoch } = entry;

const owner = `usr_${'1'.repeat(26)}`;
const otherUser = `usr_${'2'.repeat(26)}`;
const unknown = `usr_${'3'.repeat(26)}`;

function withEpochs(read) {
	return new CredentialEpoch({
		DB: {
			prepare(sql) {
				assert.equal(sql, 'SELECT epoch FROM account_users WHERE id = ?1');
				return {
					bind(...ids) {
						assert.equal(ids.length, 1);
						return {
							async first(column) {
								assert.equal(column, 'epoch');
								return read(ids[0]);
							}
						};
					}
				};
			}
		}
	});
}

test('credentialEpoch returns only the current epoch for the requested account', async () => {
	const epochs = new Map([
		[owner, 0],
		[otherUser, 7]
	]);
	const rpc = withEpochs((id) => epochs.get(id) ?? null);
	assert.equal(await rpc.credentialEpoch(owner), 0);
	assert.equal(await rpc.credentialEpoch(otherUser), 7);
	assert.equal(await rpc.credentialEpoch(unknown), null);
	epochs.set(owner, 1);
	assert.equal(await rpc.credentialEpoch(owner), 1);
	epochs.delete(owner);
	assert.equal(await rpc.credentialEpoch(owner), null);
});

test('credentialEpoch refuses malformed subjects before querying the store', async () => {
	let lookups = 0;
	const rpc = withEpochs(() => ++lookups);
	for (const sub of [
		null,
		1,
		{ sub: owner },
		'',
		`${owner}\n`,
		`${owner}' OR 1=1`,
		'x'.repeat(4096)
	]) {
		assert.equal(await rpc.credentialEpoch(sub), null);
	}
	assert.equal(lookups, 0);
});

test('credentialEpoch throws when the lookup fails, without the store error', async () => {
	const counted = [];
	const down = () => {
		throw new Error('synthetic database error');
	};
	for (const env of [{ DB: { prepare: down } }, {}]) {
		const rpc = new CredentialEpoch({
			...env,
			WORKER_ERRORS: { writeDataPoint: (point) => counted.push(point) }
		});
		await assert.rejects(rpc.credentialEpoch(owner), (error) => {
			assert.equal(error.message, 'Credential epoch lookup failed');
			assert.equal(error.cause, undefined);
			return true;
		});
	}
	assert.equal(counted.length, 2);
});

test('credentialEpoch refuses an invalid epoch', async () => {
	for (const epoch of [-1, 1.5, Infinity, Number.MAX_SAFE_INTEGER + 1, '0', { epoch: 0 }]) {
		assert.equal(await withEpochs(() => epoch).credentialEpoch(owner), null);
	}
});

test('credentialEpoch is available only on the dedicated RPC entrypoint', () => {
	assert.equal(typeof entry.default.prototype.credentialEpoch, 'undefined');
	assert.equal(typeof entry.Console.prototype.credentialEpoch, 'undefined');
	assert.equal(typeof entry.CostTelemetry.prototype.credentialEpoch, 'undefined');
	assert.equal(typeof CredentialEpoch.prototype.fetch, 'undefined');
});
