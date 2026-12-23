#!/usr/bin/env node
// Breaks a copy of the billing code in one way at a time and expects the check to fail.
import { execFileSync, spawnSync } from 'node:child_process';
import { cpSync, existsSync, mkdirSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';

const SOURCE = 'workers/kofra-api/src/billing/usage.rs';
const BREAKS = [
	{
		name: 'a missing day is accepted',
		from: 'if days.len() != expected {',
		to: 'if days.len() > expected {',
		says: 'counts 0 times, not 1'
	},
	{
		name: 'a day that is not final is accepted',
		from: 'if row.status != UsageDayStatus::Final\n                || days',
		to: 'if days',
		says: 'is not final but is in the total'
	},
	{
		name: 'a repeated day is accepted',
		from: '.is_some()\n            {\n                return None;',
		to: '.is_some_and(|_| false)\n            {\n                return None;',
		says: 'is there twice'
	},
	{
		name: 'two unmeasured fields are billed, and can cancel out',
		from: 'u128::try_from(row.downloaded_bytes).ok()?,',
		to: 'u128::try_from(row.downloaded_bytes + row.peak_stored_bytes - row.uploaded_bytes).ok()?,',
		says: 'a field that nobody measured is in the total'
	},
	{
		name: 'a missing storage sample is accepted',
		from: 'if rows.len() != days {',
		to: 'if rows.len() > days {',
		says: 'days, samples'
	}
];

const root = join(dirname(fileURLToPath(import.meta.url)), '..', '..', '..');
const work = join(root, 'target', 'verify-usage-totals');
const tree = join(work, 'tree');

function check(source) {
	writeFileSync(join(tree, SOURCE), source);
	const args = ['test', '--locked', '-p', 'kofra-api-worker', '--lib', 'billing::usage::tests::totals'];
	const run = spawnSync('cargo', args, {
		cwd: tree,
		encoding: 'utf8',
		maxBuffer: 1 << 28,
		env: { ...process.env, CARGO_TARGET_DIR: join(work, 'build') }
	});
	return { passed: run.status === 0, text: `${run.stdout}\n${run.stderr}` };
}

rmSync(tree, { recursive: true, force: true });
const dirs = ['Cargo.toml', 'Cargo.lock', 'rust-toolchain.toml', 'crates', 'workers', 'xtask', 'generated'];
const files = execFileSync('git', ['ls-files', '-z', '-co', '--exclude-standard', '--', ...dirs], {
	cwd: root,
	encoding: 'utf8'
});
for (const file of files.split('\0').filter((file) => file && existsSync(join(root, file)))) {
	mkdirSync(dirname(join(tree, file)), { recursive: true });
	cpSync(join(root, file), join(tree, file));
}

const source = readFileSync(join(tree, SOURCE), 'utf8');
const real = check(source);
if (!real.passed) {
	console.log(`BROKEN  the code as it is\n${real.text}`);
	process.exit(1);
}
console.log('ok      the code as it is');

let failed = false;
for (const { name, from, to, says } of BREAKS) {
	const found = source.split(from).length === 2;
	const run = found ? check(source.replace(from, to)) : null;
	const caught = run !== null && !run.passed && run.text.includes(says);
	console.log(`${caught ? 'caught ' : found ? 'MISSED ' : 'GONE   '} ${name}`);
	if (caught) console.log(`        ${run.text.split('\n').find((line) => line.includes(says)).trim()}`);
	else if (found) console.log(run.text);
	failed ||= !caught;
}
process.exit(failed ? 2 : 0);
