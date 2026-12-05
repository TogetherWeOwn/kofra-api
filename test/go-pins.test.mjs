import { test } from 'node:test';
import assert from 'node:assert/strict';
import { fileURLToPath } from 'node:url';
import { checkTree, setupGoProblems } from '../tools/ci/go-pins.mjs';

const GO_MOD = 'module example.test/sdk\n\ngo 1.26.11\n';
const workflow = (inputs) =>
	[
		'jobs:',
		'  sdk:',
		'    runs-on: ubuntu-latest',
		'    steps:',
		'      - uses: actions/checkout@v7',
		'      - uses: actions/setup-go@0000000000000000000000000000000000000000 # v7',
		...(inputs.length ? ['        with:', ...inputs.map((line) => `          ${line}`)] : [])
	].join('\n');
const check = (...inputs) => setupGoProblems({ 'ci.yml': workflow(inputs) }, GO_MOD);

test('an empty go-version fails, as the runner did', () => {
	assert.match(check("go-version: ''").join('\n'), /needs an exact go-version \(X\.Y\.Z\), got ''/);
	assert.match(check().join('\n'), /got ''/);
});

test('go-version-file alone leaves go-version empty', () => {
	const problems = check('go-version-file: sdk/go/go.mod', 'cache-dependency-path: sdk/go/go.sum');
	assert.equal(problems.length, 2);
	assert.match(problems[0], /uses go-version-file/);
	assert.match(problems[1], /got ''/);
});

test('an expression, a minor-only or a range version is not exact', () => {
	for (const version of ['${{ matrix.go }}', "'1.26'", "'1.26.x'", 'stable', "'>=1.26.11'"]) {
		assert.equal(check(`go-version: ${version}`).length, 1, version);
	}
});

test('the pinned version must match go.mod', () => {
	assert.match(
		check("go-version: '1.26.10'").join('\n'),
		/pins go-version '1\.26\.10' but .*go 1\.26\.11/
	);
	assert.deepEqual(check("go-version: '1.26.11'", 'cache-dependency-path: sdk/go/go.sum'), []);
});

test('the checked-in workflows pin the go.mod release', () => {
	assert.deepEqual(checkTree(fileURLToPath(new URL('..', import.meta.url))), []);
});

test('a go directive may carry a trailing comment', () => {
	const goMod = 'module example.test/sdk\n\ngo 1.26.11 // pinned\n';
	assert.deepEqual(setupGoProblems({ 'ci.yml': workflow(["go-version: '1.26.11'"]) }, goMod), []);
});

test('composite actions and anchored steps are checked too', () => {
	const action = [
		'runs:',
		'  using: composite',
		'  steps:',
		'    - uses: actions/setup-go@0000000000000000000000000000000000000000',
		'      with:',
		'        go-version-file: sdk/go/go.mod'
	].join('\n');
	const anchored = [
		'x-go: &go',
		'  uses: actions/setup-go@0000000000000000000000000000000000000000',
		"  with: { go-version: '' }",
		'jobs:',
		'  a:',
		'    steps:',
		'      - *go'
	].join('\n');
	const problems = setupGoProblems({ 'action.yml': action, 'anchor.yml': anchored }, GO_MOD);
	assert.ok(problems.some((p) => p.startsWith('action.yml') && /got ''/.test(p)));
	assert.ok(problems.some((p) => p.startsWith('anchor.yml') && /got ''/.test(p)));
});
