import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';
import { parse } from 'yaml';

function readWorkflow(name) {
	return parse(readFileSync(new URL(`../.github/workflows/${name}.yml`, import.meta.url), 'utf8'));
}

const ci = readWorkflow('ci');
const gitleaks = readWorkflow('gitleaks');

test('ci publishes both required PR checks without restarting when a draft becomes ready', () => {
	assert.deepEqual(ci.on.pull_request.types, ['opened', 'synchronize', 'reopened']);
	assert.equal(ci.jobs['ci-ok'].name, 'ci-ok');
	assert.equal(ci.jobs.gitleaks.if, "github.event_name == 'pull_request'");
	assert.equal(
		ci.jobs.gitleaks.name,
		"${{ github.event_name == 'pull_request' && 'gitleaks' || 'gitleaks (PR only)' }}"
	);
});

test('ci supersedes runs within a PR and preserves each non-PR run', () => {
	assert.equal(
		ci.concurrency.group,
		'${{ github.workflow }}-${{ github.event.pull_request.number || github.run_id }}'
	);
	assert.equal(ci.concurrency['cancel-in-progress'], "${{ github.event_name == 'pull_request' }}");
});

test('main and merge queue keep separate ci and gitleaks runs', () => {
	for (const workflow of [ci, gitleaks]) {
		assert.ok(Object.hasOwn(workflow.on, 'merge_group'));
		assert.deepEqual(workflow.on.push.branches, ['main']);
	}
	assert.equal(gitleaks.on.pull_request, undefined);
	assert.equal(gitleaks.jobs.gitleaks.name, 'gitleaks');
	assert.equal(gitleaks.concurrency.group, '${{ github.workflow }}-${{ github.run_id }}');
	assert.equal(gitleaks.concurrency['cancel-in-progress'], false);
});
