// TEST SITE ONLY. A temporary management-plane fake for the staging dunning probe, so a
// billing-enabled staging release has a STORAGE_MGMT binding to render. It is the local e2e fake
// (e2e/storage.mjs) behind a named entrypoint. Its own secrets FIXTURE_TOKEN and FIXTURE_TOKEN_RW
// hold the API's two per-run storage service tokens.
// It holds no data beyond its isolate's memory and is deleted when the probe evidence is recorded.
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

// The public workers.dev URL serves nothing; only the service binding reaches the entrypoint.
export default {
	fetch() {
		return new Response(null, { status: 404 });
	}
};
