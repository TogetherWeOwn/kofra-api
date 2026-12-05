// Flatten D1 result rows so the Worker reads each column name once per result
// instead of once per row. Rows from one statement share their columns; any
// other shape returns undefined and the Worker reads the rows one by one.
export function flattenRows(rows) {
	const count = rows.length;
	if (count === 0) return [[], []];
	const first = rows[0];
	if (!(first instanceof Object)) return undefined;
	const names = Object.keys(first);
	const width = names.length;
	const values = new Array(count * width);
	for (let i = 0; i < count; i++) {
		const row = rows[i];
		if (!(row instanceof Object)) return undefined;
		const keys = Object.keys(row);
		if (keys.length !== width) return undefined;
		for (let j = 0; j < width; j++) {
			const name = names[j];
			if (keys[j] !== name) return undefined;
			values[i * width + j] = row[name];
		}
	}
	return [names, values];
}
