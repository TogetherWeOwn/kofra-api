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

function memberPropertyName(node) {
	if (node.type !== 'MemberExpression') return null;
	if (!node.computed && node.property.type === 'Identifier') return node.property.name;
	if (
		node.computed &&
		node.property.type === 'Literal' &&
		typeof node.property.value === 'string'
	) {
		return node.property.value;
	}
	return null;
}

function calleeName(node, aliases) {
	if (node.type === 'Identifier') return aliases.get(node.name) ?? node.name;
	return memberPropertyName(node);
}

function recordPatternAliases(pattern, aliases) {
	if (!pattern || pattern.type !== 'ObjectPattern') return;
	for (const prop of pattern.properties) {
		if (prop.type !== 'Property' || prop.computed) continue;
		const key =
			prop.key.type === 'Identifier'
				? prop.key.name
				: prop.key.type === 'Literal' && typeof prop.key.value === 'string'
					? prop.key.value
					: null;
		if (!key) continue;
		if (prop.value.type === 'Identifier' && prop.value.name !== key) {
			aliases.set(prop.value.name, key);
		} else if (
			prop.value.type === 'AssignmentPattern' &&
			prop.value.left.type === 'Identifier' &&
			prop.value.left.name !== key
		) {
			aliases.set(prop.value.left.name, key);
		}
	}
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
				const aliases = new Map();

				return {
					ImportDeclaration(node) {
						for (const spec of node.specifiers) {
							if (spec.type !== 'ImportSpecifier') continue;
							const imported =
								spec.imported.type === 'Identifier'
									? spec.imported.name
									: typeof spec.imported.value === 'string'
										? spec.imported.value
										: null;
							if (imported && spec.local.name !== imported) {
								aliases.set(spec.local.name, imported);
							}
						}
					},
					VariableDeclarator(node) {
						recordPatternAliases(node.id, aliases);
						if (node.id.type === 'Identifier' && node.init) {
							const target = calleeName(node.init, aliases);
							if (target && node.id.name !== target) {
								aliases.set(node.id.name, target);
							}
						}
					},
					CallExpression(node) {
						const name = calleeName(node.callee, aliases);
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
						if (calleeName(node.callee, aliases) !== 'Miniflare') return;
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
