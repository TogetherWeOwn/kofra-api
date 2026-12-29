import path from 'node:path';

const LIFECYCLE_OWNER = path.normalize('workers/kofra-api/e2e/lifecycle.mjs');
const BILLING_WORKER_OWNER = path.normalize('workers/kofra-api/e2e/tests/checkout-guard.mjs');
const CREATE_TRIGGER = /\bCREATE\s+(?:TEMP(?:ORARY)?\s+)?TRIGGER\b/i;
const DEV_VARS_PATH = /(?:^|[/\\\n])\.dev\.vars$/;
const READ_ONLY_FS_CALLS = new Set([
	'existsSync',
	'statSync',
	'lstatSync',
	'accessSync',
	'readFileSync',
	'stat',
	'lstat',
	'access',
	'readFile'
]);
const PATH_BUILDERS = new Set(['join', 'resolve']);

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

function propertyKeyName(prop) {
	if (!prop || prop.type !== 'Property') return null;
	if (prop.computed) {
		return prop.key.type === 'Literal' && typeof prop.key.value === 'string'
			? prop.key.value
			: null;
	}
	return importedName(prop.key);
}

function findVariable(scope, name) {
	for (let current = scope; current; current = current.upper) {
		const variable = current.set.get(name);
		if (variable) return variable;
	}
	return null;
}

function defaultInitializerForIdent(ident) {
	if (ident?.parent?.type === 'AssignmentPattern' && ident.parent.left === ident) {
		return ident.parent.right;
	}
	return null;
}

function destructuredPropertyKeyForIdent(ident) {
	let target = ident;
	while (target?.parent) {
		const parent = target.parent;
		if (parent.type === 'AssignmentPattern' && parent.left === target) {
			target = parent;
			continue;
		}
		if (parent.type === 'Property' && parent.value === target) {
			return propertyKeyName(parent);
		}
		break;
	}
	return null;
}

function arrayPatternValueForIdent(ident) {
	let target = ident;
	while (target?.parent?.type === 'AssignmentPattern' && target.parent.left === target) {
		target = target.parent;
	}
	const parent = target?.parent;
	if (!parent || parent.type !== 'ArrayPattern') return null;
	const index = parent.elements.indexOf(target);
	if (index < 0) return null;
	const container = parent.parent;
	if (
		container?.type === 'VariableDeclarator' &&
		container.id === parent &&
		container.init?.type === 'ArrayExpression'
	) {
		return container.init.elements[index] ?? null;
	}
	if (
		container?.type === 'AssignmentExpression' &&
		container.left === parent &&
		container.right?.type === 'ArrayExpression'
	) {
		return container.right.elements[index] ?? null;
	}
	return null;
}

function resolveCalleeNames(node, sourceCode, seen = new Set()) {
	const names = new Set();
	if (!node) return names;
	if (node.type === 'MemberExpression') {
		const prop = memberPropertyName(node);
		if (prop) names.add(prop);
		return names;
	}
	if (node.type === 'ChainExpression') {
		return resolveCalleeNames(node.expression, sourceCode, seen);
	}
	if (node.type === 'LogicalExpression') {
		for (const n of resolveCalleeNames(node.left, sourceCode, seen)) names.add(n);
		for (const n of resolveCalleeNames(node.right, sourceCode, seen)) names.add(n);
		return names;
	}
	if (node.type === 'ConditionalExpression') {
		for (const n of resolveCalleeNames(node.consequent, sourceCode, seen)) names.add(n);
		for (const n of resolveCalleeNames(node.alternate, sourceCode, seen)) names.add(n);
		return names;
	}
	if (node.type === 'SequenceExpression') {
		return resolveCalleeNames(node.expressions.at(-1), sourceCode, seen);
	}
	if (node.type === 'AssignmentExpression') {
		return resolveCalleeNames(node.right, sourceCode, seen);
	}
	if (node.type !== 'Identifier') return names;

	const variable = findVariable(sourceCode.getScope(node), node.name);
	if (!variable || variable.defs.length === 0) {
		names.add(node.name);
		return names;
	}
	if (seen.has(variable)) return names;
	seen.add(variable);
	try {
		for (const def of variable.defs) {
			if (def.type === 'ImportBinding') {
				if (def.node.type === 'ImportSpecifier') {
					const orig = importedName(def.node.imported);
					if (orig) names.add(orig);
				} else {
					names.add(node.name);
				}
			} else if (def.type === 'Variable' && def.node.type === 'VariableDeclarator') {
				if (def.node.id.type === 'Identifier' && def.node.init) {
					for (const n of resolveCalleeNames(def.node.init, sourceCode, seen)) names.add(n);
				} else {
					const key = destructuredPropertyKeyForIdent(def.name);
					if (key) {
						names.add(key);
					} else {
						const arrVal = arrayPatternValueForIdent(def.name);
						if (arrVal) {
							for (const n of resolveCalleeNames(arrVal, sourceCode, seen)) names.add(n);
						}
					}
					const defaultInit = defaultInitializerForIdent(def.name);
					if (defaultInit) {
						for (const n of resolveCalleeNames(defaultInit, sourceCode, seen)) names.add(n);
					}
				}
			} else {
				const key = destructuredPropertyKeyForIdent(def.name);
				if (key) names.add(key);
				names.add(node.name);
				const defaultInit = defaultInitializerForIdent(def.name);
				if (defaultInit) {
					for (const n of resolveCalleeNames(defaultInit, sourceCode, seen)) names.add(n);
				}
			}
		}

		for (const ref of variable.references) {
			if (!ref.isWrite()) continue;
			const defaultInit = defaultInitializerForIdent(ref.identifier);
			if (defaultInit) {
				for (const n of resolveCalleeNames(defaultInit, sourceCode, seen)) names.add(n);
			}
			const key = destructuredPropertyKeyForIdent(ref.identifier);
			if (key) {
				names.add(key);
				continue;
			}
			const arrVal = arrayPatternValueForIdent(ref.identifier);
			if (arrVal) {
				for (const n of resolveCalleeNames(arrVal, sourceCode, seen)) names.add(n);
				continue;
			}
			if (ref.writeExpr) {
				for (const n of resolveCalleeNames(ref.writeExpr, sourceCode, seen)) names.add(n);
			}
		}
	} finally {
		seen.delete(variable);
	}
	return names;
}

function isReadOnlyDevVarsCheck(node, sourceCode) {
	let cur = node;
	while (cur?.parent) {
		const parent = cur.parent;
		if (parent.type === 'ChainExpression') {
			cur = parent;
			continue;
		}
		if (parent.type === 'CallExpression' && parent.arguments.includes(cur)) {
			const callees = resolveCalleeNames(parent.callee, sourceCode);
			if (callees.size > 0 && [...callees].every((name) => PATH_BUILDERS.has(name))) {
				cur = parent;
				continue;
			}
			return (
				parent.arguments[0] === cur &&
				callees.size > 0 &&
				[...callees].every((name) => READ_ONLY_FS_CALLS.has(name))
			);
		}
		return false;
	}
	return false;
}

function stripSqlComments(sql) {
	let out = '';
	let i = 0;
	let closeQuote = null;
	while (i < sql.length) {
		const ch = sql[i];
		const next = sql[i + 1];
		if (closeQuote) {
			out += ch;
			if (ch === closeQuote) {
				if (closeQuote !== ']' && next === closeQuote) {
					out += next;
					i += 2;
					continue;
				}
				closeQuote = null;
			}
			i++;
			continue;
		}
		if (ch === "'" || ch === '"' || ch === '`') {
			closeQuote = ch;
			out += ch;
			i++;
			continue;
		}
		if (ch === '[') {
			closeQuote = ']';
			out += ch;
			i++;
			continue;
		}
		if (ch === '-' && next === '-') {
			out += ' ';
			i += 2;
			while (i < sql.length && sql[i] !== '\n') i++;
			continue;
		}
		if (ch === '/' && next === '*') {
			out += ' ';
			i += 2;
			while (i < sql.length && !(sql[i] === '*' && sql[i + 1] === '/')) i++;
			if (i < sql.length) i += 2;
			continue;
		}
		out += ch;
		i++;
	}
	return out;
}

function stringLiteralValue(node) {
	if (node.type === 'Literal' && typeof node.value === 'string') return node.value;
	if (node.type === 'TemplateLiteral') {
		return node.quasis.map((q) => q.value.cooked ?? q.value.raw).join('\n');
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

				const checkStringNode = (node, text) => {
					if (CREATE_TRIGGER.test(stripSqlComments(text))) {
						context.report({ node, messageId: 'trigger' });
					} else if (DEV_VARS_PATH.test(text) && !isReadOnlyDevVarsCheck(node, sourceCode)) {
						context.report({ node, messageId: 'devVars' });
					}
				};

				return {
					CallExpression(node) {
						const names = resolveCalleeNames(node.callee, sourceCode);
						if (names.has('mkdtempSync')) {
							context.report({ node, messageId: 'tempDir', data: { name: 'mkdtempSync' } });
							return;
						}
						if (names.has('mkdtemp')) {
							context.report({ node, messageId: 'tempDir', data: { name: 'mkdtemp' } });
							return;
						}
						if (names.has('spawn')) {
							context.report({ node, messageId: 'spawn' });
							return;
						}
						if (names.has('startBillingWorker')) {
							context.report({ node, messageId: 'legacyBillingWorker' });
						}
					},
					NewExpression(node) {
						if (!resolveCalleeNames(node.callee, sourceCode).has('Miniflare')) return;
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
						checkStringNode(node, node.value);
					},
					TemplateLiteral(node) {
						const text = stringLiteralValue(node);
						if (text === null) return;
						checkStringNode(node, text);
					}
				};
			}
		}
	}
};
