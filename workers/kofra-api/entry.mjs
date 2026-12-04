// The Worker's entry points around the Rust build (build/index.js, made by
// worker-build).
//
// - default: the public hostname. The token API and staging Stripe webhook.
// - Console: a named entry point with no route, reached only by the
//   console's service binding (`entrypoint = "Console"`). The Rust handler
//   gets an environment with a function under KOFRA_CONSOLE_INGRESS. No
//   variable, secret or binding can hold a function, so no configuration
//   can make a public request look like a console one.
import { WorkerEntrypoint } from 'cloudflare:workers';
import Api from './build/index.js';
import { collect, serveCostReport } from './cost-telemetry/runtime.mjs';
import { privateFetch } from './private-fetch.mjs';
import { countError, served } from './request-log.mjs';

const MARK = 'KOFRA_CONSOLE_INGRESS';
const PRIVATE_FETCH = 'KOFRA_PRIVATE_FETCH';
function consoleIngress() {}

function apiEnvironment(env, console = false) {
	return new Proxy(env, {
		get(target, key) {
			if (console && key === MARK) return consoleIngress;
			if (key === PRIVATE_FETCH) return (request) => privateFetch(target, request);
			return Reflect.get(target, key);
		},
		has: (target, key) => (console && key === MARK) || Reflect.has(target, key)
	});
}

const HTTP_METHODS = new Set(['GET', 'HEAD', 'POST', 'PUT', 'PATCH', 'DELETE', 'OPTIONS']);

function scrubIngressSpan(ctx, method, route = 'unrouted') {
	const rootSpan = ctx.tracing?.getActiveSpan();
	// Overwrite the native HTTP attributes before dispatch. Workers also
	// derives its transaction name from the URL, so use a fixed URL and path.
	rootSpan?.setAttributes({
		'http.route': route,
		'http.request.method': HTTP_METHODS.has(method) ? method : 'OTHER',
		'cloudflare.asn': 0,
		'geo.timezone': '',
		'geo.continent.code': '',
		'geo.country.code': '',
		'geo.locality.name': '',
		'geo.locality.region': '',
		'url.full': 'https://redacted.example.invalid/redacted',
		'url.path': '/redacted',
		'url.query': '',
		'server.address': '',
		'http.request.header.accept': '',
		'http.request.header.accept-encoding': '',
		'http.request.header.accept-language': '',
		'http.request.header.content-length': '',
		'http.request.header.content-type': '',
		'user_agent.original': '',
		'user_agent.os.name': '',
		'user_agent.os.version': '',
		'user_agent.browser.name': '',
		'user_agent.browser.major_version': '',
		'user_agent.browser.version': '',
		'user_agent.engine.name': '',
		'user_agent.engine.version': '',
		'user_agent.device.type': '',
		'user_agent.device.vendor': '',
		'user_agent.device.model': ''
	});
	return rootSpan;
}

export default class extends WorkerEntrypoint {
	fetch(request) {
		const rootSpan = scrubIngressSpan(this.ctx, request.method);
		const { KOFRA_ENV: stage, PUBLIC_API_HOST: host } = this.env;
		const handle = () => {
			// Wrangler leaves an existing custom domain attached when a deploy
			// omits it. The release can still close HTTP ingress in one deployment.
			if (
				(stage === 'production' || stage === 'staging') &&
				(!host || new URL(request.url).hostname !== host)
			) {
				return new Response(null, { status: 404, headers: { 'Cache-Control': 'no-store' } });
			}
			return new Api(this.ctx, apiEnvironment(this.env)).fetch(request);
		};
		return served(request, 'public', handle, { errors: this.env.WORKER_ERRORS, rootSpan });
	}

	async scheduled(event) {
		try {
			await new Api(this.ctx, apiEnvironment(this.env)).scheduled(event);
			await collect(event.scheduledTime, this.env, (url, init) =>
				privateFetch(this.env, new Request(url, init))
			);
		} catch {
			countError(this.env.WORKER_ERRORS, 'scheduled', 'scheduled', 'thrown', 500);
			throw new Error('Scheduled invocation failed');
		}
	}
}

// Only an explicit private service binding can reach this operator report.
export class CostTelemetry extends WorkerEntrypoint {
	async fetch(request) {
		scrubIngressSpan(this.ctx, request.method, 'cost_report');
		const response = await serveCostReport(request, this.env);
		if (response.status >= 400)
			countError(
				this.env.WORKER_ERRORS,
				'cost_report',
				'cost_report',
				`http_${response.status}`,
				response.status
			);
		return response;
	}
}

export class Console extends WorkerEntrypoint {
	fetch(request) {
		const rootSpan = scrubIngressSpan(this.ctx, request.method);
		const env = apiEnvironment(this.env, true);
		// Constructed through the build's class wrapper, so a module that
		// must be re-instantiated after a fatal error is, as for the default
		// entry point.
		return served(request, 'console', () => new Api(this.ctx, env).fetch(request), {
			errors: this.env.WORKER_ERRORS,
			rootSpan
		});
	}
}

// The mail content service validates its signed subject and checks mailbox
// ownership. This private binding only reads that subject's account-wide epoch.
export class CredentialEpoch extends WorkerEntrypoint {
	async credentialEpoch(sub) {
		if (typeof sub !== 'string' || sub.length !== 30 || !/^usr_[0-9a-hjkmnp-tv-z]{26}$/.test(sub))
			return null;

		try {
			const epoch = await this.env.DB.prepare('SELECT epoch FROM account_users WHERE id = ?1')
				.bind(sub)
				.first('epoch');
			return Number.isSafeInteger(epoch) && epoch >= 0 ? epoch : null;
		} catch {
			// A failed lookup must refuse access without exposing backend errors.
			countError(this.env.WORKER_ERRORS, 'credential_epoch', 'credential_epoch', 'thrown', 500);
			return null;
		}
	}
}
