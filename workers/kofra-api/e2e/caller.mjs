export default {
	async fetch(request, env) {
		const url = new URL(request.url);
		if (url.pathname === '/__test/ready' && request.method === 'GET') {
			if (!env.KOFRA_E2E_READY_TOKEN) return new Response('not configured', { status: 404 });
			const probe = await env.PUBLIC.fetch(new Request(new URL('/', url), { method: 'GET' }));
			return Response.json({
				ready_token: env.KOFRA_E2E_READY_TOKEN,
				public_status: probe.status
			});
		}
		if (url.pathname === '/__test/outbox') {
			const row = await env.DB.prepare(
				'SELECT text_body FROM account_mail_outbox WHERE to_addr = ?1 ORDER BY id DESC LIMIT 1'
			)
				.bind(url.searchParams.get('to') ?? '')
				.first();
			return row ? Response.json({ text: row.text_body }) : new Response('none', { status: 404 });
		}
		if (url.pathname === '/__test/notices') {
			const row = await env.DB.prepare(
				`SELECT count(*) AS pending FROM account_event_notices n
				 JOIN account_security_events e ON e.id = n.event_id
				 JOIN account_users u ON u.id = e.user_id WHERE u.email_key = ?1`
			)
				.bind(url.searchParams.get('to') ?? '')
				.first();
			return Response.json(row);
		}
		if (url.pathname === '/__test/audit') {
			const row = await env.DB.prepare(
				`SELECT workspace_id, actor_type, actor_id, credential_id, operation, outcome, status,
				        request_id, ip, user_agent
				 FROM api_audit WHERE workspace_id = '_operator' AND target = ?1`
			)
				.bind(url.searchParams.get('target') ?? '')
				.first();
			return row ? Response.json(row) : new Response('none', { status: 404 });
		}
		if (url.pathname === '/__test/invite' && request.method === 'POST') {
			const { email } = await request.json();
			const bytes = crypto.getRandomValues(new Uint8Array(32));
			const token = btoa(String.fromCharCode(...bytes))
				.replaceAll('+', '-')
				.replaceAll('/', '_')
				.replace(/=+$/, '');
			const hash = new Uint8Array(
				await crypto.subtle.digest('SHA-256', new TextEncoder().encode(token))
			);
			const now = Date.now();
			const id = `inv_conf_${crypto.randomUUID().replaceAll('-', '')}`;
			await env.DB.prepare(
				'INSERT INTO account_invites (id, token_hash, email_key, created_at, expires_at) VALUES (?1, ?2, ?3, ?4, ?5)'
			)
				.bind(id, hash.buffer, email.trim().toLowerCase(), now, now + 7 * 86_400_000)
				.run();
			return Response.json({ id, token });
		}
		if (url.pathname === '/__test/cleanup' && request.method === 'POST') {
			if (!env.KOFRA_E2E_CLEANUP_TOKEN) return new Response('not configured', { status: 404 });
			if (!bearerMatch(request, env.KOFRA_E2E_CLEANUP_TOKEN))
				return new Response('unauthorized', { status: 401 });
			let body;
			try {
				body = await request.json();
			} catch {
				return new Response('bad payload', { status: 400 });
			}
			const targets = parseCleanupTargets(body);
			if (!targets) return new Response('bad targets', { status: 400 });
			await cleanup(env, targets);
			return new Response(null, { status: 204 });
		}
		if (url.pathname.startsWith('/public/')) {
			const to = new URL(url);
			to.pathname = url.pathname.slice('/public'.length);
			return env.PUBLIC.fetch(new Request(to, request));
		}
		const costReport = '/__test/cost-report';
		if (url.pathname === costReport || url.pathname.startsWith(`${costReport}/`)) {
			url.pathname = `/internal/cost/v1/report${url.pathname.slice(costReport.length)}`;
			return env.COST_TELEMETRY.fetch(new Request(url, request));
		}
		return env.CONSOLE.fetch(request);
	}
};

const EXACT_EMAIL = /^[^%\s@]+@[^%\s@]+$/;
const EXACT_USER_ID = /^usr_[0-7][0-9a-hjkmnp-tv-z]{25}$/;
const EXACT_WORKSPACE_ID = /^ws_[0-9a-hjkmnp-tv-z]{26}$/;
const EXACT_INVITE_ID = /^inv_[a-z0-9_]{1,64}$/;
const CLEANUP_KEYS = new Set(['emails', 'user_ids', 'workspace_ids', 'invite_ids']);

function bearerMatch(request, expected) {
	const auth = request.headers.get('Authorization');
	if (!auth?.startsWith('Bearer ')) return false;
	const enc = new TextEncoder();
	const a = enc.encode(auth.slice('Bearer '.length));
	const b = enc.encode(expected);
	if (a.length !== b.length) return false;
	let diff = 0;
	for (let i = 0; i < a.length; i++) diff |= a[i] ^ b[i];
	return diff === 0;
}

function exactList(value, pattern, normalize = (v) => v) {
	if (!Array.isArray(value)) return null;
	const out = [];
	for (const entry of value) {
		if (typeof entry !== 'string') return null;
		const item = normalize(entry);
		if (!pattern.test(item)) return null;
		out.push(item);
	}
	return [...new Set(out)];
}

function parseCleanupTargets(body) {
	if (!body || typeof body !== 'object' || Array.isArray(body)) return null;
	for (const key of Object.keys(body)) if (!CLEANUP_KEYS.has(key)) return null;
	const emails = exactList(body.emails, EXACT_EMAIL, (s) => s.trim().toLowerCase());
	const userIds = exactList(body.user_ids, EXACT_USER_ID);
	const workspaceIds = exactList(body.workspace_ids, EXACT_WORKSPACE_ID);
	const inviteIds = exactList(body.invite_ids, EXACT_INVITE_ID);
	if (!emails || !userIds || !workspaceIds || !inviteIds) return null;
	return { emails, userIds, workspaceIds, inviteIds };
}

async function cleanup(env, { emails, userIds, workspaceIds, inviteIds }) {
	if (
		emails.length === 0 &&
		userIds.length === 0 &&
		workspaceIds.length === 0 &&
		inviteIds.length === 0
	)
		return;
	const emailsJson = JSON.stringify(emails);
	const userIdsJson = JSON.stringify(userIds);
	const { results: userRows } = await env.DB.prepare(
		`SELECT id FROM account_users
		 WHERE id IN (SELECT value FROM json_each(?1))
		    OR email_key IN (SELECT value FROM json_each(?2))`
	)
		.bind(userIdsJson, emailsJson)
		.all();
	const exactUsers = [...new Set([...userIds, ...userRows.map((r) => r.id)])];
	const exactUsersJson = JSON.stringify(exactUsers);
	const { results: memberWsRows } = await env.DB.prepare(
		`SELECT DISTINCT workspace_id AS id FROM api_members
		 WHERE user_id IN (SELECT value FROM json_each(?1))`
	)
		.bind(exactUsersJson)
		.all();
	const exactWorkspaces = [...new Set([...workspaceIds, ...memberWsRows.map((r) => r.id)])];
	const exactWorkspacesJson = JSON.stringify(exactWorkspaces);
	const inviteIdsJson = JSON.stringify(inviteIds);
	const in1 = 'IN (SELECT value FROM json_each(?1))';
	const in2 = 'IN (SELECT value FROM json_each(?2))';
	await env.DB.batch([
		env.DB.prepare(`DELETE FROM api_tokens WHERE workspace_id ${in1}`).bind(exactWorkspacesJson),
		env.DB.prepare(`DELETE FROM api_audit WHERE workspace_id ${in1}`).bind(exactWorkspacesJson),
		env.DB.prepare(`DELETE FROM api_idempotency WHERE workspace_id ${in1}`).bind(
			exactWorkspacesJson
		),
		env.DB.prepare(`DELETE FROM api_deletion_requests WHERE workspace_id ${in1}`).bind(
			exactWorkspacesJson
		),
		env.DB.prepare(`DELETE FROM account_provisioning WHERE workspace_id ${in1}`).bind(
			exactWorkspacesJson
		),
		env.DB.prepare(`DELETE FROM api_members WHERE workspace_id ${in1} OR user_id ${in2}`).bind(
			exactWorkspacesJson,
			exactUsersJson
		),
		env.DB.prepare(`DELETE FROM api_workspaces WHERE id ${in1}`).bind(exactWorkspacesJson),
		env.DB.prepare(`DELETE FROM account_users WHERE id ${in1}`).bind(exactUsersJson),
		env.DB.prepare(`DELETE FROM account_invites WHERE id ${in1} OR email_key ${in2}`).bind(
			inviteIdsJson,
			emailsJson
		),
		env.DB.prepare(`DELETE FROM account_mail_outbox WHERE to_addr ${in1}`).bind(emailsJson)
	]);
}
