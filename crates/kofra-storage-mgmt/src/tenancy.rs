use kofra_account::ports::{CreateTenant, Tenancy, TenancyError};
use mgmt_types::{
    codes::TenancyMapping,
    headers,
    ids::{SMOKE_TENANT_ID_PREFIX, valid_external_ref, valid_tenant_id},
    paths, wire as w,
};

use crate::{
    answer,
    codes::{Refusal, tenancy_refusal},
    tokens::Tokens,
    transport::{Method, Request, Transport, TransportError},
};

pub trait Pager {
    fn page(&self, call: &'static str, what: &str);
}

/// - No `limits`: a new tenant gets the plane's free allowance, which is the
///   sign-up plan.
/// - No `jurisdiction`: the plane serves only "no jurisdiction" for now, and
///   any value it does not serve is refused.
/// - No `rate_class`: the plane defines none yet, and refuses one that is
///   sent.
pub fn create_body(external_ref: &str) -> w::TenantCreate {
    w::TenantCreate {
        external_ref: external_ref.to_owned(),
        jurisdiction: None,
        limits: None,
        rate_class: None,
    }
}

pub struct MgmtTenancy<T, P> {
    transport: T,
    tokens: Tokens,
    pager: P,
}

impl<T: Transport, P: Pager> MgmtTenancy<T, P> {
    pub fn new(transport: T, tokens: Tokens, pager: P) -> Self {
        Self {
            transport,
            tokens,
            pager,
        }
    }

    async fn send<X: serde::de::DeserializeOwned + serde::Serialize>(
        &self,
        call: &'static str,
        path: String,
        key: &str,
        body: Vec<u8>,
    ) -> Result<X, TenancyError> {
        let token = self.tokens.token(self.tokens.signup_pass());
        let req = Request {
            method: Method::Post,
            path,
            headers: vec![
                (headers::AUTHORIZATION, format!("Bearer {token}")),
                (headers::IDEMPOTENCY_KEY, key.to_owned()),
                ("Content-Type", headers::JSON.to_owned()),
            ],
            body: Some(body),
        };
        let r = match self.transport.send(&req).await {
            Ok(r) => r,
            Err(TransportError::Unreachable) => return Err(TenancyError::Retry),
            Err(TransportError::Local) => {
                self.pager.page(call, "transport_fault");
                return Err(TenancyError::Retry);
            }
        };
        if (200..300).contains(&r.status) {
            return answer::read(&r.body).map_err(|_| {
                self.pager.page(call, "unreadable_answer");
                TenancyError::Retry
            });
        }
        let code = crate::codes::error_body(&r).map(|b| b.code);
        match tenancy_refusal(&r) {
            Refusal::Tenancy(TenancyMapping::Gone) => Err(TenancyError::Gone),
            Refusal::Tenancy(TenancyMapping::Retry) => Err(TenancyError::Retry),
            _ => {
                let what = code
                    .as_deref()
                    .filter(|c| {
                        c.len() <= 64 && c.bytes().all(|b| b.is_ascii_lowercase() || b == b'_')
                    })
                    .unwrap_or("no_code");
                self.pager.page(call, what);
                Err(TenancyError::Retry)
            }
        }
    }

    fn fault(&self, call: &'static str, what: &str) -> TenancyError {
        self.pager.page(call, what);
        TenancyError::Retry
    }
}

pub(crate) fn smoke_tenant_ref(workspace: &str) -> Option<String> {
    let reference = format!("smoke-{workspace}");
    mgmt_types::ids::valid_smoke_tenant_ref(&reference).then_some(reference)
}

pub(crate) fn smoke_tenant_id(workspace: &str) -> Option<String> {
    let suffix = workspace.strip_prefix("ws_")?;
    let id = format!("{SMOKE_TENANT_ID_PREFIX}{suffix}");
    mgmt_types::ids::valid_smoke_tenant_id(&id).then_some(id)
}

impl<T: Transport, P: Pager> Tenancy for MgmtTenancy<T, P> {
    async fn create_tenant(&self, req: &CreateTenant) -> Result<String, TenancyError> {
        const CALL: &str = "create_tenant";
        if !valid_external_ref(&req.external_ref) || req.idempotency_key != req.external_ref {
            return Err(self.fault(CALL, "bad_external_ref"));
        }
        let (body, expected) = if req.smoke_fixture {
            let reference = smoke_tenant_ref(&req.external_ref)
                .ok_or_else(|| self.fault(CALL, "bad_smoke_ref"))?;
            let expected = smoke_tenant_id(&req.external_ref)
                .ok_or_else(|| self.fault(CALL, "bad_smoke_ref"))?;
            let mut body = create_body(&reference);
            body.limits = Some(w::SMOKE_TENANT_LIMITS);
            (body, Some(expected))
        } else {
            (create_body(&req.external_ref), None)
        };
        let encoded = serde_json::to_vec(&body).map_err(|_| self.fault(CALL, "unserializable"))?;
        let tenant: w::Tenant = self
            .send(CALL, paths::tenants(), &body.external_ref, encoded)
            .await?;
        match expected {
            Some(id)
                if tenant.id == id
                    && tenant.state == w::TenantState::Active
                    && tenant.access == w::TenantAccess::ReadOnly
                    && tenant.limits == w::SMOKE_TENANT_LIMITS.into() => {}
            Some(_) => return Err(self.fault(CALL, "bad_smoke_tenant_answer")),
            None if valid_tenant_id(&tenant.id) => {}
            None => return Err(self.fault(CALL, "bad_tenant_id")),
        }
        Ok(tenant.id)
    }
}
