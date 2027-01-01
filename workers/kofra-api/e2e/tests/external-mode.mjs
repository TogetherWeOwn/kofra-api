import { test } from 'node:test';
import assert from 'node:assert/strict';
import { execFile } from 'node:child_process';
import { readFileSync } from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { withTempDir } from '../lifecycle.mjs';

const suite = fileURLToPath(new URL('../run.mjs', import.meta.url));
const recorder = new URL('./external-fetch.mjs', import.meta.url).href;

// A workspace opened on a deployed copy opens a storage tenant that the clean-up never closes.
export function externalMode({ skip, worker, api, assertionKey, operatorToken, cleanupToken }) {
	test('an external run opens no workspace', { skip, timeout: 180_000 }, async (t) => {
		await withTempDir('kofra-external-mode-', async (dir) => {
			const log = path.join(dir, 'requests');
			const env = {
				...process.env,
				NODE_TEST_CONTEXT: undefined,
				KOFRA_E2E_URL: 'https://console.invalid',
				KOFRA_E2E_API: api,
				KOFRA_E2E_OPERATOR: undefined,
				KOFRA_E2E_OPERATOR_TOKEN: operatorToken,
				KOFRA_E2E_CLEANUP_TOKEN: cleanupToken,
				KOFRA_E2E_ASSERTION_KEY: assertionKey,
				RECORDED_LOCAL_WORKER: worker,
				RECORDED_REQUESTS: log
			};
			const { error, stdout } = await new Promise((resolve) =>
				execFile(
					process.execPath,
					['--import', recorder, suite],
					{ env, signal: t.signal, timeout: 170_000 },
					(error, stdout) => resolve({ error, stdout })
				)
			);
			const requests = readFileSync(log, 'utf8').trim().split('\n');
			assert.deepEqual(
				requests.filter((r) =>
					/^(POST \/account\/v1\/workspaces|(?!GET )\S+ (\/public)?\/v1\/\S+) 2/.test(r)
				),
				[],
				'nothing creates or changes a workspace'
			);
			assert.equal(error, null, stdout);
			for (const checked of [
				'GET /public/v1/account 401',
				'POST /public/operator/v1/invites 201',
				'POST /public/operator/v1/fixtures/erase 200',
				'POST /account/v1/signup 202',
				'POST /account/v1/totp/confirm 200',
				'POST /account/v1/login/recovery 200',
				'GET /account/v1/security-log 200',
				'POST /account/v1/logout 204',
				'POST /__test/cleanup 204'
			])
				assert.ok(requests.includes(checked), `still checked: ${checked}`);
		});
	});
}
