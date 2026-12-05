// Validate a D1 number array on the JavaScript side so the Worker can copy
// the whole BLOB to Wasm at once. A typed-array constructor alone would
// silently coerce invalid input, including sparse entries.
export function decodeBytes(values) {
	const length = values.length;
	const bytes = new Uint8Array(length);
	for (let i = 0; i < length; i++) {
		const value = values[i];
		if (!Number.isInteger(value) || value < 0 || value > 255) return undefined;
		bytes[i] = value;
	}
	return bytes;
}
