import { appendFileSync } from 'node:fs';

const { KOFRA_E2E_URL, KOFRA_E2E_API, RECORDED_LOCAL_WORKER, RECORDED_REQUESTS } = process.env;
const hosts = { [KOFRA_E2E_URL]: '', [KOFRA_E2E_API]: '/public' };
const send = globalThis.fetch;

// Answers the deployed hosts from the local Worker and refuses every other one.
globalThis.fetch = async (input, init) => {
	const { origin, pathname, search } = new URL(input);
	if (!Object.hasOwn(hosts, origin)) throw new Error(`no recorded host: ${origin}`);
	const route = hosts[origin] + pathname;
	const headers = new Headers(init?.headers);
	// Sign-ups are limited per address, and the local run uses its own.
	headers.set('Kofra-Client-IP', '203.0.113.10');
	const response = await send(RECORDED_LOCAL_WORKER + route + search, { ...init, headers });
	appendFileSync(RECORDED_REQUESTS, `${init?.method ?? 'GET'} ${route} ${response.status}\n`);
	return response;
};
