import js from '@eslint/js';
import globals from 'globals';

const analyticsBridgeMessage =
	'Cost analytics requests cross the Worker Loader bridge where AbortSignal throws DataCloneError. Send requests through sendAnalytics in analytics.mjs; workers/kofra-api/private-fetch.mjs owns the 15s timeout.';

const analyticsBridgeSyntax = [
	{
		selector: "Identifier[name='AbortSignal'], Identifier[name='AbortController']",
		message: analyticsBridgeMessage
	},
	{
		selector: "Property[key.name='signal'], Property[key.value='signal']",
		message: analyticsBridgeMessage
	},
	{
		selector: "CallExpression[callee.name='fetch'], CallExpression[callee.property.name='fetch']",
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
		files: [
			'workers/kofra-api/entry.mjs',
			'workers/kofra-api/request-log.mjs',
			'workers/kofra-api/e2e/caller.mjs'
		],
		languageOptions: { globals: { ...globals.serviceworker } }
	},
	{
		files: ['workers/kofra-api/cost-telemetry/runtime.mjs'],
		rules: {
			'no-restricted-syntax': ['error', ...analyticsBridgeSyntax]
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
