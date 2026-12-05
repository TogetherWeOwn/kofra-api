#!/usr/bin/env node
// Every actions/setup-go step names the exact Go release that sdk/go/go.mod
// declares. A runner that resolves only `go-version` (not `go-version-file`)
// otherwise gets an empty version and fails the sdk job before any Go runs.
//
// Usage: node tools/ci/go-pins.mjs   (exits 1 and lists each bad step)
import { readdirSync, readFileSync, realpathSync } from 'node:fs';
import { join } from 'node:path';
import { fileURLToPath } from 'node:url';
import YAML from 'yaml';

const EXACT = /^\d+\.\d+\.\d+$/;

/** The `go` directive of a go.mod, such as `1.26.11`. */
export function goDirective(goMod) {
	const match = /^go\s+(\S+)\s*(?:\/\/.*)?$/m.exec(goMod);
	if (!match) throw new Error('sdk/go/go.mod has no go directive');
	return match[1];
}

/** Steps of every job in a workflow and of a composite action. */
function steps(document) {
	const jobs = Object.values(document?.jobs ?? {});
	return [...jobs.flatMap((job) => job?.steps ?? []), ...(document?.runs?.steps ?? [])];
}

/**
 * Problems with the setup-go steps in `files` (path -> YAML text), checked
 * against the go.mod text. An empty list means every step is pinned.
 */
export function setupGoProblems(files, goMod) {
	const want = goDirective(goMod);
	const problems = [];
	for (const [path, text] of Object.entries(files)) {
		for (const step of steps(YAML.parse(text))) {
			if (typeof step?.uses !== 'string' || !step.uses.startsWith('actions/setup-go@')) continue;
			const name = `${path}: setup-go step${step.name ? ` "${step.name}"` : ''}`;
			const inputs = step.with ?? {};
			const version = inputs['go-version'] == null ? '' : String(inputs['go-version']);
			if (inputs['go-version-file'] != null) {
				problems.push(`${name} uses go-version-file; set go-version: '${want}' instead`);
			}
			if (!EXACT.test(version)) {
				problems.push(`${name} needs an exact go-version (X.Y.Z), got '${version}'`);
			} else if (version !== want) {
				problems.push(`${name} pins go-version '${version}' but sdk/go/go.mod says go ${want}`);
			}
		}
	}
	return problems;
}

function yamlFiles(root, dir, pick) {
	let entries;
	try {
		entries = readdirSync(join(root, dir), { recursive: true });
	} catch (error) {
		if (error.code === 'ENOENT') return [];
		throw error;
	}
	return entries.filter(pick).map((name) => join(dir, name));
}

/** Problems in the checked-out tree at `root`. */
export function checkTree(root) {
	const paths = [
		...yamlFiles(root, '.github/workflows', (name) => /\.ya?ml$/.test(name)),
		...yamlFiles(root, '.github/actions', (name) => /(^|\/)action\.ya?ml$/.test(name))
	];
	const files = Object.fromEntries(
		paths.map((path) => [path, readFileSync(join(root, path), 'utf8')])
	);
	return setupGoProblems(files, readFileSync(join(root, 'sdk/go/go.mod'), 'utf8'));
}

if (process.argv[1] && realpathSync(process.argv[1]) === fileURLToPath(import.meta.url)) {
	const problems = checkTree(join(fileURLToPath(new URL('.', import.meta.url)), '../..'));
	for (const problem of problems) console.error(problem);
	process.exit(problems.length ? 1 : 0);
}
