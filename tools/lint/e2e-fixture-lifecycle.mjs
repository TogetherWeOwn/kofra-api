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

function importedName(node) {
	if (node.type === 'Identifier') return node.name;
	if (node.type === 'Literal' && typeof node.value === 'string') return node.value;
	return null;
}

function findVariable(scope, name) {
	for (let current = scope; current; current = current.upper) {
		const variable = current.set.get(name);
		if (variable) return variable;
	}
	return null;
}

function destructuredPropertyKey(pattern, targetIdent) {
	if (!pattern || pattern.type !== 'ObjectPattern') return null;
	for (const prop of pattern.properties) {
		if (prop.type !== 'Property') continue;
		const key = prop.computed
			? prop.key.type === 'Literal' && typeof prop.key.value === 'string'
				? prop.key.value
				: null
			: importedName(prop.key);
		if (!key) continue;
		if (prop.value === targetIdent) return key;
		if (prop.value.type === 'AssignmentPattern' && prop.value.left === targetIdent) return key;
		if (prop.value.type === 'ObjectPattern') {
			const nested = destructuredPropertyKey(prop.value, targetIdent);
			if (nested) return nested;
		}
	}
	return null;
}

function resolveCalleeName(node, sourceCode, seen = new Set()) {
	if (!node) return null;
	if (node.type === 'MemberExpression') return memberPropertyName(node);
	if (node.type !== 'Identifier') return null;
	const variable = findVariable(sourceCode.getScope(node), node.name);
	if (!variable || variable.defs.length === 0) return node.name;
	if (seen.has(variable)) return null;
	seen.add(variable);
	const def = variable.defs[variable.defs.length - 1];
	if (def.type === 'ImportBinding') {
		if (def.node.type === 'ImportSpecifier') return importedName(def.node.imported);
		return node.name;
	}
	if (def.type === 'Variable' && def.node.type === 'VariableDeclarator') {
		if (def.node.id.type === 'Identifier' && def.node.init) {
			return resolveCalleeName(def.node.init, sourceCode, seen);
		}
		if (def.node.id.type === 'ObjectPattern') {
			return destructuredPropertyKey(def.node.id, def.name) ?? node.name;
		}
		return null;
	}
	return node.name;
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
						const name = resolveCalleeName(node.callee, sourceCode);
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
						if (resolveCalleeName(node.callee, sourceCode) !== 'Miniflare') return;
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
