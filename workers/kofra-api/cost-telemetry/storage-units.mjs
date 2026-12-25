const CONTRACTED_STORAGE_MONTH_DAYS = 30;
const BYTES_PER_GB_MONTH = CONTRACTED_STORAGE_MONTH_DAYS * 1e9;
const GB_PER_TB = 1000;
const CONSTRUCT = Symbol('ContractedStorageConstruct');
const BRAND_ERROR =
	'logicalStorage must come from storage-units.mjs (managedStorageFromDailySamples or logicalStorageFromPortfolioSnapshot)';

class ContractedStorage {
	#tbMonths;

	/**
	 * @param {symbol} token
	 * @param {number} tbMonths
	 */
	constructor(token, tbMonths) {
		if (token !== CONSTRUCT) {
			throw new TypeError(BRAND_ERROR);
		}
		this.#tbMonths = tbMonths;
	}

	get tbMonths() {
		return this.#tbMonths;
	}

	/**
	 * @param {unknown} value
	 * @returns {number}
	 */
	static readTbMonths(value) {
		if (typeof value !== 'object' || value === null || !(#tbMonths in value)) {
			throw new TypeError(BRAND_ERROR);
		}
		return value.#tbMonths;
	}
}

class ManagedContractedStorage extends ContractedStorage {
	#gbMonths;

	/**
	 * @param {symbol} token
	 * @param {number} gbMonths
	 */
	constructor(token, gbMonths) {
		super(token, gbMonths / GB_PER_TB);
		this.#gbMonths = gbMonths;
	}

	get gbMonths() {
		return this.#gbMonths;
	}
}

/** @typedef {ContractedStorage} ContractedStorageTbMonths */
/** @typedef {ManagedContractedStorage} ManagedStorage */

/**
 * @param {number} bytes
 * @returns {number}
 */
export function storageGbMonthsFromDailyBytes(bytes) {
	if (typeof bytes !== 'number' || !Number.isFinite(bytes) || bytes < 0) {
		throw new RangeError('daily stored bytes must be a finite non-negative number');
	}
	return bytes / BYTES_PER_GB_MONTH;
}

/**
 * @param {ReadonlyArray<{ stored_bytes: number }>} rows
 * @returns {number}
 */
export function sumDailyStorageGbMonths(rows) {
	return rows.reduce((sum, row) => sum + storageGbMonthsFromDailyBytes(row.stored_bytes), 0);
}

/**
 * @param {ReadonlyArray<{ stored_bytes: number }>} rows
 * @returns {ManagedStorage}
 */
export function managedStorageFromDailySamples(rows) {
	const value = new ManagedContractedStorage(CONSTRUCT, sumDailyStorageGbMonths(rows));
	Object.freeze(value);
	return value;
}

/**
 * @param {number} storedTb
 * @param {number} dayCount
 * @returns {ContractedStorageTbMonths}
 */
export function logicalStorageFromPortfolioSnapshot(storedTb, dayCount) {
	if (typeof storedTb !== 'number' || !Number.isFinite(storedTb) || storedTb < 0) {
		throw new RangeError('storedTb must be a finite non-negative number');
	}
	if (!Number.isSafeInteger(dayCount) || dayCount < 0) {
		throw new RangeError('dayCount must be a non-negative safe integer');
	}
	const value = new ContractedStorage(
		CONSTRUCT,
		(storedTb * dayCount) / CONTRACTED_STORAGE_MONTH_DAYS
	);
	Object.freeze(value);
	return value;
}

/**
 * @param {ContractedStorageTbMonths | null} logicalStorage
 * @returns {number | null}
 */
export function readContractedTbMonths(logicalStorage) {
	if (logicalStorage === null) return null;
	return ContractedStorage.readTbMonths(logicalStorage);
}
