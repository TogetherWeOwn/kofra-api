import js from '@eslint/js';
import globals from 'globals';

export default [
	{
		ignores: [
			'node_modules/',
			'generated/',
			'target/',
			'workers/kofra-api/build/',
			'workers/kofra-api/.wrangler/',
			// Rendered from the repository blueprint (the t3code standard).
			'.github/scripts/'
		]
	},
	js.configs.recommended,
	{
		languageOptions: { ecmaVersion: 'latest', sourceType: 'module', globals: { ...globals.node } }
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
