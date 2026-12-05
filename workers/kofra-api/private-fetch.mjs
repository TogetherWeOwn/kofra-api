// Local application code supplies these requests. A Dynamic Worker performs
// the fetch without retaining a native HTTP span from the parent invocation.
// The parent retains the RPC timing and outcome without the RPC arguments.
const outboundModule = `
import { WorkerEntrypoint } from 'cloudflare:workers';

export default class extends WorkerEntrypoint {
	async send(request) {
		try {
			const url = new URL(request.url);
			switch (url.origin) {
				case 'https://storage-mgmt.internal':
					return await this.env.STORAGE_MGMT.fetch(request, { redirect: 'manual' });
				case 'https://api.pwnedpasswords.com':
					if (request.method === 'GET' && /^\\/range\\/[A-F0-9]{5}$/.test(url.pathname))
						return await fetch(request, { redirect: 'manual' });
					break;
				case 'https://api.stripe.com':
					if (url.pathname.startsWith('/v1/'))
						return await fetch(request, { redirect: 'manual' });
					break;
				case 'https://api.cloudflare.com':
					if (
						request.method === 'POST' &&
						(url.pathname === '/client/v4/graphql' ||
							/^\\/client\\/v4\\/accounts\\/[a-f0-9]{32}\\/analytics_engine\\/sql$/.test(url.pathname))
					)
						return await fetch(request, { redirect: 'manual', signal: AbortSignal.timeout(15_000) });
					break;
				case 'https://challenges.cloudflare.com':
					if (request.method === 'POST' && url.pathname === '/turnstile/v0/siteverify')
						return await fetch(request, { redirect: 'manual' });
					break;
				default:
					if (
						url.origin === this.env.API_ORIGIN &&
						request.method === 'GET' &&
						(url.pathname === '/v1/buckets' || url.pathname === '/v1/tokens/verify')
					)
						return await fetch(request, { redirect: 'manual' });
			}
		} catch {
			throw new Error('Private outbound request failed');
		}
		throw new Error('Unsupported private outbound request');
	}
}
`;

export async function privateFetch(env, request) {
	if (!env.PRIVATE_FETCH) {
		// Local Worker configs have Traces off and use the local bindings.
		// A protected release never makes a direct request if isolation fails.
		if (env.KOFRA_ENV !== 'local') throw new Error('Private outbound binding unavailable');
		return new URL(request.url).origin === 'https://storage-mgmt.internal'
			? env.STORAGE_MGMT.fetch(request, { redirect: 'manual' })
			: fetch(request);
	}
	try {
		// A new deployed version may carry a different service binding target.
		const version = env.API_VERSION?.id;
		if (!version) throw new Error('Private outbound version unavailable');
		const worker = env.PRIVATE_FETCH.get(`kofra-api-outbound:${version}`, async () => ({
			compatibilityDate: '2026-11-19',
			mainModule: 'outbound.js',
			modules: { 'outbound.js': outboundModule },
			env: {
				API_ORIGIN: env.PUBLIC_API_HOST ? `https://${env.PUBLIC_API_HOST}` : '',
				...(env.STORAGE_MGMT && { STORAGE_MGMT: env.STORAGE_MGMT })
			}
		}));
		return await worker.getEntrypoint().send(request);
	} catch {
		throw new Error('Private outbound request failed');
	}
}
