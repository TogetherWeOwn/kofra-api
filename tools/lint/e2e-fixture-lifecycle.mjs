import path from 'node:path';

const LIFECYCLE_OWNER = path.normalize('workers/kofra-api/e2e/lifecycle.mjs');
const BILLING_WORKER_OWNER = path.normalize('workers/kofra-api/e2e/tests/checkout-guard.mjs');
const CREATE_TRIGGER = /\bCREATE\s+TRIGGER\b/i;
const DEV_VARS_PATH = /(?:^|[/\\])\.dev\.vars$/;

function normalizedFilename(context) {
	return path.normalize(context.filename ?? '');
}

function insideFunctionNamed(ancestors, name) {
	return ancestors.some(
		(node) =>
			(node.type === 'FunctionDeclaration' || node.type === 'FunctionExpression') &&
			node.id?.name === name
	);
}

function calleeName(node) {
	if (node.type === 'Identifier') return node.name;
	if (node.type === 'MemberExpression' && !node.computed && node.property.type === 'Identifier') {
		return node.property.name;
	}
	return null;
}

function stringLiteralValue(node) {
	if (node.type === 'Literal' && typeof node.value === 'string') return node.value;
	if (node.type === 'TemplateLiteral') {
		return node.quasis.map((q) => q.value.cooked ?? q.value.raw).join(' ');
	}
	return null;
}

export const e2eFixtureLifecyclePlugin = {
	rules: {
		'e2e-fixture-lifecycle': {
			meta: {
				type: 'problem',
				docs: {
					description:
						'Require local e2e fixture resources to go through workers/kofra-api/e2e/lifecycle.mjs and withBillingWorker.'
				},
				schema: [],
				messages: {
					tempDir:
						'Use withTempDir or withTempDirSync from workers/kofra-api/e2e/lifecycle.mjs instead of raw {{name}}.',
					spawn:
						'Use createLocalWorkerLifecycle or withLocalWorker from workers/kofra-api/e2e/lifecycle.mjs instead of raw spawn.',
					miniflare:
						'Use withBillingWorker from workers/kofra-api/e2e/tests/checkout-guard.mjs instead of raw new Miniflare.',
					legacyBillingWorker:
						'Use withBillingWorker from workers/kofra-api/e2e/tests/checkout-guard.mjs instead of startBillingWorker.',
					trigger:
						'Use withTrigger or scope.trigger from workers/kofra-api/e2e/lifecycle.mjs instead of raw CREATE TRIGGER SQL.',
					devVars:
						'Use createLocalWorkerLifecycle or withLocalWorker from workers/kofra-api/e2e/lifecycle.mjs instead of writing .dev.vars directly.'
				}
			},
			create(context) {
				const filename = normalizedFilename(context);
				if (filename.endsWith(LIFECYCLE_OWNER)) return {};
				const isBillingOwner = filename.endsWith(BILLING_WORKER_OWNER);
				const sourceCode = context.sourceCode;

				return {
					CallExpression(node) {
						const name = calleeName(node.callee);
						if (name === 'mkdtempSync' || name === 'mkdtemp') {
							context.report({ node, messageId: 'tempDir', data: { name } });
							return;
						}
						if (name === 'spawn') {
							context.report({ node, messageId: 'spawn' });
							return;
						}
						if (name === 'startBillingWorker') {
							context.report({ node, messageId: 'legacyBillingWorker' });
						}
					},
					NewExpression(node) {
						if (calleeName(node.callee) !== 'Miniflare') return;
						if (
							isBillingOwner &&
							insideFunctionNamed(sourceCode.getAncestors(node), 'withBillingWorker')
						) {
							return;
						}
						context.report({ node, messageId: 'miniflare' });
					},
					Literal(node) {
						if (typeof node.value !== 'string') return;
						if (CREATE_TRIGGER.test(node.value)) {
							context.report({ node, messageId: 'trigger' });
						} else if (DEV_VARS_PATH.test(node.value)) {
							context.report({ node, messageId: 'devVars' });
						}
					},
					TemplateLiteral(node) {
						const text = stringLiteralValue(node);
						if (text === null) return;
						if (CREATE_TRIGGER.test(text)) {
							context.report({ node, messageId: 'trigger' });
						} else if (DEV_VARS_PATH.test(text)) {
							context.report({ node, messageId: 'devVars' });
						}
					}
				};
			}
		}
	}
};
