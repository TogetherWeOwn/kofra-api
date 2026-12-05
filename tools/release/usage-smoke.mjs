import { readFile } from 'node:fs/promises';
import { pathToFileURL } from 'node:url';

const SESSION_COOKIE = '__Host-kofra_session';
const USAGE = { path: '/usage', marker: '>Stored now<' };

class SmokeError extends Error {}

function expectStatus(response, expected, step) {
	if (response.status !== expected) {
		throw new SmokeError(`${step} returned HTTP ${response.status}, expected ${expected}`);
	}
}

function smokePages(additionalPages) {
	const paths = new Set([USAGE.path]);
	if (!Array.isArray(additionalPages) || additionalPages.length > 10) {
		throw new SmokeError('The console smoke page list is invalid');
	}
	for (const page of additionalPages) {
		if (
			!page ||
			typeof page.path !== 'string' ||
			!/^\/(?:[a-z][a-z-]*(?:\/[a-z][a-z-]*)*)?$/.test(page.path) ||
			paths.has(page.path) ||
			typeof page.marker !== 'string' ||
			!page.marker.trim() ||
			page.marker.length > 200
		) {
			throw new SmokeError('The console smoke page list is invalid');
		}
		paths.add(page.path);
	}
	return [USAGE, ...additionalPages];
}

function consoleOrigin(value) {
	const origin = URL.parse(value ?? '')?.origin;
	if (!origin?.startsWith('https://') || value.replace(/\/$/, '') !== origin) {
		throw new SmokeError('The console smoke requires an HTTPS origin');
	}
	return origin;
}

export async function checkSignedInUsage(settings, fetch = globalThis.fetch, additionalPages = []) {
	const pages = smokePages(additionalPages);
	const origin = consoleOrigin(settings.CONSOLE_ORIGIN);
	const headers = new Headers({
		'CF-Access-Client-Id': settings.CONSOLE_SMOKE_ACCESS_ID,
		'CF-Access-Client-Secret': settings.CONSOLE_SMOKE_ACCESS_SECRET,
		accept: 'text/html',
		origin
	});
	const request = (path, form) =>
		fetch(new URL(path, origin), {
			headers: new Headers(headers),
			method: form ? 'POST' : 'GET',
			body: form ? new URLSearchParams(form) : undefined,
			redirect: 'manual',
			signal: AbortSignal.timeout(15_000)
		});
	const endSession = async () => {
		const signOut = await request('/sign-out');
		expectStatus(signOut, 200, 'Console sign-out page');
		const csrf = /name="_csrf"\s+value="([A-Za-z0-9_-]+)"/.exec(await signOut.text())?.[1];
		if (!csrf) throw new SmokeError('The console sign-out form is missing its CSRF token');
		expectStatus(await request('/sign-out', { _csrf: csrf }), 303, 'Console sign-out');
	};

	const signInStarted = performance.now();
	const signIn = await request('/sign-in?next=%2Fusage', {
		email: settings.CONSOLE_SMOKE_EMAIL,
		password: settings.CONSOLE_SMOKE_PASSWORD
	});
	const signInHeadersMs = Math.round(performance.now() - signInStarted);
	const session = signIn.headers
		.getSetCookie()
		.map((cookie) => cookie.split(';', 1)[0])
		.find((cookie) => cookie.startsWith(`${SESSION_COOKIE}=`));
	if (session) headers.set('cookie', session);
	try {
		expectStatus(signIn, 303, 'Console sign-in');
		if (!session || signIn.headers.get('location') !== '/usage') {
			throw new SmokeError('The console smoke account did not complete sign-in');
		}
		console.log(`Console smoke sign-in headers_ms=${signInHeadersMs}`);
		for (const { path, marker } of pages) {
			const started = performance.now();
			const response = await request(path);
			const headersMs = Math.round(performance.now() - started);
			expectStatus(response, 200, `Signed-in ${path}`);
			const html = await response.text();
			const bodyCompleteMs = Math.round(performance.now() - started);
			if (!html.includes(marker)) {
				const content = path === USAGE.path ? 'workspace usage' : 'the expected page content';
				throw new SmokeError(`Signed-in ${path} did not render ${content}`);
			}
			console.log(
				`Console smoke page=${path} headers_ms=${headersMs} body_complete_ms=${bodyCompleteMs}`
			);
		}
	} catch (error) {
		if (session) await endSession().catch(() => undefined);
		throw error;
	}
	await endSession();
	return pages.map(({ path }) => path);
}

async function main(settings, checkConfig) {
	const pages = settings.CONSOLE_SMOKE_PAGES_FILE
		? JSON.parse(await readFile(settings.CONSOLE_SMOKE_PAGES_FILE, 'utf8'))
		: [];
	if (settings.CONSOLE_SMOKE_PAGES_FILE && !pages?.length) {
		throw new SmokeError('The console smoke page list is empty');
	}
	smokePages(pages);
	const credentials = [
		settings.CONSOLE_SMOKE_EMAIL,
		settings.CONSOLE_SMOKE_PASSWORD,
		settings.CONSOLE_SMOKE_ACCESS_ID,
		settings.CONSOLE_SMOKE_ACCESS_SECRET
	];
	if (credentials.every((value) => !value)) {
		if (settings.CONSOLE_SMOKE_REQUIRED === 'true') {
			throw new SmokeError('The required console smoke fixture is not configured');
		}
		if (!checkConfig) {
			console.warn(
				'::warning::Signed-in /usage smoke skipped because its fixture is not configured'
			);
		}
		return;
	}
	if (credentials.some((value) => !value)) {
		throw new SmokeError('The console smoke fixture is only partially configured');
	}
	if (checkConfig) {
		consoleOrigin(settings.CONSOLE_ORIGIN);
		return;
	}
	for (const path of await checkSignedInUsage(settings, globalThis.fetch, pages)) {
		console.log(`Signed-in ${path} returned HTTP 200 and rendered the expected content.`);
	}
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
	try {
		await main(process.env, process.argv[2] === '--check-config');
	} catch (error) {
		// Network and URL errors can contain private addresses and request details.
		console.error(error instanceof SmokeError ? error.message : 'Console usage smoke failed');
		process.exitCode = 1;
	}
}
