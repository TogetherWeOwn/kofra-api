// OPERATOR SCRIPT: mints a single-use sign-up invite through the API's
// operator interface (`POST /operator/v1/invites`), which stores the
// invite and its audit row. No database access or Cloudflare credentials.
//
//   KOFRA_OPERATOR_TOKEN=... node tools/invite.mjs --api https://api.example.com \
//     (--email <address> | --smoke [--email <fixture address>]) --out <file> \
//     [--ttl-minutes <n>] [--console <console origin the link must use>]
//
// The operator token comes from the environment (or `--token-file`, a file
// readable by its owner only), never from the command line. The link is
// written to a new file readable by its owner only (mode 0600), never to the
// terminal or a log. `--smoke` mints an invite for a release smoke fixture
// (an address in the reserved fixture domain, generated when none is given):
// the account it creates is verified at once, gets no mail, cannot issue
// upload keys and is never billed. Prints the invite ID, its expiry and, for
// a smoke invite only, the fixture's synthetic address.
import { closeSync, openSync, readFileSync, rmSync, statSync, writeSync } from 'node:fs';
import path from 'node:path';

const args = process.argv.slice(2);
const opt = (name) => {
	const i = args.indexOf(name);
	return i >= 0 ? args[i + 1] : undefined;
};
const api = opt('--api')?.replace(/\/$/, '');
const email = opt('--email')?.trim();
const smoke = args.includes('--smoke');
const out = opt('--out');
const ttl = opt('--ttl-minutes');
const tokenFile = opt('--token-file');
// The console origin the link must point at, when given.
const consoleOrigin = opt('--console')?.replace(/\/$/, '');
const usage =
	'usage: --api <url> (--email <address> | --smoke [--email <address>]) --out <file> [--ttl-minutes n] [--token-file file] [--console <origin>]';
if (!api || !out || (!smoke && !email) || (ttl !== undefined && !/^[1-9][0-9]{0,5}$/.test(ttl))) {
	console.error(usage);
	process.exit(2);
}
if (!/^https:\/\/[^/?#@]+$/.test(api) && !/^http:\/\/(localhost|127\.0\.0\.1)(:\d+)?$/.test(api)) {
	console.error('--api must be the API origin');
	process.exit(2);
}
let token = process.env.KOFRA_OPERATOR_TOKEN;
if (tokenFile) {
	if ((statSync(tokenFile).mode & 0o077) !== 0) {
		console.error('--token-file must be readable by its owner only');
		process.exit(2);
	}
	token = readFileSync(tokenFile, 'utf8').trim();
}
if (!token) {
	console.error('set KOFRA_OPERATOR_TOKEN or pass --token-file');
	process.exit(2);
}
// Checked before it goes into a header: a malformed value would otherwise
// reach an error message that quotes the header.
if (!/^[A-Za-z0-9._~+/=-]{1,512}$/.test(token)) {
	console.error('the operator token is malformed');
	process.exit(2);
}
// Problem codes the operator interface answers with; anything else is not
// repeated, so no unexpected text from the network reaches the terminal.
const knownCodes = new Set([
	'unauthenticated',
	'not_found',
	'method_not_allowed',
	'validation_failed',
	'payload_too_large',
	'service_unavailable',
	'internal_error'
]);

// The link's file first: new (never an existing file or a link to one),
// readable by its owner only. Removed again if the mint fails.
const file = path.resolve(out);
const fd = openSync(file, 'wx', 0o600);
let minted;
let response;
try {
	response = await fetch(`${api}/operator/v1/invites`, {
		method: 'POST',
		headers: { Authorization: `Bearer ${token}`, 'Content-Type': 'application/json' },
		body: JSON.stringify({
			smoke,
			...(email && { email }),
			...(ttl && { ttl_minutes: Number(ttl) })
		}),
		redirect: 'error',
		signal: AbortSignal.timeout(20_000)
	});
	const body = await response.json().catch(() => ({}));
	if (response.status !== 201) {
		const code = knownCodes.has(body.code) ? ` ${body.code}` : '';
		throw new Error(`invite refused: HTTP ${response.status}${code}`);
	}
	// Only a well-formed answer is used, so nothing unexpected (a link or a
	// token in another field) reaches the terminal.
	const prefix = body.smoke === true ? 'inv_smoke_' : 'inv_';
	if (
		!new RegExp(`^${prefix}[0-9a-hjkmnp-tv-z]{26}$`).test(body.id) ||
		body.smoke !== smoke ||
		!Number.isSafeInteger(body.expires_at_ms) ||
		typeof body.url !== 'string' ||
		!/^https?:\/\/[^/?#@\s]+\/signup\?invite=[A-Za-z0-9_-]{43}$/.test(body.url) ||
		(consoleOrigin && !body.url.startsWith(`${consoleOrigin}/signup?invite=`)) ||
		(smoke && !/^smoke[A-Za-z0-9.+-]{0,57}@fixtures\.kofra\.invalid$/.test(body.email))
	) {
		throw new Error('invite refused: the answer was not a well-formed invite');
	}
	minted = body;
} catch (e) {
	closeSync(fd);
	rmSync(file);
	// A fixed message: transport errors can quote the request's headers.
	console.error(response ? e.message : 'invite request failed: the API could not be reached');
	process.exit(1);
}
writeSync(fd, `${minted.url}\n`);
closeSync(fd);
console.log(
	`invite ${minted.id} written to ${file}; expires ${new Date(minted.expires_at_ms).toISOString()}` +
		(minted.smoke ? `; fixture ${minted.email}` : '')
);
