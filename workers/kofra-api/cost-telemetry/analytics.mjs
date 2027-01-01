import { storageGbMonthsFromDailyBytes } from './storage-units.mjs';
import { validReadSamples } from './unit-costs.mjs';

const ROW_LIMIT = 10_000;
const GRAPHQL = 'https://api.cloudflare.com/client/v4/graphql';

const CLASS_A = new Set([
	'ListBuckets',
	'PutBucket',
	'ListObjects',
	'PutObject',
	'CopyObject',
	'CompleteMultipartUpload',
	'CreateMultipartUpload',
	'LifecycleStorageTierTransition',
	'ListMultipartUploads',
	'UploadPart',
	'UploadPartCopy',
	'ListParts',
	'PutBucketEncryption',
	'PutBucketCors',
	'PutBucketLifecycleConfiguration'
]);
const CLASS_B = new Set([
	'HeadBucket',
	'HeadObject',
	'GetObject',
	'UsageSummary',
	'GetBucketEncryption',
	'GetBucketLocation',
	'GetBucketCors',
	'GetBucketLifecycleConfiguration'
]);
const FREE = new Set(['DeleteObject', 'DeleteBucket', 'AbortMultipartUpload']);

const id = /^[a-f0-9]{32}$/;
const uuid = /^[a-f0-9]{8}(?:-[a-f0-9]{4}){3}-[a-f0-9]{12}$/;
const name = /^[\w-]{1,128}$/;
const datasetName = /^[A-Za-z_][A-Za-z0-9_]{0,127}$/;
const dayName = /^20\d\d-\d\d-\d\d$/;

function validDay(value) {
	if (typeof value !== 'string' || !dayName.test(value)) return false;
	const date = new Date(value);
	return Number.isFinite(date.getTime()) && date.toISOString().slice(0, 10) === value;
}

export function parseScope(raw) {
	if (typeof raw !== 'string' || raw.length > 4096) throw new Error('scope');
	const scope = JSON.parse(raw);
	const {
		accountId,
		apiWorker,
		consoleWorker,
		storageWorker,
		databaseId,
		safetyBucket,
		cacheBucket,
		queues,
		permitGate,
		analyticsDataset,
		hyperdrive,
		planetScaleUsdPerMonth
	} = scope ?? {};
	const fits = (value, regex) => typeof value === 'string' && regex.test(value);
	const distinctIds = (values, max) =>
		Array.isArray(values) &&
		values.length > 0 &&
		values.length <= max &&
		values.every((value) => fits(value, id)) &&
		new Set(values).size === values.length;
	if (
		!fits(accountId, id) ||
		!fits(databaseId, uuid) ||
		!fits(permitGate, id) ||
		!fits(analyticsDataset, datasetName) ||
		![apiWorker, consoleWorker, storageWorker, safetyBucket, cacheBucket].every((value) =>
			fits(value, name)
		) ||
		new Set([apiWorker, consoleWorker, storageWorker]).size !== 3 ||
		safetyBucket === cacheBucket ||
		!distinctIds(queues, 64) ||
		!distinctIds(hyperdrive, 2) ||
		(scope.managedStorageCoversScope !== undefined &&
			typeof scope.managedStorageCoversScope !== 'boolean') ||
		(scope.storageBackendUsdPerMonth !== undefined &&
			(!Number.isFinite(scope.storageBackendUsdPerMonth) ||
				scope.storageBackendUsdPerMonth < 0 ||
				scope.storageBackendUsdPerMonth > 1e6)) ||
		(scope.portfolioStorage !== undefined &&
			(!Number.isFinite(scope.portfolioStorage?.storedTb) ||
				scope.portfolioStorage.storedTb < 1e-12 ||
				scope.portfolioStorage.storedTb > 1e9 ||
				!validDay(scope.portfolioStorage.observedOn))) ||
		(scope.downloadReadSample !== undefined &&
			(!['production', 'staging'].includes(scope.downloadReadSample?.source) ||
				!validDay(scope.downloadReadSample.observedOn) ||
				!validReadSamples(scope.downloadReadSample.getSamples))) ||
		!Number.isFinite(planetScaleUsdPerMonth) ||
		planetScaleUsdPerMonth <= 0 ||
		planetScaleUsdPerMonth > 100_000
	)
		throw new Error('scope');
	return scope;
}

const api = (matches) => (matches ? 'api' : null);
const storage = (matches) => (matches ? 'storage' : null);
function workerRole({ scriptName }, scope) {
	if (scriptName === scope.apiWorker) return 'api';
	if (scriptName === scope.consoleWorker) return 'console';
	return storage(scriptName === scope.storageWorker);
}
const bucketRole = (d, s) =>
	d.bucketName === s.safetyBucket ? 'safety' : d.bucketName === s.cacheBucket ? 'cache' : null;
const databaseRole = (d, s) => api(d.databaseId === s.databaseId);
const permitRole = (d, s) => storage(d.namespaceId === s.permitGate);

function amount(value) {
	if (!Number.isFinite(value) || value < 0 || value > Number.MAX_SAFE_INTEGER) {
		throw new Error('analytics amount');
	}
	return value;
}

function workerUsage({ dimensions: { eventType }, sum }) {
	const requests = amount(sum.requests);
	const workerCpuMs = amount(sum.cpuTimeUs) / 1000;
	const usage = { workerCpuMs, workerRequests: eventType === 'rpc' ? 0 : requests };
	if (eventType === 'cron') {
		usage.cronInvocations = requests;
		usage.cronCpuMs = workerCpuMs;
	}
	if (eventType === 'fetch') usage.fetchInvocations = requests;
	return usage;
}

function r2Operations({ dimensions: { actionType, storageClass }, sum }) {
	const requests = amount(sum.requests);
	if (FREE.has(actionType) || requests === 0) return {};
	if (storageClass !== 'Standard' && storageClass !== 'InfrequentAccess') {
		return { r2UnclassifiedRequests: requests };
	}
	const infrequent = storageClass === 'InfrequentAccess';
	const prefix = infrequent ? 'r2Infrequent' : 'r2Standard';
	const usage = {};
	if (CLASS_A.has(actionType)) usage[prefix + 'ClassA'] = requests;
	else if (CLASS_B.has(actionType)) usage[prefix + 'ClassB'] = requests;
	else usage.r2UnclassifiedRequests = requests;
	if (infrequent) usage.r2InfrequentRetrievalGb = amount(sum.responseBytes) / 1e9;
	if (actionType === 'GetObject') {
		usage[prefix + 'GetRequests'] = requests;
		if (sum.responseBytes == null) usage.r2GetVolumeMissing = requests;
		else usage[prefix + 'GetResponseBytes'] = amount(sum.responseBytes);
	}
	return usage;
}

function r2Storage({ dimensions: { storageClass }, max }) {
	const units = storageGbMonthsFromDailyBytes(amount(max.payloadSize) + amount(max.metadataSize));
	if (storageClass === 'Standard') return { r2StandardGbMonth: units };
	if (storageClass === 'InfrequentAccess') return { r2InfrequentGbMonth: units };
	return { r2UnclassifiedGbMonth: units };
}

export const datasets = {
	workers: {
		name: 'workersInvocationsAdaptive',
		dimension: 'scriptName eventType',
		selection: 'sum { requests cpuTimeUs }',
		sample: true,
		role: workerRole,
		usage: workerUsage
	},
	d1: {
		name: 'd1AnalyticsAdaptiveGroups',
		dimension: 'databaseId',
		selection: 'sum { rowsRead rowsWritten }',
		sample: true,
		role: databaseRole,
		usage: ({ sum }) => ({
			d1RowsRead: amount(sum.rowsRead),
			d1RowsWritten: amount(sum.rowsWritten)
		})
	},
	d1Storage: {
		name: 'd1StorageAdaptiveGroups',
		dimension: 'databaseId',
		selection: 'max { databaseSizeBytes }',
		role: databaseRole,
		usage: ({ max }) => ({
			d1StorageGbMonth: storageGbMonthsFromDailyBytes(amount(max.databaseSizeBytes))
		})
	},
	r2Operations: {
		name: 'r2OperationsAdaptiveGroups',
		dimension: 'bucketName actionType storageClass',
		selection: 'sum { requests responseBytes }',
		role: bucketRole,
		usage: r2Operations
	},
	r2Storage: {
		name: 'r2StorageAdaptiveGroups',
		dimension: 'bucketName storageClass',
		selection: 'max { payloadSize metadataSize }',
		role: bucketRole,
		usage: r2Storage
	},
	queues: {
		name: 'queueMessageOperationsAdaptiveGroups',
		dimension: 'queueId',
		selection: 'sum { billableOperations }',
		sample: true,
		role: (d, s) => storage(s.queues.includes(d.queueId)),
		usage: ({ sum }) => ({ queueOperations: amount(sum.billableOperations) })
	},
	doRequests: {
		name: 'durableObjectsInvocationsAdaptiveGroups',
		dimension: 'namespaceId',
		selection: 'sum { requests }',
		sample: true,
		role: permitRole,
		usage: ({ sum }) => ({ doRequests: amount(sum.requests) })
	},
	doCompute: {
		name: 'durableObjectsPeriodicGroups',
		dimension: 'namespaceId',
		selection: 'sum { duration rowsRead rowsWritten }',
		sample: true,
		role: permitRole,
		usage: ({ sum }) => ({
			doDurationGbSeconds: amount(sum.duration),
			doRowsRead: amount(sum.rowsRead),
			doRowsWritten: amount(sum.rowsWritten)
		})
	},
	doStorage: {
		name: 'durableObjectsSqlStorageGroups',
		dimension: 'namespaceId',
		selection: 'max { storedBytes }',
		role: permitRole,
		usage: ({ max }) => ({
			doStorageGbMonth: storageGbMonthsFromDailyBytes(amount(max.storedBytes))
		})
	},
	analytics: {
		name: 'workersAnalyticsEngineAdaptiveGroups',
		dimension: 'dataset',
		selection: 'count',
		role: (d, s) => storage(d.dataset === s.analyticsDataset),
		usage: ({ count }) => ({ analyticsPoints: amount(count) })
	},
	hyperdrive: {
		name: 'hyperdriveQueriesAdaptiveGroups',
		dimension: 'configId',
		selection: 'count',
		sample: true,
		role: (d, s) => storage(s.hyperdrive.includes(d.configId)),
		usage: ({ count }) => ({ hyperdriveQueries: amount(count) })
	}
};

export function addUsage(target, usage) {
	for (const [key, value] of Object.entries(usage)) target[key] = (target[key] ?? 0) + value;
}

export function normalize(response, dataset, scope) {
	const accounts = response?.data?.viewer?.accounts;
	if (
		(response?.errors != null && (!Array.isArray(response.errors) || response.errors.length)) ||
		!Array.isArray(accounts) ||
		accounts.length !== 1
	)
		throw new Error('analytics envelope');
	const rows = accounts[0]?.usage;
	if (!Array.isArray(rows) || rows.length >= ROW_LIMIT) throw new Error('analytics coverage');

	const dimensionFields = dataset.dimension.split(' ');
	const result = {
		account: {},
		resources: {},
		maxSampleInterval: /** @type {number | null} */ (null),
		rowCount: rows.length
	};
	if (dataset === datasets.r2Operations) result.getObjectVolumesIncluded = true;
	for (const row of rows) {
		const dimensions = row.dimensions;
		for (const field of dimensionFields) {
			const value = dimensions[field];
			if (typeof value !== 'string' && (field !== 'storageClass' || value !== null))
				throw new Error('analytics dimension');
		}
		const role = dataset.role(dimensions, scope);
		const usage = dataset.usage(row);
		// The API Worker is reached through service bindings. Standard
		// pricing charges the calling Worker for those requests and both for CPU.
		if (dataset === datasets.workers && role === 'api' && dimensions.eventType === 'fetch') {
			usage.workerRequests = 0;
		}
		addUsage(result.account, usage);
		if (role) {
			addUsage((result.resources[role] ??= {}), usage);
			if (row.avg?.sampleInterval != null) {
				result.maxSampleInterval = Math.max(
					result.maxSampleInterval ?? 0,
					amount(row.avg.sampleInterval)
				);
			}
		}
	}
	return result;
}

/**
 * @typedef {{
 * 	method: 'POST',
 * 	headers: { Authorization: string, 'Content-Type': 'application/json' | 'text/plain' },
 * 	body: string,
 * 	redirect: 'manual',
 * 	signal?: never
 * }} BridgeRequestInit
 */
/** @typedef {(url: string, init: BridgeRequestInit) => Promise<Response>} AnalyticsFetcher */

/**
 * @param {string} url
 * @param {string} token
 * @param {'application/json' | 'text/plain'} contentType
 * @param {string} body
 * @param {AnalyticsFetcher} fetcher
 */
async function sendAnalytics(url, token, contentType, body, fetcher) {
	/** @type {BridgeRequestInit} */
	const init = {
		method: 'POST',
		headers: { Authorization: 'Bearer ' + token, 'Content-Type': contentType },
		body,
		redirect: 'manual'
	};
	const response = await fetcher(url, init);
	if (!response.ok) throw new Error('analytics HTTP');
	return response.json();
}

/**
 * @param {typeof datasets[keyof typeof datasets]} dataset
 * @param {ReturnType<typeof parseScope>} scope
 * @param {string} token
 * @param {string} day
 * @param {AnalyticsFetcher} [fetcher]
 */
export async function measure(dataset, scope, token, day, fetcher = fetch) {
	const preview = dataset === datasets.workers ? ', isPreview: 0' : '';
	const query = `query CostTelemetry($account: String!, $day: Date!) {
		viewer { accounts(filter: { accountTag: $account }) {
			usage: ${dataset.name}(limit: ${ROW_LIMIT}, filter: { date: $day${preview} }) {
				dimensions { ${dataset.dimension} }
				${dataset.selection} ${dataset.sample ? 'avg { sampleInterval }' : ''}
			}
		} }
	}`;
	const payload = await sendAnalytics(
		GRAPHQL,
		token,
		'application/json',
		JSON.stringify({ query, variables: { account: scope.accountId, day } }),
		fetcher
	);
	return normalize(payload, dataset, scope);
}

/**
 * @param {ReturnType<typeof parseScope>} scope
 * @param {string} token
 * @param {string} day
 * @param {'downloads' | 'streamedDownloads'} dataset
 * @param {AnalyticsFetcher} [fetcher]
 */
export async function measureDownloads(scope, token, day, dataset, fetcher = fetch) {
	const streamed = dataset === 'streamedDownloads';
	if (!streamed && dataset !== 'downloads') throw new Error('download dataset');
	if (
		typeof scope.analyticsDataset !== 'string' ||
		!datasetName.test(scope.analyticsDataset) ||
		typeof scope.accountId !== 'string' ||
		!id.test(scope.accountId) ||
		!validDay(day)
	)
		throw new Error('download scope');
	const end = new Date(Date.parse(day) + 86_400_000).toISOString().slice(0, 10);
	const bytesExpression = streamed ? 'double1' : 'double5 * double4';
	const filter = streamed
		? "index1 = 'get.body.v1'"
		: "blob1 = 'req' AND blob2 = 'GET' AND blob3 = '2xx' AND blob4 = 's3' AND double4 > 0";
	const query = `SELECT count() AS points, SUM(_sample_interval * ${bytesExpression}) AS bytes
	FROM ${scope.analyticsDataset}
	WHERE timestamp >= toDateTime('${day} 00:00:00') AND timestamp < toDateTime('${end} 00:00:00')
	  AND ${filter}
	FORMAT JSON`;
	const { data, rows } = await sendAnalytics(
		`https://api.cloudflare.com/client/v4/accounts/${scope.accountId}/analytics_engine/sql`,
		token,
		'text/plain',
		query,
		fetcher
	);
	if (rows !== 1 || !Array.isArray(data) || data.length !== 1)
		throw new Error('download analytics coverage');
	const { points, bytes } = data[0];
	if (typeof points !== 'string' || !/^\d{1,16}$/.test(points))
		throw new Error('download analytics points');
	const rowCount = amount(Number(points));
	const byteCount = rowCount === 0 && bytes === null ? 0 : amount(bytes);
	if (rowCount === 0 ? byteCount !== 0 : !streamed && byteCount < 1)
		throw new Error('download analytics amount');
	return streamed
		? { rowCount, streamedObjectBytes: byteCount }
		: { rowCount, downloadResponseBytes: byteCount };
}
