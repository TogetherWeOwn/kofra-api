const CONTRACTED_STORAGE_MONTH_DAYS = 30;
const BYTES_PER_GB_MONTH = CONTRACTED_STORAGE_MONTH_DAYS * 1e9;
const GB_PER_TB = 1000;
const CONTRACTED_STORAGE_TB_MONTHS = Symbol('Contracted30DayStorageTbMonths');

/**
 * @typedef {Readonly<{
 *   readonly [CONTRACTED_STORAGE_TB_MONTHS]: true;
 *   readonly tbMonths: number;
 * }>} ContractedStorageTbMonths
 */

/**
 * @typedef {ContractedStorageTbMonths & Readonly<{
 *   readonly gbMonths: number;
 * }>} ManagedStorage
 */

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
	const gbMonths = sumDailyStorageGbMonths(rows);
	return Object.freeze({
		[CONTRACTED_STORAGE_TB_MONTHS]: /** @type {const} */ (true),
		gbMonths,
		tbMonths: gbMonths / GB_PER_TB
	});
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
	return Object.freeze({
		[CONTRACTED_STORAGE_TB_MONTHS]: /** @type {const} */ (true),
		tbMonths: (storedTb * dayCount) / CONTRACTED_STORAGE_MONTH_DAYS
	});
}

/**
 * @param {ContractedStorageTbMonths | null} logicalStorage
 * @returns {number | null}
 */
export function readContractedTbMonths(logicalStorage) {
	if (logicalStorage === null) return null;
	if (
		typeof logicalStorage !== 'object' ||
		logicalStorage[CONTRACTED_STORAGE_TB_MONTHS] !== true ||
		typeof logicalStorage.tbMonths !== 'number' ||
		!Number.isFinite(logicalStorage.tbMonths) ||
		logicalStorage.tbMonths < 0
	) {
		throw new TypeError(
			'logicalStorage must come from storage-units.mjs (managedStorageFromDailySamples or logicalStorageFromPortfolioSnapshot)'
		);
	}
	return logicalStorage.tbMonths;
}
