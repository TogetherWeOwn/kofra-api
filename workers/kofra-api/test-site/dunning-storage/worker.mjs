import { WorkerEntrypoint } from 'cloudflare:workers';
import { storageFake } from '../../e2e/storage.mjs';

const hexKey = /^[a-f0-9]{64}$/;
let handler;

export class DunningStorage extends WorkerEntrypoint {
	fetch(request) {
		const { FIXTURE_TOKEN: standard, FIXTURE_TOKEN_RW: confirmed } = this.env;
		if (!hexKey.test(standard ?? '') || !hexKey.test(confirmed ?? '') || standard === confirmed)
			return new Response(null, { status: 503 });
		handler ??= storageFake({ standard, confirmed });
		return handler(request);
	}
}

export default {
	fetch() {
		return new Response(null, { status: 404 });
	}
};
