import js from '@eslint/js';
import globals from 'globals';
import { e2eFixtureLifecyclePlugin } from './tools/lint/e2e-fixture-lifecycle.mjs';
import { kofraPlugin } from './tools/lint/contracted-storage-units.mjs';

export default [
	{
		ignores: [
			'node_modules/',
			'generated/',
			'target/',
			'workers/kofra-api/build/',
			'workers/kofra-api/.wrangler/',
			'.github/scripts/'
		]
	},
	js.configs.recommended,
	{
		languageOptions: { ecmaVersion: 'latest', sourceType: 'module', globals: { ...globals.node } }
	},
	{
		files: ['workers/kofra-api/e2e/**/*.mjs'],
		plugins: { kofra: e2eFixtureLifecyclePlugin },
		rules: { 'kofra/e2e-fixture-lifecycle': 'error' }
	},
	{
		files: ['workers/kofra-api/cost-telemetry/**/*.mjs'],
		plugins: { kofra: kofraPlugin },
		rules: { 'kofra/contracted-storage-units': 'error' }
	},
	{
		files: [
			'workers/kofra-api/entry.mjs',
			'workers/kofra-api/request-log.mjs',
			'workers/kofra-api/e2e/caller.mjs'
		],
		languageOptions: { globals: { ...globals.serviceworker } }
	}
];
