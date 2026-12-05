// Local-only service binding fake. The response shapes follow the wire examples
// in crates/mgmt-types/src/examples.rs. No S3 traffic is handled here.
import { fixtureTokens } from './tests/storage-tokens.mjs';

const tenants = new Map();
const smokeRef = /^smoke-ws_[0-9abcdefghjkmnpqrstvwxyz]{26}$/;
const smokeLimits = {
	storage_bytes: 1,
	upload_24h_bytes: 0,
	download_allowance_bytes: 0,
	active_keys: 0
};
let nextTenant = 0n;
const firstTenant = 0x1a2b3c4d5e6f7a8bn;
const bucketId = 'b_00aa11bb22cc33dd';
let nextKey = 1;
const json = (body, status = 200) => Response.json(body, { status });
const refusal = (status, code) => json({ code }, status);
const missing = () => refusal(404, 'not_found');
const page = (items) => json({ items, next: null });

/**
 * The fake management plane, checking the two service tokens it is given. The test-site fixture
 * (test-site/dunning-storage) reuses it with per-run tokens.
 */
export function storageFake(tokens) {
	return async function fetch(request) {
		const url = new URL(request.url);
		const { method, headers } = request;
		if (method === 'POST' && /^\/v1\/tenants\/t_[0-9a-f]{16}\/principals$/.test(url.pathname)) {
			return missing();
		}
		const opening = method === 'POST' && url.pathname === '/v1/tenants';
		const erasing = method === 'POST' && url.pathname === '/v1/smoke-tenants/erase';
		const creatingKey =
			method === 'POST' && /^\/v1\/tenants\/t_[0-9a-f]{16}\/keys$/.test(url.pathname);
		const keyBody = creatingKey ? await request.json() : null;
		const confirmed = opening || erasing || keyBody?.grants?.some((grant) => grant.access === 'rw');
		const expected = confirmed ? tokens.confirmed : tokens.standard;
		if (headers.get('Authorization') !== `Bearer ${expected}`) {
			return refusal(403, 'insufficient_scope');
		}
		if (erasing) {
			const body = await request.json();
			if (!smokeRef.test(body.external_ref) || headers.get('Idempotency-Key') !== body.external_ref)
				return refusal(400, 'bad_request');
			const id = `t_smoke_${body.external_ref.slice('smoke-ws_'.length)}`;
			return json({ before: Number(tenants.delete(id)), after: 0 });
		}
		if (opening) {
			const body = await request.json();
			const smoke = smokeRef.test(body.external_ref);
			const fieldsValid = smoke
				? Object.keys(body).join() === 'external_ref,limits' &&
					JSON.stringify(body.limits) === JSON.stringify(smokeLimits)
				: Object.keys(body).join() === 'external_ref' && /^ws_[a-z0-9]+$/.test(body.external_ref);
			if (
				!fieldsValid ||
				headers.get('Idempotency-Key') !== body.external_ref ||
				headers.has('Kofra-Acting-Owner-Ref')
			)
				return refusal(400, 'bad_request');
			const existing = [...tenants.values()].find((t) => t.ref === body.external_ref);
			if (existing) return json(existing.wire);
			const id = smoke
				? `t_smoke_${body.external_ref.slice('smoke-ws_'.length)}`
				: `t_${(firstTenant + nextTenant++).toString(16)}`;
			const wire = {
				id,
				state: 'active',
				access: smoke ? 'read_only' : 'full',
				created_at_ms: 1763800000000,
				limits: smoke
					? smokeLimits
					: {
							storage_bytes: 10737418240,
							upload_24h_bytes: null,
							download_allowance_bytes: null,
							active_keys: 20
						},
				suspension: null,
				deletion: null
			};
			tenants.set(id, { ref: body.external_ref, wire });
			return json(wire, 201);
		}

		const match =
			/^\/v1\/tenants\/(t_(?:[0-9a-f]{16}|smoke_[0-9abcdefghjkmnpqrstvwxyz]{26}))(\/.*)?$/.exec(
				url.pathname
			);
		if (!match) return missing();
		const tenant = tenants.get(match[1]);
		if (!tenant) return refusal(404, 'tenant_not_found');
		if (tenant.wire.access === 'read_only' && method !== 'GET')
			return refusal(409, 'tenant_read_only');
		const route = match[2] ?? '';
		if (method === 'GET' && !route) return json(tenant.wire);
		if (method === 'GET' && route === '/buckets') {
			const names = url.searchParams.getAll('name');
			const b = tenant.bucket;
			return page(b && (!names.length || names.includes(b.name)) ? [b] : []);
		}
		if (method === 'GET' && route === '/keys') return page(tenant.key ? [tenant.key] : []);
		if (method === 'GET' && route === '/usage') {
			// A newly provisioned tenant has no measured usage or allowances yet.
			if (!tenant.bucket) {
				return json({
					as_of_ms: 1763856000000,
					stored_bytes: 0,
					object_count: 0,
					storage_limit_bytes: null,
					upload_24h: null,
					downloads: null,
					open_uploads: null
				});
			}
			return json({
				as_of_ms: 1763856000000,
				stored_bytes: 4096,
				object_count: 1,
				storage_limit_bytes: tenant.wire.limits.storage_bytes,
				upload_24h: null,
				downloads: { period_start_ms: 1761955200000, allowance_bytes: null, used_bytes: 2048 },
				open_uploads: null
			});
		}
		if (method === 'GET' && route === '/usage/days') {
			if (
				url.searchParams.get('after_day') !== '2025-11-21' ||
				url.searchParams.get('limit') !== '10'
			)
				return refusal(400, 'bad_request');
			return page([
				{
					day: '2025-11-22',
					status: 'final',
					peak_stored_bytes: 0,
					uploaded_bytes: 0,
					downloaded_bytes: 2048,
					requests_approx: 3
				}
			]);
		}
		if (method === 'POST' && route === '/objects/list') {
			const { bucket_id, prefix } = await request.json();
			if (bucket_id !== tenant.bucket?.id) return refusal(404, 'bucket_not_found');
			if (prefix === 'busy')
				return new Response(null, { status: 503, headers: { 'Retry-After': '11' } });
			const bytes = new TextEncoder().encode(
				JSON.stringify({
					objects: [{ key: 'été.jpg', size_bytes: 4096, last_modified_ms: 1763856000000 }],
					prefixes: [],
					next: null
				})
			);
			// Split inside the first é to exercise reassembly before decoding.
			const split = bytes.indexOf(0xc3) + 1;
			const stream = new ReadableStream({
				start(controller) {
					controller.enqueue(bytes.subarray(0, split));
					controller.enqueue(bytes.subarray(split));
					controller.close();
				}
			});
			return new Response(stream, { headers: { 'Content-Type': 'application/json' } });
		}
		if (
			method !== 'GET' &&
			(!/^usr_[a-z0-9]+$/.test(headers.get('Kofra-Acting-Owner-Ref') ?? '') ||
				!headers.has('Idempotency-Key'))
		)
			return refusal(400, 'bad_request');

		if (method === 'POST' && route === '/buckets') {
			const { name } = await request.json();
			if (tenant.bucket) return refusal(409, 'bucket_already_exists');
			tenant.bucket = {
				id: bucketId,
				name,
				created_at_ms: 1763800200000,
				stored_bytes: 0,
				object_count: 0
			};
			return json(tenant.bucket, 201);
		}
		if (creatingKey) {
			const body = keyBody;
			if (
				body.kind !== 's3' ||
				body.grants?.length !== 1 ||
				body.grants[0].bucket_id !== tenant.bucket?.id ||
				!['ro', 'rw'].includes(body.grants[0].access)
			) {
				return refusal(400, 'bad_request');
			}
			tenant.key = {
				id: `VKEXAMPLE${String(nextKey++).padStart(7, '0')}`,
				kind: 's3',
				name: body.name,
				status: 'active',
				grants: [{ ...body.grants[0], bucket_name: tenant.bucket.name }],
				created_at_ms: 1763800300000,
				last_used_at_ms: null,
				seq: 12
			};
			return json(
				{ ...tenant.key, secret_access_key: 'example-secret-not-real-xxxxxxxxxxxxxxxx' },
				201
			);
		}
		if (tenant.key && route === `/keys/${tenant.key.id}`) {
			if (method === 'GET') return json(tenant.key);
			if (method === 'DELETE') {
				delete tenant.key;
				return new Response(null, { status: 204 });
			}
		}
		return missing();
	};
}

export default { fetch: storageFake(fixtureTokens) };
