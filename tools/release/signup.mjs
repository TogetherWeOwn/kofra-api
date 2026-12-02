import { readFileSync, readdirSync } from 'node:fs';
import { join } from 'node:path';

// Release settings for sign-up. Unset, sign-up stays invite-only. Open
// sign-up needs its abuse controls (a Turnstile site key and secret, a daily
// cap) and the self-serve path, whose console form sends the challenge.
// The console treats a site key over 100 characters as unset.
const siteKey = /^[0-9]x[A-Za-z0-9_-]{20,98}$/;
const secretKey = /^[0-9]x[A-Za-z0-9_-]{20,126}$/;
const dailyCap = /^(?:[1-9][0-9]{0,3}|10000)$/;

export function signupConfig(env, { selfServe }) {
	const mode = env.SIGNUP_MODE ?? '';
	if (!/^(?:invite|open)?$/.test(mode)) throw new Error('Invalid setting SIGNUP_MODE');
	if (mode !== 'open') return null;
	if (!selfServe) throw new Error('SIGNUP_MODE=open requires SELF_SERVE_ENABLED');
	const read = (name, pattern) => {
		const value = env[name] ?? '';
		if (!pattern.test(value)) throw new Error(`Invalid setting ${name}`);
		return value;
	};
	const open = {
		siteKey: read('TURNSTILE_SITE_KEY', siteKey),
		secret: read('TURNSTILE_SECRET', secretKey),
		dailyCap: read('SIGNUP_DAILY_CAP', dailyCap)
	};
	// Cloudflare's published test keys pass every token without an action:
	// open sign-up would then refuse every challenge.
	for (const [name, value] of [
		['TURNSTILE_SITE_KEY', open.siteKey],
		['TURNSTILE_SECRET', open.secret]
	])
		if (/^[0-9]x0{20,}[A-Z]{2}$/.test(value)) throw new Error(`Invalid setting ${name}`);
	if (open.siteKey === open.secret)
		throw new Error('The Turnstile site key and secret must differ');
	return open;
}

/**
 * Whether the console bundle in `dir` has the open sign-up form: its Turnstile widget for the
 * `signup` action. Open mode is never released with a console that cannot send the challenge.
 */
export function consoleHasOpenSignup(dir) {
	const files = [];
	const walk = (d) => {
		for (const entry of readdirSync(d, { withFileTypes: true })) {
			const p = join(d, entry.name);
			if (entry.isDirectory()) walk(p);
			else if (/\.(?:js|mjs)$/.test(entry.name)) files.push(p);
		}
	};
	walk(dir);
	return files.some((file) => {
		const text = readFileSync(file, 'utf8');
		return text.includes('cf-turnstile') && text.includes('data-action="signup"');
	});
}
