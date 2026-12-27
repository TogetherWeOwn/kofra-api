import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';
import { parse } from 'yaml';

const read = (name) =>
	parse(readFileSync(new URL(`../.github/workflows/${name}`, import.meta.url), 'utf8'));
const production = read('deploy-production.yml');
const preview = read('deploy-preview.yml');

test('production deploys every push to main that changes more than tests, one at a time, with no gate in front of it', () => {
	assert.deepEqual(production.on.push, {
		branches: ['main'],
		'paths-ignore': [
			'crates/*/tests/**',
			'.github/workflows/deploy-production.yml',
			'docs/operations/03_release.md',
			'docs/operations/04_console_api_deploy.md',
			'test/deploy-workflows.test.mjs'
		]
	});
	assert.ok('workflow_dispatch' in production.on);
	assert.equal(production.on.workflow_run, undefined);
	assert.equal(production.on.schedule, undefined);
	assert.equal(production.concurrency['cancel-in-progress'], false);
	const job = production.jobs.deploy_production;
	assert.match(job.if, /github\.ref == 'refs\/heads\/main'/);
	assert.equal(job.environment.name, 'production');
	assert.equal(job['timeout-minutes'], 15);
	assert.equal(job.needs, 'build');
	assert.match(JSON.stringify(job.steps.at(-1)), /deploy \/ production/);
});

test('production and preview deploy with the same settings', () => {
	const names = (workflow, jobName) =>
		[
			...JSON.stringify(workflow.jobs[jobName]).matchAll(
				/\$\{\{ ((?:secrets|vars)\.[A-Z0-9_]+) \}\}/g
			)
		]
			.map(([, name]) => name)
			.filter((name) => !/PREPAID_CATALOG_(?:WRITE|READ)_KEY/.test(name))
			.sort();
	assert.deepEqual(
		[...new Set(names(preview, 'deploy_preview'))],
		[...new Set(names(production, 'deploy_production'))]
	);
});

test('a preview needs the label, a same-repository PR and the staging environment', () => {
	assert.deepEqual(preview.on.pull_request.types, ['labeled', 'synchronize', 'reopened']);
	assert.match(preview.jobs.confirm.if, /head\.repo\.full_name == github\.repository/);
	assert.match(preview.jobs.confirm.if, /'preview'/);
	assert.equal(preview.jobs.deploy_preview.environment.name, 'staging');
	assert.equal(preview.jobs.deploy_preview.concurrency['cancel-in-progress'], false);
});

test('every workflow builds the Worker through build.sh, which runs only pinned tools', () => {
	for (const name of ['ci.yml', 'build-bundle.yml']) {
		const text = readFileSync(new URL(`../.github/workflows/${name}`, import.meta.url), 'utf8');
		assert.match(text, /^\s*(?:run: |)(?:\.\/|workers\/kofra-api\/)build\.sh$/m, name);
		for (const line of text.split('\n').filter((line) => /worker-build/.test(line)))
			assert.match(line, /cargo install --locked worker-build@/, `${name}: ${line.trim()}`);
	}
	const build = readFileSync(new URL('../workers/kofra-api/build.sh', import.meta.url), 'utf8');
	assert.match(
		build,
		/^WASM_BINDGEN_BIN="\$bin" ESBUILD_BIN="\$esbuild" worker-build --release --no-opt$/m
	);
	assert.match(build, /\.\.\/\.\.\/Cargo\.lock/);
	assert.match(build, /\[ "\$have" != "\$want" \]/);
});
