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

let res;
try {
	res = await fetch(`${api}/operator/v1/fixtures/erase`, {
		method: 'POST',
		headers: { Authorization: `Bearer ${token}`, 'Content-Type': 'application/json' },
		body: JSON.stringify({ email })
	});
} catch {
	// Never the exception: its text can quote the request's headers.
	console.error('erase not sent: the API could not be reached');
	process.exit(1);
}
const body = await res.json().catch(() => null);
const request = res.headers.get('Kofra-Request-Id') ?? '-';
if (!body?.tables) {
	console.error(
		`erase refused: HTTP ${res.status} ${body?.error ?? body?.code ?? ''} (request ${request})`
	);
	process.exit(1);
}
for (const { table, before, after } of body.tables)
	console.log(`${table.padEnd(26)} before ${String(before).padStart(4)}  after ${after}`);
const s = body.storage;
console.log(
	`storage: ${s.keys_revoked} key(s) revoked, ${s.buckets} bucket(s), ${s.tenants_retained} empty tenant(s) left in place`
);
console.log(`HTTP ${res.status}, complete ${body.complete} (request ${request})`);
process.exit(res.status === 200 && body.complete === true ? 0 : 1);
