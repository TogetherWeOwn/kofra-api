import { basename } from 'node:path';

const FORBIDDEN_CONSTANTS = new Set([
	'GB_MONTH',
	'TB_MONTH',
	'STORAGE_MONTH_DAYS',
	'BYTES_PER_GB_MONTH',
	'BYTES_PER_TB_MONTH',
	'CONTRACTED_STORAGE_MONTH_DAYS'
]);

const FORBIDDEN_NUMERIC_DIVISORS = new Set([30e9, 30e12]);

const CALENDAR_LENGTH_IDENTIFIERS = /^(?:monthDays|calendarMonthDays|daysInMonth)$/i;

const NO_CALENDAR_LENGTH_FILES = new Set(['report.mjs', 'analytics.mjs', 'storage-units.mjs']);

const RAW_STORAGE_FIELDS = new Set([
	'stored_bytes',
	'storedBytes',
	'storedTb',
	'payloadSize',
	'metadataSize',
	'databaseSizeBytes'
]);

const ALL_STORAGE_FIELDS = new Set([
	...RAW_STORAGE_FIELDS,
	'managedGbMonths',
	'workspaceGbMonths',
	'logicalTbMonths'
]);

function collectIdentifiers(node, out = new Set()) {
	if (!node || typeof node !== 'object') return out;
	if (node.type === 'Identifier') {
		out.add(node.name);
		return out;
	}
	if (node.type === 'MemberExpression') {
		collectIdentifiers(node.object, out);
		if (!node.computed && node.property.type === 'Identifier') {
			out.add(node.property.name);
		} else {
			collectIdentifiers(node.property, out);
		}
		return out;
	}
	for (const key of Object.keys(node)) {
		if (key === 'parent') continue;
		const value = node[key];
		if (Array.isArray(value)) {
			for (const item of value) collectIdentifiers(item, out);
		} else if (value && typeof value === 'object' && typeof value.type === 'string') {
			collectIdentifiers(value, out);
		}
	}
	return out;
}

function hasNumericLiteral(node, targets) {
	if (!node || typeof node !== 'object') return false;
	if (node.type === 'Literal' && typeof node.value === 'number' && targets.has(node.value)) {
		return true;
	}
	for (const key of Object.keys(node)) {
		if (key === 'parent') continue;
		const value = node[key];
		if (Array.isArray(value)) {
			if (value.some((item) => hasNumericLiteral(item, targets))) return true;
		} else if (value && typeof value === 'object' && typeof value.type === 'string') {
			if (hasNumericLiteral(value, targets)) return true;
		}
	}
	return false;
}

const STORAGE_OWNER_HINT =
	'workers/kofra-api/cost-telemetry/storage-units.mjs (storageGbMonthsFromDailyBytes, managedStorageFromDailySamples, logicalStorageFromPortfolioSnapshot)';

export const contractedStorageUnitsRule = {
	meta: {
		type: 'problem',
		messages: {
			rawConstant: `Do not define or use local 30-day storage constants; import from ${STORAGE_OWNER_HINT}.`,
			calendarLengthInStorageModule:
				'Do not reference or compute calendar month length in storage or report modules; prorate fixed monthly plans with prorateCalendarMonthFixedUsd in unit-costs.mjs and compute storage units through storage-units.mjs.',
			calendarLengthToBuildReport:
				'Do not pass calendar month length into buildReport; pass prorateCalendarMonthFixedUsd(...) as fixedPlanUsd instead.',
			rawStorageDivision: `Do not divide storage quantities directly; compute 30-day storage units through ${STORAGE_OWNER_HINT}.`,
			unbrandedStorageUnitRates:
				'Pass a ContractedStorageTbMonths token from storage-units.mjs (managedStorageFromDailySamples or logicalStorageFromPortfolioSnapshot) to storageUnitRates.'
		}
	},
	create(context) {
		const file = basename(context.filename);
		const isOwner = file === 'storage-units.mjs';
		const forbidCalendarLength = NO_CALENDAR_LENGTH_FILES.has(file);

		return {
			Identifier(node) {
				if (!isOwner && FORBIDDEN_CONSTANTS.has(node.name)) {
					context.report({ node, messageId: 'rawConstant' });
				}
				if (forbidCalendarLength && CALENDAR_LENGTH_IDENTIFIERS.test(node.name)) {
					context.report({ node, messageId: 'calendarLengthInStorageModule' });
				}
			},
			Literal(node) {
				if (
					!isOwner &&
					typeof node.value === 'number' &&
					FORBIDDEN_NUMERIC_DIVISORS.has(node.value)
				) {
					context.report({ node, messageId: 'rawConstant' });
				}
			},
			CallExpression(node) {
				if (
					forbidCalendarLength &&
					node.callee.type === 'MemberExpression' &&
					!node.callee.computed &&
					node.callee.property.type === 'Identifier' &&
					(node.callee.property.name === 'setUTCMonth' ||
						node.callee.property.name === 'getUTCDate')
				) {
					context.report({ node, messageId: 'calendarLengthInStorageModule' });
				}

				if (
					node.callee.type === 'Identifier' &&
					node.callee.name === 'buildReport' &&
					node.arguments[0]?.type === 'ObjectExpression'
				) {
					for (const prop of node.arguments[0].properties) {
						if (
							prop.type === 'Property' &&
							!prop.computed &&
							prop.key.type === 'Identifier' &&
							CALENDAR_LENGTH_IDENTIFIERS.test(prop.key.name)
						) {
							context.report({ node: prop, messageId: 'calendarLengthToBuildReport' });
						}
					}
				}

				if (
					!isOwner &&
					node.callee.type === 'Identifier' &&
					node.callee.name === 'storageUnitRates' &&
					node.arguments.length > 0
				) {
					const first = node.arguments[0];
					if (
						(first.type === 'Literal' && typeof first.value === 'number') ||
						first.type === 'BinaryExpression'
					) {
						context.report({ node: first, messageId: 'unbrandedStorageUnitRates' });
					}
				}
			},
			BinaryExpression(node) {
				if (isOwner || node.operator !== '/') return;
				const leftIds = collectIdentifiers(node.left);
				const rightIds = collectIdentifiers(node.right);
				const rightHasCalendarOrThirty =
					[...rightIds].some((name) => CALENDAR_LENGTH_IDENTIFIERS.test(name)) ||
					hasNumericLiteral(node.right, new Set([30, 30e9, 30e12]));
				const leftHasRawStorage = [...leftIds].some((name) => RAW_STORAGE_FIELDS.has(name));
				const leftHasAnyStorage = [...leftIds].some((name) => ALL_STORAGE_FIELDS.has(name));

				if (leftHasRawStorage || (leftHasAnyStorage && rightHasCalendarOrThirty)) {
					context.report({ node, messageId: 'rawStorageDivision' });
				}
			}
		};
	}
};

export const kofraPlugin = {
	rules: {
		'contracted-storage-units': contractedStorageUnitsRule
	}
};
