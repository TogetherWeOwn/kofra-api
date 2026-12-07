// One structured Workers Logs line for every HTTP request, and the answer of
// last resort when the Rust build throws.
//
// Every answer leaves with a `Kofra-Request-Id`. The Rust handlers set it;
// an answer made here gets one of the same shape. The line has that ID,
// the edge's ray ID and the operation, so a member who quotes either one
// can be found with a Workers Logs query on `requestId` or `cfRay`
// (docs/operations/request-lookup.md).
//
// The application line uses allowlisted fields and is emitted over loopback
// RPC so Cloudflare does not attach the incoming request URL.

export const REQUEST_ID_HEADER = 'Kofra-Request-Id';
// Set by the Rust handlers (src/route.rs and the problem renderers);
// removed here before the answer leaves.
export const OPERATION_HEADER = 'Kofra-Operation';
export const PROBLEM_HEADER = 'Kofra-Problem';
export const BODY_BYTES_HEADER = 'Kofra-Body-Bytes';

// The `internal_error` problem from errors/catalogue.yaml
// (test/request-log.test.mjs holds the two equal).
export const INTERNAL_ERROR = Object.freeze({
	type: 'https://kofra.app/docs/errors/internal_error',
	title: 'Internal error',
	status: 500,
	code: 'internal_error',
	detail: 'Internal error.',
	hint: 'Contact support and quote the `request_id`; repeating the same request is not expected to help.',
	docs_url:
		'https://github.com/TogetherWeOwn/kofra-api/blob/main/generated/docs/errors/internal_error.md',
	retryable: false
});

const ALPHABET = '0123456789abcdefghjkmnpqrstvwxyz';
const OPERATION = /^[a-z][a-z0-9_.]{0,63}$/;
const RAY = /^([0-9a-f]{16})(-[A-Z]{3})?$/;
const PROBLEM_CODE = /^[a-z][a-z0-9_]{0,63}$/;
const CONTENT_LENGTH = /^\d{1,15}$/;
const METHOD = /^[A-Z]{1,16}$/;

/** A request ID of the Rust IDs' shape (`kofra_api_core::ids::make`). */
export function requestId(nowMs = Date.now(), random = crypto.getRandomValues(new Uint8Array(10))) {
	let value = BigInt(nowMs) & 0xffffffffffffn;
	for (const byte of random) value = (value << 8n) | BigInt(byte);
	let body = '';
	for (let i = 25; i >= 0; i--) body += ALPHABET[Number((value >> BigInt(5 * i)) & 31n)];
	return `req_${body}`;
}

function length(headers, name = 'content-length') {
	const value = headers.get(name);
	return value !== null && CONTENT_LENGTH.test(value) ? Number(value) : null;
}

export function internalError(id = requestId()) {
	const body = new TextEncoder().encode(JSON.stringify({ ...INTERNAL_ERROR, request_id: id }));
	return new Response(body, {
		status: 500,
		headers: {
			[REQUEST_ID_HEADER]: id,
			'Content-Length': String(body.byteLength),
			'Content-Type': 'application/problem+json',
			'Cache-Control': 'no-store',
			'X-Content-Type-Options': 'nosniff'
		}
	});
}

export function countError(errors, entry, operation, errorClass, status, { warn = true } = {}) {
	try {
		errors?.writeDataPoint({ blobs: [entry, operation, errorClass], doubles: [status] });
	} catch {
		if (warn) console.warn('Worker error counter unavailable');
	}
}

function stripLogHeaders(headers) {
	headers.delete(OPERATION_HEADER);
	headers.delete(PROBLEM_HEADER);
	headers.delete(BODY_BYTES_HEADER);
}

/**
 * Answers `request` with `handle()` and writes its line. A throw is answered
 * `500 internal_error`; the line says `thrown` and reads nothing of the error.
 */
export async function served(
	request,
	entry,
	handle,
	{ now = Date.now, log = console.log, errors, started, fallbackOperation = 'unrouted' } = {}
) {
	const received = Number.isSafeInteger(started) && started > 0 ? started : now();
	let response;
	let thrown = false;
	try {
		response = await handle();
	} catch {
		thrown = true;
	}
	let headers = thrown ? null : response.headers;
	const existingId = headers?.get(REQUEST_ID_HEADER);
	const id = existingId || requestId(received);
	if (thrown) {
		response = internalError(id);
		headers = response.headers;
	}
	const status = response.status;
	const operation = headers.get(OPERATION_HEADER);
	const op = operation !== null && OPERATION.test(operation) ? operation : fallbackOperation;
	const problem = !thrown && status >= 400 ? headers.get(PROBLEM_HEADER) : null;
	const method = request.method;
	const bytesOut =
		method === 'HEAD' || response.body === null
			? 0
			: (length(headers, BODY_BYTES_HEADER) ?? length(headers));
	// The API constructs responses with writable headers. An immutable
	// response (such as a redirect) needs a wrapper with writable headers.
	try {
		stripLogHeaders(headers);
	} catch (error) {
		if (!(error instanceof TypeError)) throw error;
		response = new Response(response.body, response);
		headers = response.headers;
		stripLogHeaders(headers);
	}
	// Keep an existing single ID. Multiple values are folded into one header,
	// and the fallback response already carries its generated ID.
	if (!thrown && (!existingId || existingId.includes(','))) {
		headers.set(REQUEST_ID_HEADER, id);
	}
	let errorClass = null;
	if (thrown) errorClass = 'thrown';
	else if (status >= 400)
		errorClass = problem !== null && PROBLEM_CODE.test(problem) ? problem : `http_${status}`;
	if (errorClass !== null) countError(errors, entry, op, errorClass, status);
	// An object, so Workers Logs indexes its fields. The ray ID without the
	// data center suffix, as the S3 endpoint's request IDs have it.
	const requestHeaders = request.headers;
	log({
		msg: 'request',
		requestId: id,
		cfRay: RAY.exec(requestHeaders.get('cf-ray') ?? '')?.[1] ?? null,
		entry,
		method: METHOD.test(method) ? method : 'OTHER',
		op,
		status,
		durationMs: Math.max(0, now() - received),
		bytesIn: length(requestHeaders),
		bytesOut,
		errorClass
	});
	return response;
}
