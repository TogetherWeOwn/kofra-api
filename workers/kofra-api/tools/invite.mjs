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
const consoleOrigin = args.includes('--console')
	? (opt('--console') ?? '').replace(/\/$/, '')
	: undefined;
const origin = /^https:\/\/[^/?#@\s]+$|^http:\/\/(localhost|127\.0\.0\.1)(:\d+)?$/;
const usage =
	'usage: --api <url> (--email <address> | --smoke [--email <address>]) --out <file> [--ttl-minutes n] [--token-file file] [--console <origin>]';
if (!api || !out || (!smoke && !email) || (ttl !== undefined && !/^[1-9][0-9]{0,5}$/.test(ttl))) {
	console.error(usage);
	process.exit(2);
}
if (!origin.test(api)) {
	console.error('--api must be the API origin');
	process.exit(2);
}
if (smoke && email !== undefined && !/@fixtures\.kofra\.invalid$/i.test(email)) {
	console.error('a smoke invite is for an address in fixtures.kofra.invalid');
	process.exit(2);
}
const parsesAsOrigin = (value) => {
	try {
		return new URL(value).origin === value;
	} catch {
		return false;
	}
};
if (!parsesAsOrigin(api)) {
	console.error('--api must be the API origin');
	process.exit(2);
}
if (
	consoleOrigin !== undefined &&
	(!origin.test(consoleOrigin) || !parsesAsOrigin(consoleOrigin))
) {
	console.error('--console must be the console origin');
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
const knownCodes = new Set([
	'unauthenticated',
	'not_found',
	'method_not_allowed',
	'validation_failed',
	'payload_too_large',
	'service_unavailable',
	'internal_error'
]);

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
		const code = knownCodes.has(body?.code) ? ` ${body.code}` : '';
		throw new Error(`invite refused: HTTP ${response.status}${code}`);
	}
	minted = wellFormed(body);
	if (!minted) throw new Error('invite refused: the answer was not a well-formed invite');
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
	`invite ${minted.id} written to ${file}; expires ${minted.expires}` +
		(smoke ? `; fixture ${minted.email}` : '') +
		(!smoke && !minted.id.startsWith('inv_conf_')
			? '; this API still mails a confirmation link after sign-up'
			: '')
);

function wellFormed(body) {
	if (typeof body !== 'object' || body === null || body.smoke !== smoke) return null;
	const id = body.id;
	if (
		typeof id !== 'string' ||
		!new RegExp(`^${smoke ? 'inv_smoke_' : 'inv_(?:conf_)?'}[0-9a-hjkmnp-tv-z]{26}$`).test(id)
	)
		return null;
	const at = body.expires_at_ms;
	if (!Number.isSafeInteger(at) || at <= Date.now() || at > Date.now() + 31 * 86_400_000)
		return null;
	let link;
	try {
		link = new URL(body.url);
	} catch {
		return null;
	}
	const invite = link.searchParams.get('invite') ?? '';
	if (
		typeof body.url !== 'string' ||
		!origin.test(link.origin) ||
		(consoleOrigin !== undefined && link.origin !== new URL(consoleOrigin).origin) ||
		link.pathname !== '/signup' ||
		[...link.searchParams.keys()].join() !== 'invite' ||
		!/^[A-Za-z0-9_-]{43}$/.test(invite) ||
		link.username ||
		link.password ||
		link.hash
	)
		return null;
	let address;
	if (smoke) {
		address = body.email;
		const expected =
			email !== undefined
				? address === email.toLowerCase()
				: /^smoke-[0-9a-f]{16}@fixtures\.kofra\.invalid$/.test(address);
		if (typeof address !== 'string' || !expected) return null;
	}
	return {
		id,
		email: address,
		url: `${link.origin}/signup?invite=${invite}`,
		expires: new Date(at).toISOString()
	};
}
