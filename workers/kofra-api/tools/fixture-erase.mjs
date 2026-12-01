// OPERATOR SCRIPT: erases one release smoke fixture through the API's
// operator interface (`POST /operator/v1/fixtures/erase`) and prints each
// table's row count before and after. Only an address in the fixture domain
// (fixtures.kofra.invalid) is accepted; the API refuses any other.
//
//   KOFRA_OPERATOR_TOKEN=... node tools/fixture-erase.mjs \
//     --api https://api.example.com --email smoke-<id>@fixtures.kofra.invalid
//
// The operator token comes from the environment (or `--token-file`, a file
// readable by its owner only), never from the command line. Exits 0 only
// when the API answers 200 with every after count zero.
import { readFileSync, statSync } from 'node:fs';

const args = process.argv.slice(2);
const opt = (name) => {
	const i = args.indexOf(name);
	return i >= 0 ? args[i + 1] : undefined;
};
const api = opt('--api')?.replace(/\/$/, '');
const email = opt('--email')?.trim();
const tokenFile = opt('--token-file');
let token = process.env.KOFRA_OPERATOR_TOKEN;
if (tokenFile) {
	if ((statSync(tokenFile).mode & 0o077) !== 0) {
		console.error('--token-file must be readable by its owner only');
		process.exit(2);
	}
	token = readFileSync(tokenFile, 'utf8').trim();
}
if (
	!api ||
	!email ||
	!token ||
	(!/^https:\/\/[^/?#@]+$/.test(api) && !/^http:\/\/(localhost|127\.0\.0\.1)(:\d+)?$/.test(api))
) {
	console.error(
		'usage: --api <origin> --email <fixture address> [--token-file file] (or KOFRA_OPERATOR_TOKEN)'
	);
	process.exit(2);
}
// Printable ASCII only: a header value with a line break or other control
// character makes fetch throw an error that quotes the header.
if (!/^[\x21-\x7e]{1,512}$/.test(token)) {
	console.error('the operator token is not a printable ASCII token of at most 512 characters');
	process.exit(2);
}
if (!/@fixtures\.kofra\.invalid$/i.test(email)) {
	console.error('--email must be a release smoke fixture address (fixtures.kofra.invalid)');
	process.exit(2);
}

// The erase takes two requests: the first stops the fixture and answers
// 202 with `retry_after` (seconds); the second, after that wait, erases.
async function send() {
	try {
		return await fetch(`${api}/operator/v1/fixtures/erase`, {
			method: 'POST',
			headers: { Authorization: `Bearer ${token}`, 'Content-Type': 'application/json' },
			body: JSON.stringify({ email })
		});
	} catch {
		// Never the exception: its text can quote the request's headers.
		console.error('erase not sent: the API could not be reached');
		process.exit(1);
	}
}

// Waits out a drain or a revocation batch as the API asks, a bounded number
// of times: enough for a fixture's storage keys (at most 500, 100 per
// request), the keys its log names (100 per request) and a few drain
// restarts.
const ATTEMPTS = 40;
let res;
let body;
let request = '-';
for (let attempt = 0; attempt < ATTEMPTS; attempt++) {
	res = await send();
	body = await res.json().catch(() => null);
	request = res.headers.get('Kofra-Request-Id') ?? '-';
	if (res.status !== 202) break;
	if (attempt === 0)
		for (const { table, before } of body?.tables ?? [])
			console.log(`${table.padEnd(26)} at stop ${String(before).padStart(4)}`);
	const wait = Math.min(Math.max(Number(body?.retry_after) || 0, 0), 120);
	console.log(`${body?.status ?? 'waiting'} (request ${request}); next request in ${wait} s`);
	await new Promise((r) => setTimeout(r, wait * 1000 + 500));
}
if (!body?.tables || res.status === 202) {
	console.error(
		`erase refused: HTTP ${res.status} ${body?.error ?? body?.code ?? body?.status ?? ''} (request ${request})`
	);
	process.exit(1);
}
for (const { table, before, after } of body.tables)
	console.log(`${table.padEnd(26)} before ${String(before).padStart(4)}  after ${after}`);
const s = body.storage ?? {};
console.log(
	`storage: ${s.keys_revoked} key(s) revoked, ${s.keys_left} key(s) and ${s.buckets} bucket(s) left, ${s.tenants_retained} empty tenant(s) kept`
);
// Success is checked on the counts themselves, not only on the status.
const clean =
	res.status === 200 &&
	body.complete === true &&
	body.tables.length > 0 &&
	body.tables.every(({ after }) => after === 0) &&
	s.keys_left === 0 &&
	s.buckets === 0;
console.log(`HTTP ${res.status}, complete ${body.complete}, clean ${clean} (request ${request})`);
process.exit(clean ? 0 : 1);
