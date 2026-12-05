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
		assert.equal(
			workflow.concurrency.group,
			'${{ github.workflow }}-' +
				'${{ github.event.pull_request.number || github.event_name }}-' +
				'${{ github.event.pull_request.head.sha || github.sha }}-' +
				'${{ github.run_id }}'
		);
	});
}
