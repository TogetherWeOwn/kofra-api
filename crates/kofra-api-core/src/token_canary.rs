//! A release-only smoke exercise. No HTTP request dispatches this operation.

use crate::{
    Api,
    audit::{ActorType, AuditRecord, Outcome},
    idempotency::{Begin, Stored, TTL_MS},
    ids,
    ports::{
        AuditStore, Directory, Env, IdempotencyStore, MemberStatus, PortError, Ports, Storage,
        TokenRecord, WorkspaceState,
    },
    scope::{Role, Scope, ScopeSet},
    token,
};

/// A fixed subject and a one-shot release identifier supplied by the deployment.
pub struct Canary<'a> {
    pub workspace: &'a str,
    pub owner: &'a str,
    pub run: &'a str,
    pub until_ms: u64,
    /// Fresh fingerprint shared only by this deploy and its scheduled Worker.
    pub deployment: [u8; 32],
}

/// The two public HTTP checks, with revocation between them.
#[derive(Clone, Copy)]
pub enum Probe {
    ScopedRead,
    RevokedBearer,
}

const MAX_WINDOW_MS: u64 = 20 * 60 * 1000;
const TOKEN_LIFETIME_MS: u64 = 2 * 60 * 1000;

impl<P: Ports> Api<P> {
    /// Mint just one read-only product token, run the signed checks and revoke it.
    /// The caller must be the runtime's private scheduled release hook.
    /// The recorded completion has no response body or credential.
    pub async fn token_canary(
        &self,
        canary: &Canary<'_>,
        probe: impl AsyncFn(Probe, &str) -> bool,
    ) -> Result<Option<bool>, PortError> {
        let env = self.ports.env();
        let now = env.now_ms();
        if !(1..=MAX_WINDOW_MS).contains(&canary.until_ms.saturating_sub(now)) {
            return Ok(None);
        }
        let directory = self.ports.directory();
        let tenant_id = directory
            .workspace(canary.workspace)
            .await?
            .filter(|w| w.state == WorkspaceState::Active)
            .and_then(|w| w.tenant_id)
            .ok_or(PortError::Internal)?;
        let owner = directory.member(canary.workspace, canary.owner).await?;
        if !owner.is_some_and(|m| m.status == MemberStatus::Active && m.role == Role::Owner) {
            return Err(PortError::Internal);
        }

        let key = format!("release-token-canary:{}", canary.run);
        // A claim cannot be taken over while this release window exists, even
        // after a crash. A lost bearer expires without issuing a replacement.
        let claims = self.ports.idempotency();
        let Begin::Started { claimed_at_ms } = claims
            .begin(
                canary.workspace,
                &key,
                &canary.deployment,
                now,
                TTL_MS,
                TTL_MS,
            )
            .await?
        else {
            return Ok(None);
        };
        let tenant = self
            .ports
            .storage()
            .tenant(&tenant_id)
            .await
            .map_err(|_| PortError::Internal)?;
        if tenant.access == kofra_api_types::AccountAccess::None {
            return Err(PortError::Internal);
        }

        let mut random = [0; 10];
        env.fill_random(&mut random);
        let body = ids::body(now, random);
        let bearer = token::mint(&body, |buf| env.fill_random(buf));
        let record = TokenRecord {
            id: format!("tok_{body}"),
            workspace_id: canary.workspace.to_owned(),
            user_id: canary.owner.to_owned(),
            name: "Release token smoke".to_owned(),
            secret_hash: token::hash(&bearer),
            scopes: ScopeSet::of(&[Scope::BucketsRead]),
            buckets: Some(vec![format!("release-canary-{}", canary.run)]),
            allowed_ips: None,
            agent: true,
            created_at_ms: now,
            expires_at_ms: (now + TOKEN_LIFETIME_MS).min(canary.until_ms),
            last_used_at_ms: None,
            revoked_at_ms: None,
            idempotency_key: None,
            idempotency_fingerprint: None,
        };
        let audit = self.ports.audit();
        let create = self.canary_audit(canary, "tokens.create", &record.id);
        let revoke = self.canary_audit(canary, "tokens.revoke", &record.id);
        // Both intents must be durable before a credential can exist. A failed
        // or missing probe never prevents the exact-ID revocation.
        audit.begin(&create).await?;
        audit.begin(&revoke).await?;
        let inserted = directory
            .insert_token(&record)
            .await
            .is_ok_and(|r| r.is_none());
        let create_audited = audit
            .finish(
                canary.workspace,
                &create.id,
                if inserted {
                    Outcome::Succeeded
                } else {
                    Outcome::Failed
                },
                if inserted { 201 } else { 500 },
                None,
                None,
            )
            .await
            .is_ok();
        let scoped = inserted && probe(Probe::ScopedRead, &bearer).await;
        // An insert returning an error can still have committed on the server.
        let ours = inserted
            || directory.token(&record.id).await?.is_some_and(|token| {
                token.workspace_id == record.workspace_id && token.secret_hash == record.secret_hash
            });
        let revoked = ours
            && directory
                .revoke_token(canary.workspace, &record.id, env.now_ms())
                .await?;
        audit
            .finish(
                canary.workspace,
                &revoke.id,
                if revoked {
                    Outcome::Succeeded
                } else {
                    Outcome::Failed
                },
                if revoked { 204 } else { 500 },
                None,
                None,
            )
            .await?;
        let denied = revoked && probe(Probe::RevokedBearer, &bearer).await;
        let passed = create_audited && scoped && denied;
        claims
            .finish(
                canary.workspace,
                &key,
                &canary.deployment,
                claimed_at_ms,
                &Stored {
                    status: if passed { 204 } else { 500 },
                    headers: Vec::new(),
                    body: Vec::new(),
                },
            )
            .await?;
        Ok(Some(passed))
    }

    fn canary_audit(&self, canary: &Canary<'_>, operation: &str, target: &str) -> AuditRecord {
        let env = self.ports.env();
        let now = env.now_ms();
        let make_id = |prefix| {
            let mut random = [0; 10];
            env.fill_random(&mut random);
            ids::make(prefix, now, random)
        };
        AuditRecord {
            id: make_id("aud"),
            workspace_id: canary.workspace.to_owned(),
            created_at_ms: now,
            actor_type: ActorType::Agent,
            actor_id: Some(canary.owner.to_owned()),
            credential_id: None,
            operation: operation.to_owned(),
            target: Some(target.to_owned()),
            dry_run: false,
            outcome: Outcome::Pending,
            status: None,
            code: None,
            request_id: make_id("req"),
            ip: None,
            user_agent: Some(format!("release-token-canary:{}", canary.run)),
        }
    }
}
