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
import { countError, served } from './request-log.mjs';

const MARK = 'KOFRA_CONSOLE_INGRESS';
function consoleIngress() {}

export default class extends WorkerEntrypoint {
	fetch(request) {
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
			return new Api(this.ctx, this.env).fetch(request);
		};
		return served(request, 'public', handle, { errors: this.env.WORKER_ERRORS });
	}

	async scheduled(event) {
		try {
			await new Api(this.ctx, this.env).scheduled(event);
			await collect(event.scheduledTime, this.env);
		} catch {
			countError(this.env.WORKER_ERRORS, 'scheduled', 'scheduled', 'thrown', 500);
			throw new Error('Scheduled invocation failed');
		}
	}
}

// Only an explicit private service binding can reach this operator report.
export class CostTelemetry extends WorkerEntrypoint {
	async fetch(request) {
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
		const env = new Proxy(this.env, {
			get: (target, key) => (key === MARK ? consoleIngress : Reflect.get(target, key)),
			has: (target, key) => key === MARK || Reflect.has(target, key)
		});
		// Constructed through the build's class wrapper, so a module that
		// must be re-instantiated after a fatal error is, as for the default
		// entry point.
		return served(request, 'console', () => new Api(this.ctx, env).fetch(request), {
			errors: this.env.WORKER_ERRORS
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
