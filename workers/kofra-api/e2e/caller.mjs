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
			await env.DB.prepare(
				'INSERT INTO account_invites (id, token_hash, email_key, created_at, expires_at) VALUES (?1, ?2, ?3, ?4, ?5)'
			)
				.bind(
					`inv_conf_${crypto.randomUUID().replaceAll('-', '')}`,
					hash.buffer,
					email.trim().toLowerCase(),
					now,
					now + 7 * 86_400_000
				)
				.run();
			return Response.json({ token });
		}
		if (url.pathname === '/__test/cleanup' && request.method === 'POST') {
			const { run } = await request.json();
			if (!/^[a-f0-9]{8}$/.test(run)) return new Response('bad run', { status: 400 });
			for (const like of [`%+${run}@example.com`, `%-${run}@fixtures.kofra.invalid`])
				await cleanup(env, like);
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

async function cleanup(env, like) {
	const mine = 'SELECT id FROM account_users WHERE email_key LIKE ?1';
	const { results } = await env.DB.prepare(
		`SELECT DISTINCT workspace_id AS id FROM api_members WHERE user_id IN (${mine})`
	)
		.bind(like)
		.all();
	const ids = JSON.stringify(results.map((r) => r.id));
	const inWs = 'IN (SELECT value FROM json_each(?2))';
	await env.DB.batch(
		[
			`DELETE FROM api_tokens WHERE workspace_id ${inWs}`,
			`DELETE FROM api_audit WHERE workspace_id ${inWs}`,
			`DELETE FROM api_idempotency WHERE workspace_id ${inWs}`,
			`DELETE FROM api_deletion_requests WHERE workspace_id ${inWs}`,
			`DELETE FROM account_provisioning WHERE workspace_id ${inWs}`,
			`DELETE FROM api_members WHERE workspace_id ${inWs}`,
			`DELETE FROM api_workspaces WHERE id ${inWs}`,
			`DELETE FROM account_users WHERE id IN (${mine})`,
			'DELETE FROM account_invites WHERE email_key LIKE ?1',
			'DELETE FROM account_mail_outbox WHERE to_addr LIKE ?1'
		].map((sql) =>
			// Every statement binds both values; the ones that do not use ?2
			// name it in a no-op so the bound count matches.
			env.DB.prepare(sql.includes('?2') ? `${sql} AND ?1 = ?1` : `${sql} AND ?2 = ?2`).bind(
				like,
				ids
			)
		)
	);
}
