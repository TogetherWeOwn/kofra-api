import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';
import { parse } from 'yaml';

for (const [file, requiredJob] of [
	['ci', 'ci-ok'],
	['gitleaks', 'gitleaks']
]) {
	const workflow = parse(
		readFileSync(new URL(`../.github/workflows/${file}.yml`, import.meta.url), 'utf8')
	);

	test(`${file} keeps its required check when a draft becomes ready`, () => {
		assert.deepEqual(workflow.on.pull_request.types, ['opened', 'synchronize', 'reopened']);
		assert.equal(workflow.jobs[requiredJob].name, requiredJob);
		assert.ok(Object.hasOwn(workflow.on, 'merge_group'));
		assert.deepEqual(workflow.on.push.branches, ['main']);
	});

	test(`${file} isolates concurrent events even on the same PR head`, () => {
		assert.equal(workflow.concurrency['cancel-in-progress'], false);
		assert.match(workflow.concurrency.group, /github\.workflow/);
		assert.match(workflow.concurrency.group, /github\.event\.pull_request\.number/);
		assert.match(workflow.concurrency.group, /github\.event\.pull_request\.head\.sha/);
		assert.match(workflow.concurrency.group, /github\.run_id/);
	});
}
