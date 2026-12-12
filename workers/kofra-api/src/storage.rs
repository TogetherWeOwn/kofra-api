use kofra_account::ports::{CreateTenant, Tenancy, TenancyError};
use kofra_api_core::{
    memory::Memory,
    ports::{Acting, ObjectPage, Page, Reach, Storage, StorageError, Tenant},
};
use kofra_api_types as t;
use kofra_storage_mgmt::{
    Method, MgmtStorage, MgmtTenancy, Pager, Request as MgmtRequest, Response as MgmtResponse,
    Tokens, Transport, TransportError,
};
use worker::js_sys::{Uint8Array, futures::JsFuture};

use crate::env::WorkerEnv;

pub const RETRY_AFTER_SECS: u32 = 3600;

pub type Mgmt = MgmtStorage<ServiceTransport, WorkerEnv>;

pub enum StoragePlane {
    Stub(Box<StubStorage>),
    Mgmt(Mgmt),
}

macro_rules! plane {
    ($self:expr, $p:ident => $e:expr) => {
        match $self {
            StoragePlane::Stub($p) => $e,
            StoragePlane::Mgmt($p) => $e,
        }
    };
}

impl StoragePlane {
    pub fn stub(now_ms: u64) -> Self {
        Self::Stub(Box::new(StubStorage::new(now_ms)))
    }

    pub fn mgmt(env: worker::Env, tokens: Tokens, s3_endpoint: &str) -> Self {
        Self::Mgmt(MgmtStorage::new(
            ServiceTransport { env },
            WorkerEnv,
            tokens,
            s3_endpoint,
        ))
    }

    pub fn as_mgmt(&self) -> Option<&Mgmt> {
        match self {
            Self::Stub(_) => None,
            Self::Mgmt(m) => Some(m),
        }
    }
}

pub const MAX_ANSWER_BYTES: usize = 8 * 1024 * 1024;

/// The base URL of requests over the service binding. A service binding
/// ignores the host; only the path and query reach the plane.
const BINDING_ORIGIN: &str = "https://storage-mgmt.internal";

pub struct ServiceTransport {
    env: worker::Env,
}

impl Transport for ServiceTransport {
    async fn send(&self, req: &MgmtRequest) -> Result<MgmtResponse, TransportError> {
        // The initial release does not serve these routes. Keep them off
        // the binding and report unavailability through the normal mapping.
        if req.is_deferred() {
            return Ok(MgmtResponse {
                status: 503,
                retry_after: Some(RETRY_AFTER_SECS.to_string()),
                body: Vec::new(),
            });
        }
        let headers = worker::Headers::new();
        for (name, value) in &req.headers {
            headers
                .set(name, value)
                .map_err(|_| TransportError::Local)?;
        }
        let mut init = worker::RequestInit::new();
        init.with_method(match req.method {
            Method::Get => worker::Method::Get,
            Method::Post => worker::Method::Post,
            Method::Patch => worker::Method::Patch,
            Method::Delete => worker::Method::Delete,
        })
        .with_headers(headers);
        if let Some(body) = &req.body {
            init.with_body(Some(
                worker::js_sys::Uint8Array::from(body.as_slice()).into(),
            ));
        }
        let request =
            worker::Request::new_with_init(&format!("{BINDING_ORIGIN}{}", req.path), &init)
                .map_err(|_| TransportError::Local)?;
        let resp = crate::private_fetch::send_raw(&self.env, &request)
            .await
            .map_err(|_| TransportError::Unreachable)?;
        let retry_after = resp.headers().get("Retry-After").ok().flatten();
        let body = if resp.body().is_some() {
            // The adapter needs contiguous bytes to parse JSON. Let the runtime
            // collect the stream, then copy it into Wasm once.
            let buffer = resp
                .array_buffer()
                .map_err(|_| TransportError::Unreachable)?;
            let buffer = JsFuture::from(buffer)
                .await
                .map_err(|_| TransportError::Unreachable)?;
            let bytes = Uint8Array::new(&buffer);
            if bytes.length() as usize > MAX_ANSWER_BYTES {
                return Err(TransportError::Local);
            }
            bytes.to_vec()
        } else {
            Vec::new()
        };
        Ok(MgmtResponse {
            status: resp.status(),
            retry_after,
            body,
        })
    }
}

pub struct StubStorage {
    reads: Memory,
}

impl StubStorage {
    pub fn new(now_ms: u64) -> Self {
        Self {
            reads: Memory::new(now_ms),
        }
    }

    fn read(&self, tenant: &str) -> &kofra_api_core::memory::MemoryStorage {
        self.reads.storage.add_tenant(tenant);
        &self.reads.storage
    }
}

fn not_yet<T>() -> Result<T, StorageError> {
    Err(StorageError::Unavailable {
        retry_after: RETRY_AFTER_SECS,
    })
}

impl Storage for StoragePlane {
    async fn tenant(&self, tenant: &str) -> Result<Tenant, StorageError> {
        plane!(self, p => p.tenant(tenant).await)
    }

    async fn tenant_reach(&self, tenant: &str) -> Result<Reach, StorageError> {
        plane!(self, p => p.tenant_reach(tenant).await)
    }

    async fn erase_smoke_tenant(
        &self,
        workspace: &str,
        tenant: Option<&str>,
    ) -> Result<Option<u8>, StorageError> {
        plane!(self, p => p.erase_smoke_tenant(workspace, tenant).await)
    }

    async fn delete_tenant(&self, acting: Acting<'_>) -> Result<t::Deletion, StorageError> {
        plane!(self, p => p.delete_tenant(acting).await)
    }

    async fn restore_tenant(
        &self,
        acting: Acting<'_>,
        deletion_seq: u64,
    ) -> Result<(), StorageError> {
        plane!(self, p => p.restore_tenant(acting, deletion_seq).await)
    }

    async fn buckets(
        &self,
        tenant: &str,
        after: Option<&str>,
        limit: usize,
    ) -> Result<Page<t::Bucket>, StorageError> {
        plane!(self, p => p.buckets(tenant, after, limit).await)
    }

    async fn bucket(&self, tenant: &str, name: &str) -> Result<t::Bucket, StorageError> {
        plane!(self, p => p.bucket(tenant, name).await)
    }

    async fn create_bucket(
        &self,
        acting: Acting<'_>,
        name: &str,
    ) -> Result<t::Bucket, StorageError> {
        plane!(self, p => p.create_bucket(acting, name).await)
    }

    async fn delete_bucket(&self, acting: Acting<'_>, name: &str) -> Result<(), StorageError> {
        plane!(self, p => p.delete_bucket(acting, name).await)
    }

    async fn keys(
        &self,
        tenant: &str,
        after: Option<&str>,
        limit: usize,
    ) -> Result<Page<t::AccessKey>, StorageError> {
        plane!(self, p => p.keys(tenant, after, limit).await)
    }

    async fn unrevoked_key_ids(
        &self,
        tenant: &str,
        after: Option<&str>,
        limit: usize,
    ) -> Result<Page<String>, StorageError> {
        plane!(self, p => p.unrevoked_key_ids(tenant, after, limit).await)
    }

    async fn key(&self, tenant: &str, id: &str) -> Result<t::AccessKey, StorageError> {
        plane!(self, p => p.key(tenant, id).await)
    }

    async fn create_key(
        &self,
        acting: Acting<'_>,
        name: Option<&str>,
        grants: &[t::GrantInput],
    ) -> Result<t::AccessKeyCreated, StorageError> {
        plane!(self, p => p.create_key(acting, name, grants).await)
    }

    async fn update_key(
        &self,
        acting: Acting<'_>,
        id: &str,
        name: Option<&str>,
        grants: Option<&[t::GrantInput]>,
    ) -> Result<t::AccessKey, StorageError> {
        plane!(self, p => p.update_key(acting, id, name, grants).await)
    }

    async fn revoke_key(&self, acting: Acting<'_>, id: &str) -> Result<(), StorageError> {
        plane!(self, p => p.revoke_key(acting, id).await)
    }

    async fn usage(&self, tenant: &str) -> Result<t::Usage, StorageError> {
        plane!(self, p => p.usage(tenant).await)
    }

    async fn usage_days(
        &self,
        tenant: &str,
        after_day: Option<&str>,
        after: Option<&str>,
        limit: usize,
    ) -> Result<Page<t::UsageDay>, StorageError> {
        plane!(self, p => p.usage_days(tenant, after_day, after, limit).await)
    }

    async fn usage_buckets(
        &self,
        tenant: &str,
        after: Option<&str>,
        limit: usize,
    ) -> Result<Page<t::BucketUsage>, StorageError> {
        plane!(self, p => p.usage_buckets(tenant, after, limit).await)
    }

    async fn events(
        &self,
        tenant: &str,
        after: Option<&str>,
        limit: usize,
    ) -> Result<(Vec<t::Event>, String), StorageError> {
        plane!(self, p => p.events(tenant, after, limit).await)
    }

    async fn objects(
        &self,
        acting: Acting<'_>,
        bucket: &str,
        prefix: Option<&str>,
        delimiter: Option<&str>,
        after: Option<&str>,
        limit: usize,
    ) -> Result<ObjectPage, StorageError> {
        plane!(self, p => p.objects(acting, bucket, prefix, delimiter, after, limit).await)
    }

    async fn presign(
        &self,
        acting: Acting<'_>,
        request: &t::PresignRequest,
    ) -> Result<t::PresignedUrl, StorageError> {
        plane!(self, p => p.presign(acting, request).await)
    }

    async fn presign_write(
        &self,
        acting: Acting<'_>,
        request: &t::PresignWriteRequest,
    ) -> Result<t::PresignedWriteUrl, StorageError> {
        plane!(self, p => p.presign_write(acting, request).await)
    }
}

impl Storage for StubStorage {
    async fn tenant(&self, tenant: &str) -> Result<Tenant, StorageError> {
        self.read(tenant).tenant(tenant).await
    }

    async fn tenant_reach(&self, tenant: &str) -> Result<Reach, StorageError> {
        self.read(tenant).tenant_reach(tenant).await
    }

    async fn delete_tenant(&self, _acting: Acting<'_>) -> Result<t::Deletion, StorageError> {
        not_yet()
    }

    async fn restore_tenant(
        &self,
        _acting: Acting<'_>,
        _deletion_seq: u64,
    ) -> Result<(), StorageError> {
        not_yet()
    }

    async fn buckets(
        &self,
        tenant: &str,
        after: Option<&str>,
        limit: usize,
    ) -> Result<Page<t::Bucket>, StorageError> {
        self.read(tenant).buckets(tenant, after, limit).await
    }

    async fn bucket(&self, tenant: &str, name: &str) -> Result<t::Bucket, StorageError> {
        self.read(tenant).bucket(tenant, name).await
    }

    async fn create_bucket(
        &self,
        _acting: Acting<'_>,
        _name: &str,
    ) -> Result<t::Bucket, StorageError> {
        not_yet()
    }

    async fn delete_bucket(&self, _acting: Acting<'_>, _name: &str) -> Result<(), StorageError> {
        not_yet()
    }

    async fn keys(
        &self,
        tenant: &str,
        after: Option<&str>,
        limit: usize,
    ) -> Result<Page<t::AccessKey>, StorageError> {
        self.read(tenant).keys(tenant, after, limit).await
    }

    async fn key(&self, tenant: &str, id: &str) -> Result<t::AccessKey, StorageError> {
        self.read(tenant).key(tenant, id).await
    }

    async fn create_key(
        &self,
        _acting: Acting<'_>,
        _name: Option<&str>,
        _grants: &[t::GrantInput],
    ) -> Result<t::AccessKeyCreated, StorageError> {
        not_yet()
    }

    async fn update_key(
        &self,
        _acting: Acting<'_>,
        _id: &str,
        _name: Option<&str>,
        _grants: Option<&[t::GrantInput]>,
    ) -> Result<t::AccessKey, StorageError> {
        not_yet()
    }

    async fn revoke_key(&self, _acting: Acting<'_>, _id: &str) -> Result<(), StorageError> {
        not_yet()
    }

    async fn usage(&self, tenant: &str) -> Result<t::Usage, StorageError> {
        self.read(tenant).usage(tenant).await
    }

    async fn usage_days(
        &self,
        tenant: &str,
        after_day: Option<&str>,
        after: Option<&str>,
        limit: usize,
    ) -> Result<Page<t::UsageDay>, StorageError> {
        self.read(tenant)
            .usage_days(tenant, after_day, after, limit)
            .await
    }

    async fn usage_buckets(
        &self,
        tenant: &str,
        after: Option<&str>,
        limit: usize,
    ) -> Result<Page<t::BucketUsage>, StorageError> {
        self.read(tenant).usage_buckets(tenant, after, limit).await
    }

    async fn events(
        &self,
        tenant: &str,
        after: Option<&str>,
        limit: usize,
    ) -> Result<(Vec<t::Event>, String), StorageError> {
        self.read(tenant).events(tenant, after, limit).await
    }

    async fn objects(
        &self,
        acting: Acting<'_>,
        bucket: &str,
        prefix: Option<&str>,
        delimiter: Option<&str>,
        after: Option<&str>,
        limit: usize,
    ) -> Result<ObjectPage, StorageError> {
        self.read(acting.tenant)
            .objects(acting, bucket, prefix, delimiter, after, limit)
            .await
    }

    async fn presign(
        &self,
        _acting: Acting<'_>,
        _request: &t::PresignRequest,
    ) -> Result<t::PresignedUrl, StorageError> {
        not_yet()
    }

    async fn presign_write(
        &self,
        _acting: Acting<'_>,
        _request: &t::PresignWriteRequest,
    ) -> Result<t::PresignedWriteUrl, StorageError> {
        not_yet()
    }
}

pub enum TenancyPlane {
    Off,
    Mgmt(MgmtTenancy<ServiceTransport, LogPager>),
}

impl TenancyPlane {
    pub fn mgmt(env: worker::Env, tokens: Tokens) -> Self {
        Self::Mgmt(MgmtTenancy::new(ServiceTransport { env }, tokens, LogPager))
    }
}

pub struct LogPager;

impl Pager for LogPager {
    fn page(&self, call: &'static str, what: &str) {
        worker::console_error!("page: tenancy {call} {what}");
    }
}

impl Tenancy for TenancyPlane {
    async fn create_tenant(&self, req: &CreateTenant) -> Result<String, TenancyError> {
        match self {
            Self::Off => Err(TenancyError::Retry),
            Self::Mgmt(mgmt) => mgmt.create_tenant(req).await,
        }
    }
}

#[cfg(test)]
mod tests {
    use kofra_api_core::ports::Storage;
    use pollster::block_on;

    use super::*;

    #[test]
    fn disabled_management_leaves_provisioning_pending() {
        let req = CreateTenant {
            external_ref: "ws_x".into(),
            idempotency_key: "ws_x".into(),
            smoke_fixture: false,
            plan: "free".into(),
            jurisdiction: "us".into(),
        };
        let off = TenancyPlane::Off;
        assert_eq!(block_on(off.create_tenant(&req)), Err(TenancyError::Retry));
    }

    #[test]
    fn reads_are_an_empty_active_tenant_and_writes_wait() {
        let s = StoragePlane::stub(1_795_082_400_000);
        let tenant = block_on(s.tenant("t_1")).unwrap();
        assert_eq!(tenant.state, t::AccountState::Active);
        assert!(
            block_on(s.buckets("t_1", None, 10))
                .unwrap()
                .items
                .is_empty()
        );
        assert_eq!(block_on(s.usage("t_1")).unwrap().stored_bytes, 0);
        let acting = Acting {
            tenant: "t_1",
            principal: "usr_1",
            idempotency_key: None,
            confirmation: None,
        };
        let wait = Some(StorageError::Unavailable {
            retry_after: RETRY_AFTER_SECS,
        });
        assert_eq!(block_on(s.create_bucket(acting, "photos")).err(), wait);
        assert_eq!(block_on(s.delete_bucket(acting, "photos")).err(), wait);
        assert_eq!(block_on(s.create_key(acting, None, &[])).err(), wait);
        assert_eq!(
            block_on(s.update_key(acting, "key_1", None, None)).err(),
            wait
        );
        assert_eq!(block_on(s.revoke_key(acting, "key_1")).err(), wait);
        assert_eq!(block_on(s.delete_tenant(acting)).err(), wait);
        assert_eq!(block_on(s.restore_tenant(acting, 1)).err(), wait);
        let presign: t::PresignRequest = serde_json::from_value(
            serde_json::json!({"bucket": "photos", "key": "a.txt", "method": "GET"}),
        )
        .unwrap();
        assert_eq!(block_on(s.presign(acting, &presign)).err(), wait);
        assert!(
            block_on(s.buckets("t_1", None, 10))
                .unwrap()
                .items
                .is_empty()
        );
    }
}
