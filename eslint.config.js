import js from '@eslint/js';
import globals from 'globals';
import { e2eFixtureLifecyclePlugin } from './tools/lint/e2e-fixture-lifecycle.mjs';
import { kofraPlugin } from './tools/lint/contracted-storage-units.mjs';

const analyticsBridgeMessage =
	'Cost analytics requests cross the Worker Loader bridge where AbortSignal throws DataCloneError. Send requests through sendAnalytics in analytics.mjs; workers/kofra-api/private-fetch.mjs owns the 15s timeout.';

const signalSyntax = [
	{
		selector: "Identifier[name='AbortSignal'], Identifier[name='AbortController']",
		message: analyticsBridgeMessage
	},
	{
		selector: "Property[key.name='signal'], Property[key.value='signal']",
		message: analyticsBridgeMessage
	}
];

const analyticsBridgeSyntax = [
	...signalSyntax,
	{
		selector:
			"CallExpression[callee.name='fetch'], CallExpression[callee.property.name='fetch'], CallExpression[callee.property.value='fetch']",
		message:
			'Send cost analytics requests through sendAnalytics in analytics.mjs instead of calling fetch directly.'
	}
];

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
	},
	{
		files: ['workers/kofra-api/entry.mjs'],
		rules: { 'no-restricted-syntax': ['error', ...signalSyntax] }
	},
	{
		files: ['workers/kofra-api/cost-telemetry/runtime.mjs'],
		rules: {
			'no-restricted-syntax': [
				'error',
				...analyticsBridgeSyntax,
				{
					selector:
						"CallExpression[callee.name='fetcher']:not(VariableDeclarator[id.name='answered'] CallExpression)",
					message:
						'Only the checked analytics callback may forward requests to the Worker Loader bridge.'
				}
			]
		}
	},
	{
		files: ['workers/kofra-api/cost-telemetry/analytics.mjs'],
		rules: {
			'no-restricted-syntax': [
				'error',
				...analyticsBridgeSyntax,
				{
					selector:
						"CallExpression[callee.name='fetcher']:not(FunctionDeclaration[id.name='sendAnalytics'] CallExpression)",
					message:
						'Send cost analytics requests through sendAnalytics in analytics.mjs so every interface shares one bridge-safe request builder.'
				}
			]
		}
	}
];
