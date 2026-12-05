import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { test } from 'node:test';
import { parse } from 'yaml';

const workflow = parse(
	readFileSync(new URL('../.github/workflows/release.yml', import.meta.url), 'utf8')
);
const source = workflow.jobs.prepare.steps.find((step) => step.id === 'source').run;
const download = workflow.jobs.deploy.steps.find((step) => step.env?.ARTIFACT_DIGEST).run;
const staged = 'a'.repeat(40);
const digest = 'b'.repeat(64);
const dispatch = 'c'.repeat(40);
const consoleCommit = 'd'.repeat(40);

function fakeGitHub(t) {
	const dir = mkdtempSync(join(tmpdir(), 'kofra-release-test-'));
	t.after(() => rmSync(dir, { recursive: true }));
	writeFileSync(
		join(dir, 'gh'),
		`#!/usr/bin/env bash
set -euo pipefail
case "$2" in
  */runs/12) cat run.json ;;
  */runs/12/attempts/2/jobs) cat jobs.json ;;
  */runs/12/artifacts?name=console-api-bundle) cat artifacts.json ;;
  */artifacts/34/zip) cat bundle.zip ;;
  repos/example/api/actions/*head_sha=${dispatch}*) cat api-checks.json ;;
  repos/TogetherWeOwn/kofra-web/actions/*head_sha=${consoleCommit}*) cat console-checks.json ;;
  *) exit 1 ;;
esac
`,
		{ mode: 0o700 }
	);
	writeFileSync(
		join(dir, 'git'),
		`#!/usr/bin/env bash
set -euo pipefail
[[ "$*" == '-C console-source rev-parse HEAD' ]]
echo '${consoleCommit}'
`,
		{ mode: 0o700 }
	);
	for (const [file, sha] of [
		['api-checks.json', dispatch],
		['console-checks.json', consoleCommit]
	]) {
		writeFileSync(
			join(dir, file),
			JSON.stringify({
				workflow_runs: [
					{ head_sha: sha, conclusion: 'success', path: 'dynamic/github-code-scanning/codeql' }
				]
			})
		);
	}
	const run = {
		event: 'workflow_dispatch',
		head_branch: 'main',
		head_sha: staged,
		path: '.github/workflows/release.yml',
		repository: { id: 56 },
		head_repository: { id: 56 },
		conclusion: 'success',
		run_attempt: 2
	};
	const job = {
		name: 'Deploy staging',
		conclusion: 'success',
		started_at: '2026-01-01T00:02:00Z'
	};
	const artifact = {
		id: 34,
		name: 'console-api-bundle',
		expired: false,
		created_at: '2026-01-01T00:01:00Z',
		digest: `sha256:${digest}`,
		workflow_run: { id: 12, head_sha: staged }
	};
	const artifacts = [artifact];
	return {
		dir,
		run,
		job,
		artifact,
		artifacts,
		execute(script, settings = {}) {
			writeFileSync(join(dir, 'run.json'), JSON.stringify(run));
			writeFileSync(join(dir, 'jobs.json'), JSON.stringify({ jobs: [job] }));
			writeFileSync(join(dir, 'artifacts.json'), JSON.stringify({ artifacts }));
			writeFileSync(join(dir, 'outputs'), '');
			return spawnSync('bash', ['-c', script], {
				cwd: dir,
				encoding: 'utf8',
				env: {
					PATH: `${dir}:${process.env.PATH}`,
					RUNNER_TEMP: dir,
					GITHUB_OUTPUT: join(dir, 'outputs'),
					GITHUB_REPOSITORY: 'example/api',
					GITHUB_REPOSITORY_ID: '56',
					GITHUB_SHA: dispatch,
					TARGET: 'production',
					STAGING_RUN: '12',
					STAGING_SHA: staged,
					STAGING_DIGEST: `sha256:${digest}`,
					PREPAID_CATALOG_ACTION: 'none',
					TELEMETRY_SCHEMA: 'false',
					SIGNUP_LEGAL_SCHEMA: 'false',
					AUDIT_RETENTION_SCHEMA: 'false',
					BILLING_SCHEMA: 'false',
					...settings
				}
			});
		}
	};
}

test('staging verifies the console commit already checked out from trusted main', (t) => {
	const gh = fakeGitHub(t);
	const steps = workflow.jobs.prepare.steps;
	const checkout = steps.find((step) => step.with?.repository === 'TogetherWeOwn/kofra-web');
	assert.equal(checkout.with.ref, 'refs/heads/main');
	assert.ok(steps.indexOf(checkout) < steps.findIndex((step) => step.id === 'source'));
	const result = gh.execute(source, {
		TARGET: 'staging',
		STAGING_RUN: '',
		STAGING_SHA: '',
		STAGING_DIGEST: ''
	});
	assert.equal(result.status, 0, result.stderr);
	assert.match(result.stdout, new RegExp(`Staging API ${dispatch} with console ${consoleCommit}`));
	assert.equal(readFileSync(join(gh.dir, 'outputs'), 'utf8'), `api_commit=${dispatch}\n`);
});

test('production pins deployment inputs to a successful staging commit after main advances', (t) => {
	const gh = fakeGitHub(t);
	const result = gh.execute(source);
	assert.equal(result.status, 0, result.stderr);
	assert.equal(
		readFileSync(join(gh.dir, 'outputs'), 'utf8'),
		`api_commit=${staged}\nartifact_id=34\nartifact_digest=${digest}\n`
	);
	assert.equal(workflow.jobs.deploy.steps[0].with.ref, '${{ needs.prepare.outputs.api_commit }}');
	assert.equal(workflow.jobs.deploy.environment.name, '${{ inputs.target }}');
});

test('production rejects mismatched provenance, missing staging smoke, and replaced artifacts', async (t) => {
	for (const [label, change] of [
		['wrong commit', (gh) => (gh.run.head_sha = 'd'.repeat(40))],
		['outside main', (gh) => (gh.run.head_branch = 'topic')],
		['outside the repository', (gh) => (gh.run.head_repository.id = 99)],
		['no successful staging deployment', (gh) => (gh.job.name = 'Deploy production')],
		['wrong digest', (gh) => (gh.artifact.digest = `sha256:${'d'.repeat(64)}`)],
		[
			'multiple builds for the same staging run',
			(gh) => {
				gh.artifacts.push({ ...gh.artifact, id: 35, digest: `sha256:${'d'.repeat(64)}` });
			}
		],
		['expired archive', (gh) => (gh.artifact.expired = true)],
		[
			'uploaded after the staging deployment began',
			(gh) => {
				gh.artifact.created_at = '2026-01-01T00:03:00Z';
			}
		]
	]) {
		await t.test(label, (t) => {
			const gh = fakeGitHub(t);
			change(gh);
			assert.notEqual(gh.execute(source).status, 0);
			assert.equal(readFileSync(join(gh.dir, 'outputs'), 'utf8'), '');
		});
	}
});

test('archive verification rejects changed bytes before extraction', (t) => {
	const gh = fakeGitHub(t);
	writeFileSync(join(gh.dir, 'worker.mjs'), 'export default {};\n');
	const zip = spawnSync('zip', ['-q', 'bundle.zip', 'worker.mjs'], { cwd: gh.dir });
	assert.equal(zip.status, 0, String(zip.stderr));
	const expected = createHash('sha256')
		.update(readFileSync(join(gh.dir, 'bundle.zip')))
		.digest('hex');
	const settings = { ARTIFACT_ID: '34', ARTIFACT_DIGEST: expected };
	assert.notEqual(gh.execute(download, { ...settings, ARTIFACT_DIGEST: digest }).status, 0);
	assert.throws(() => readFileSync(join(gh.dir, 'release-bundle', 'worker.mjs')), {
		code: 'ENOENT'
	});
	const result = gh.execute(download, settings);
	assert.equal(result.status, 0, result.stderr);
	assert.equal(
		readFileSync(join(gh.dir, 'release-bundle', 'worker.mjs'), 'utf8'),
		'export default {};\n'
	);
});
