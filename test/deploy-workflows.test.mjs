import assert from 'node:assert/strict';
import { readFileSync, readdirSync } from 'node:fs';
import { test } from 'node:test';
import { parse } from 'yaml';

const read = (name) =>
	parse(readFileSync(new URL(`../.github/workflows/${name}`, import.meta.url), 'utf8'));
const production = read('deploy-production.yml');
const preview = read('deploy-preview.yml');

test('production deploys every push to main, one at a time, with no gate in front of it', () => {
	assert.deepEqual(production.on.push.branches, ['main']);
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

const NOT_FROM_THE_RELEASE = {
	API_ORIGIN: 'private-fetch.mjs derives it from PUBLIC_API_HOST',
	KOFRA_CONSOLE_INGRESS: 'entry.mjs marks console requests with it',
	KOFRA_PRIVATE_FETCH: 'entry.mjs hands Rust this function',
	MAIL_CAPTURE_URL: 'local mail capture only',
	MAIL_FROM_NAME: 'defaults to Kofra',
	MAIL_REPLY_TO: 'mail has no reply address without it'
};

test('the release supplies every setting the Worker reads', () => {
	const NAME = '[A-Z][A-Z0-9]*(?:_[A-Z0-9]+)+';
	const names = (text, pattern) => new Set([...text.matchAll(pattern)].map(([, name]) => name));
	const source = (file) => readFileSync(new URL(`../${file}`, import.meta.url), 'utf8');
	const files = (dir, options) =>
		readdirSync(new URL(`../${dir}`, import.meta.url), options).map((file) => `${dir}/${file}`);

	const rust = files('workers/kofra-api/src', { recursive: true })
		.filter((file) => file.endsWith('.rs'))
		.map((file) => source(file).split('#[cfg(test)]')[0]);
	const js = [...files('workers/kofra-api'), ...files('workers/kofra-api/cost-telemetry')]
		.filter((file) => file.endsWith('.mjs'))
		.map(source);
	const read = [
		...names(rust.join('\n'), new RegExp(`(?<!rename_all = )"(${NAME})"`, 'g')),
		...names(js.join('\n'), new RegExp(`\\benv\\.(${NAME})\\b`, 'g'))
	];
	const release = ['deploy', 'billing', 'signup'].map((name) =>
		source(`tools/release/${name}.mjs`)
	);
	const supplied = names(release.join('\n'), new RegExp(`\\b(${NAME})\\b`, 'g'));
	const unsupplied = [...new Set(read)].filter((name) => !supplied.has(name));

	const missing = unsupplied.filter((name) => !(name in NOT_FROM_THE_RELEASE));
	assert.deepEqual(
		missing,
		[],
		`The Worker reads ${missing.join(', ')}, but no release supplies it. Pass it through tools/release/deploy.mjs and the deploy step of both deploy workflows, or give the reason in NOT_FROM_THE_RELEASE.`
	);
	const stale = Object.keys(NOT_FROM_THE_RELEASE).filter((name) => !unsupplied.includes(name));
	assert.deepEqual(stale, [], `Remove ${stale.join(', ')} from NOT_FROM_THE_RELEASE.`);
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
