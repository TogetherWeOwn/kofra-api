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
