import { pathToFileURL } from 'node:url';

const SESSION_COOKIE = '__Host-kofra_session';

class SmokeError extends Error {}

function expectStatus(response, expected, step) {
	if (response.status !== expected) {
		throw new SmokeError(`${step} returned HTTP ${response.status}, expected ${expected}`);
	}
}

export async function checkSignedInUsage(settings, fetch = globalThis.fetch) {
	const origin = new URL(settings.CONSOLE_ORIGIN).origin;
	if (!origin.startsWith('https://') || settings.CONSOLE_ORIGIN.replace(/\/$/, '') !== origin) {
		throw new SmokeError('The console smoke requires an HTTPS origin');
	}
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

	const signIn = await request('/sign-in?next=%2Fusage', {
		email: settings.CONSOLE_SMOKE_EMAIL,
		password: settings.CONSOLE_SMOKE_PASSWORD
	});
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
		const usage = await request('/usage');
		expectStatus(usage, 200, 'Signed-in /usage');
		if (!(await usage.text()).includes('>Stored now<')) {
			throw new SmokeError('Signed-in /usage did not render workspace usage');
		}
	} catch (error) {
		if (session) await endSession().catch(() => undefined);
		throw error;
	}
	await endSession();
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
	const settings = process.env;
	const credentials = [
		settings.CONSOLE_SMOKE_EMAIL,
		settings.CONSOLE_SMOKE_PASSWORD,
		settings.CONSOLE_SMOKE_ACCESS_ID,
		settings.CONSOLE_SMOKE_ACCESS_SECRET
	];
	if (credentials.every((value) => !value)) {
		console.warn('::warning::Signed-in /usage smoke skipped because its fixture is not configured');
	} else if (credentials.some((value) => !value)) {
		console.error('The console smoke fixture is only partially configured');
		process.exitCode = 1;
	} else {
		try {
			await checkSignedInUsage(settings);
			console.log('Signed-in /usage returned HTTP 200 and rendered workspace usage.');
		} catch (error) {
			// Network and URL errors can contain private addresses and request details.
			console.error(error instanceof SmokeError ? error.message : 'Console usage smoke failed');
			process.exitCode = 1;
		}
	}
}
