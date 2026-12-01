// One structured Workers Logs line for every HTTP request, and the answer of
// last resort when the Rust build throws.
//
// Every answer leaves with a `Kofra-Request-Id`. The Rust handlers set it;
// an answer made here gets one of the same shape. The line has that ID,
// the edge's ray ID and the operation, so a member who quotes either one
// can be found with a Workers Logs query on `requestId` or `cfRay`
// (docs/request-lookup.md).
//
// The line holds fixed names and numbers only: never a path, query,
// header value or body. Paths hold bucket names and IDs, headers hold
// credentials.

export const REQUEST_ID_HEADER = 'Kofra-Request-Id';
// Set by the Rust handler (src/route.rs); removed here before the answer
// leaves.
export const OPERATION_HEADER = 'Kofra-Operation';

// The `internal_error` problem from errors/catalogue.yaml
// (test/request-log.test.mjs holds the two equal).
export const INTERNAL_ERROR = Object.freeze({
	type: 'https://kofra.app/docs/errors/internal_error',
	title: 'Internal error',
	status: 500,
	code: 'internal_error',
	detail: 'Internal error.',
	hint: 'Contact support and quote the `request_id`; repeating the same request is not expected to help.',
	docs_url: 'https://kofra.app/docs/errors/internal_error.md',
	retryable: false
});

const ALPHABET = '0123456789abcdefghjkmnpqrstvwxyz';
const OPERATION = /^[a-z][a-z0-9_.]{0,63}$/;
const RAY = /^[0-9a-f]{16}(-[A-Z]{3})?$/;
const PROBLEM_CODE = /^[a-z][a-z0-9_]{0,63}$/;
const ERROR_NAME = /^[A-Za-z][A-Za-z0-9]{0,63}$/;
// Problem documents are small; a larger body is not read for its code.
const MAX_PROBLEM_BYTES = 16 * 1024;

/** A request ID of the Rust IDs' shape (`kofra_api_core::ids::make`). */
export function requestId(nowMs = Date.now(), random = crypto.getRandomValues(new Uint8Array(10))) {
	let value = BigInt(nowMs) & 0xffffffffffffn;
	for (const byte of random) value = (value << 8n) | BigInt(byte);
	let body = '';
	for (let i = 25; i >= 0; i--) body += ALPHABET[Number((value >> BigInt(5 * i)) & 31n)];
	return `req_${body}`;
}

function length(headers) {
	const value = headers.get('content-length');
	return value !== null && /^\d{1,15}$/.test(value) ? Number(value) : null;
}

function errorName(error) {
	const name = error?.name;
	return typeof name === 'string' && ERROR_NAME.test(name) ? name : 'Error';
}

async function problemCode(response) {
	const type = response.headers.get('content-type') ?? '';
	const size = length(response.headers);
	if (!type.startsWith('application/problem+json') || (size !== null && size > MAX_PROBLEM_BYTES))
		return null;
	try {
		const text = await response.clone().text();
		if (text.length > MAX_PROBLEM_BYTES) return null;
		const { code } = JSON.parse(text);
		return typeof code === 'string' && PROBLEM_CODE.test(code) ? code : null;
	} catch {
		return null;
	}
}

function internalError(id) {
	return new Response(JSON.stringify({ ...INTERNAL_ERROR, request_id: id }), {
		status: 500,
		headers: {
			'Content-Type': 'application/problem+json',
			'Cache-Control': 'no-store',
			'X-Content-Type-Options': 'nosniff'
		}
	});
}

/**
 * Answers `request` with `handle()` and writes its line. A throw is answered
 * `500 internal_error`; the line names the error's class, never its message.
 */
export async function served(request, entry, handle, { now = Date.now, log = console.log } = {}) {
	const started = now();
	let response;
	let thrown = null;
	try {
		response = await handle();
	} catch (error) {
		thrown = errorName(error);
	}
	const id = response?.headers.get(REQUEST_ID_HEADER) || requestId(started);
	if (thrown !== null) response = internalError(id);
	const rawOperation = response.headers.get(OPERATION_HEADER);
	// The Rust Response is the Worker's own and its headers can change; a
	// copy keeps the body stream as it is.
	response = new Response(response.body, response);
	response.headers.delete(OPERATION_HEADER);
	response.headers.set(REQUEST_ID_HEADER, id);
	const ray = request.headers.get('cf-ray');
	const status = response.status;
	let errorClass = thrown;
	if (errorClass === null && status >= 400)
		errorClass = (await problemCode(response)) ?? `http_${status}`;
	log(
		JSON.stringify({
			msg: 'request',
			requestId: id,
			cfRay: ray !== null && RAY.test(ray) ? ray : null,
			entry,
			method: /^[A-Z]{1,16}$/.test(request.method) ? request.method : 'OTHER',
			op: rawOperation !== null && OPERATION.test(rawOperation) ? rawOperation : 'unrouted',
			status,
			durationMs: Math.max(0, now() - started),
			bytesIn: length(request.headers),
			bytesOut: length(response.headers),
			errorClass
		})
	);
	return response;
}
