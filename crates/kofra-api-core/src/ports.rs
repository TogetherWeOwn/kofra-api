//! The traits use `async fn` without a `Send` bound: the Workers runtime runs
//! one request on one thread, and its bindings are not `Send`.

#![allow(async_fn_in_trait)]

use kofra_api_types as t;

use crate::{
    audit::{AuditFilter, AuditRecord, Outcome},
    cidr::IpRange,
    idempotency::{Begin, Stored},
    ratelimit::{Decision, Policy},
    scope::{Role, ScopeSet},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PortError {
    /// Temporarily unavailable: answered as `503` with `Retry-After`.
    Unavailable { retry_after: u32 },
    /// Anything else: answered as `500 internal_error`.
    Internal,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorkspaceState {
    /// Created; its storage tenant is not created yet (sign-up step 4 of the
    /// tenancy design). Storage operations answer `service_unavailable`.
    SettingUp,
    Active,
    /// Closed for good: every credential of it is refused.
    Closed,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspaceRecord {
    pub id: String,
    pub tenant_id: Option<String>,
    pub state: WorkspaceState,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MemberStatus {
    Active,
    /// Removed or suspended: every credential of the member is refused.
    Disabled,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemberRecord {
    pub workspace_id: String,
    pub user_id: String,
    pub role: Role,
    pub status: MemberStatus,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Membership {
    pub workspace: Option<WorkspaceRecord>,
    pub member: Option<MemberRecord>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TokenRecord {
    pub id: String,
    pub workspace_id: String,
    pub user_id: String,
    pub name: String,
    pub secret_hash: [u8; 32],
    pub scopes: ScopeSet,
    pub buckets: Option<Vec<String>>,
    pub allowed_ips: Option<Vec<IpRange>>,
    pub agent: bool,
    pub created_at_ms: u64,
    pub expires_at_ms: u64,
    pub last_used_at_ms: Option<u64>,
    pub revoked_at_ms: Option<u64>,
    pub idempotency_key: Option<String>,
    pub idempotency_fingerprint: Option<[u8; 32]>,
}

/// Public fields of a token row needed for `tokens.list`, without the secret
/// hash or idempotency blobs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TokenSummary {
    pub id: String,
    pub user_id: String,
    pub name: String,
    pub scopes: ScopeSet,
    pub buckets: Option<Vec<String>>,
    pub allowed_ips: Option<Vec<IpRange>>,
    pub agent: bool,
    pub created_at_ms: u64,
    pub expires_at_ms: u64,
    pub last_used_at_ms: Option<u64>,
}

impl From<TokenRecord> for TokenSummary {
    fn from(t: TokenRecord) -> Self {
        Self {
            id: t.id,
            user_id: t.user_id,
            name: t.name,
            scopes: t.scopes,
            buckets: t.buckets,
            allowed_ips: t.allowed_ips,
            agent: t.agent,
            created_at_ms: t.created_at_ms,
            expires_at_ms: t.expires_at_ms,
            last_used_at_ms: t.last_used_at_ms,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeletionRequest {
    pub id: String,
    pub workspace_id: String,
    pub user_id: String,
    pub requested_at_ms: u64,
    pub confirm_by_ms: u64,
}

/// Position after the last row of a newest-first page: (time, id).
pub type After = (u64, String);

pub trait Directory {
    /// A token by ID, revoked ones included.
    async fn token(&self, id: &str) -> Result<Option<TokenRecord>, PortError>;
    async fn workspace(&self, id: &str) -> Result<Option<WorkspaceRecord>, PortError>;
    async fn member(&self, workspace: &str, user: &str) -> Result<Option<MemberRecord>, PortError>;
    async fn membership(&self, workspace: &str, user: &str) -> Result<Membership, PortError> {
        Ok(Membership {
            workspace: self.workspace(workspace).await?,
            member: self.member(workspace, user).await?,
        })
    }
    /// A token by ID, revoked ones included, with its workspace and the
    /// member it acts as, read together (one database round trip where the
    /// store can).
    async fn token_membership(
        &self,
        id: &str,
    ) -> Result<Option<(TokenRecord, Membership)>, PortError> {
        let Some(token) = self.token(id).await? else {
            return Ok(None);
        };
        let membership = self.membership(&token.workspace_id, &token.user_id).await?;
        Ok(Some((token, membership)))
    }
    /// Stores a new token, unless an unrevoked token of the workspace was
    /// made by the same request: the same `idempotency_key` and
    /// `idempotency_fingerprint` (so the same credential and body), made
    /// less than 24 hours before. Then nothing is written and that token is
    /// the answer. Any other token holding the key (older, revoked, another
    /// request) loses it, and the new token is stored.
    async fn insert_token(&self, token: &TokenRecord) -> Result<Option<TokenRecord>, PortError>;
    /// Tokens of a workspace that are not revoked, newest first; only those
    /// of `user` when given.
    async fn list_tokens(
        &self,
        workspace: &str,
        user: Option<&str>,
        after: Option<&After>,
        limit: usize,
    ) -> Result<Vec<TokenRecord>, PortError>;
    /// Unrevoked token summaries for `tokens.list`, newest first. Stores may
    /// override this to avoid reading unused secret hashes and idempotency blobs.
    async fn list_token_summaries(
        &self,
        workspace: &str,
        user: Option<&str>,
        after: Option<&After>,
        limit: usize,
    ) -> Result<Vec<TokenSummary>, PortError> {
        Ok(self
            .list_tokens(workspace, user, after, limit)
            .await?
            .into_iter()
            .map(TokenSummary::from)
            .collect())
    }
    /// Revokes a token of the workspace. `false` when no such unrevoked token
    /// exists.
    async fn revoke_token(&self, workspace: &str, id: &str, at_ms: u64) -> Result<bool, PortError>;
    /// Replaces an unrevoked, unexpired token and revokes its old ID in one
    /// transaction. The new token inherits the old token's restrictions.
    async fn roll_token(
        &self,
        workspace: &str,
        id: &str,
        new_id: &str,
        hash: &[u8; 32],
        at_ms: u64,
    ) -> Result<bool, PortError>;
    /// Records that the token was used at `at_ms` (already rounded down to
    /// the hour; the shell writes at most once an hour per token). The
    /// recorded time never moves back: a late touch from an earlier hour
    /// leaves a later one in place.
    async fn touch_token(&self, id: &str, at_ms: u64) -> Result<(), PortError>;
    /// The workspace's deletion request that has not lapsed at `now_ms`.
    async fn deletion_request(
        &self,
        workspace: &str,
        now_ms: u64,
    ) -> Result<Option<DeletionRequest>, PortError>;
    /// Stores a deletion request. `false` when one that has not lapsed at
    /// `request.requested_at_ms` exists already (nothing is written).
    async fn insert_deletion_request(&self, request: &DeletionRequest) -> Result<bool, PortError>;
    /// Drops the workspace's deletion request that has not lapsed at
    /// `now_ms`. `false` when there was none (a lapsed one is left alone).
    async fn drop_deletion_request(&self, workspace: &str, now_ms: u64) -> Result<bool, PortError>;
}

pub trait IdempotencyStore {
    /// Claims `key` in `workspace` for a request with `fingerprint`.
    ///
    /// No record, or one older than `ttl_ms`: a new pending record, answer
    /// [`Begin::Started`]. A record with another fingerprint:
    /// [`Begin::Mismatch`]. A pending record younger than `lease_ms`:
    /// [`Begin::InFlight`]; an older pending record is taken over
    /// ([`Begin::Started`]). A finished record: [`Begin::Done`].
    /// The claim must be atomic (one conditional write).
    async fn begin(
        &self,
        workspace: &str,
        key: &str,
        fingerprint: &[u8; 32],
        now_ms: u64,
        lease_ms: u64,
        ttl_ms: u64,
    ) -> Result<Begin, PortError>;
    async fn finish(
        &self,
        workspace: &str,
        key: &str,
        fingerprint: &[u8; 32],
        claimed_at_ms: u64,
        stored: &Stored,
    ) -> Result<(), PortError>;
    /// Drops a claimed record whose request failed in a way that may be
    /// retried, so that the retry runs again.
    ///
    /// `finish` and `release` act only on the pending claim made at
    /// `claimed_at_ms` (the record's claim time, compared in the same
    /// conditional write): a request whose claim was taken over after its
    /// lease cannot overwrite or drop the newer claim.
    async fn release(
        &self,
        workspace: &str,
        key: &str,
        fingerprint: &[u8; 32],
        claimed_at_ms: u64,
    ) -> Result<(), PortError>;
}

pub trait AuditStore {
    async fn begin(&self, row: &AuditRecord) -> Result<(), PortError>;
    /// Records the outcome of a row, and its target when the row had none
    /// (the ID of a key or token the request created).
    async fn finish(
        &self,
        workspace: &str,
        id: &str,
        outcome: Outcome,
        status: u16,
        code: Option<&str>,
        target: Option<&str>,
    ) -> Result<(), PortError>;
    /// Rows of a workspace, newest first.
    async fn list(
        &self,
        workspace: &str,
        filter: &AuditFilter,
        after: Option<&After>,
        limit: usize,
    ) -> Result<Vec<AuditRecord>, PortError>;
}

/// The rate limiter: one atomic take per key and policy.
pub trait RateLimiter {
    async fn take(&self, key: &str, policy: &Policy, now_ms: u64) -> Result<Decision, PortError>;
}

/// A refusal from the storage management plane, already mapped to a code of
/// the catalogue. The storage adapter maps every upstream answer it knows to
/// one of these and everything else to [`StorageError::Upstream`]: raw
/// upstream text never reaches a client.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StorageError {
    BucketNotFound,
    BucketAlreadyExists,
    BucketNotEmpty,
    KeyNotFound,
    KeyLimitReached,
    BucketLimitReached,
    UploadLimitReached,
    GrantNarrowingRefused,
    GrantLimitReached,
    FeedReset,
    IdempotencyKeyReused,
    IdempotencyKeyInUse {
        retry_after: u32,
    },
    /// `bucket_not_allowed`: the acting member's principal does not hold
    /// the grant the request needs (a grant wider than its own, or an object
    /// call on a bucket it has no grant on).
    GrantNotHeld,
    InvalidCursor,
    /// `confirmation_required`: the call needs a person's confirmation that
    /// this request does not carry ([`crate::confirm`]). Refused before
    /// anything changes; never stored as the request's answer.
    ConfirmationRequired,
    DeletionNotCancellable,
    DeletionAlreadyRequested,
    DeletionNotRequested,
    DeletionFinal,
    AccountReadOnly,
    AccountUnavailable,
    Busy {
        retry_after: u32,
    },
    Unavailable {
        retry_after: u32,
    },
    Upstream,
}

impl StorageError {
    pub fn code(self) -> &'static str {
        match self {
            Self::BucketNotFound => "bucket_not_found",
            Self::BucketAlreadyExists => "bucket_already_exists",
            Self::BucketNotEmpty => "bucket_not_empty",
            Self::KeyNotFound => "key_not_found",
            Self::KeyLimitReached => "key_limit_reached",
            Self::BucketLimitReached => "bucket_limit_reached",
            Self::UploadLimitReached => "upload_limit_reached",
            Self::GrantNarrowingRefused => "grant_narrowing_refused",
            Self::GrantLimitReached => "grant_limit_reached",
            Self::FeedReset => "feed_reset",
            Self::IdempotencyKeyReused => "idempotency_key_reused",
            Self::IdempotencyKeyInUse { .. } => "idempotency_key_in_use",
            Self::GrantNotHeld => "bucket_not_allowed",
            Self::InvalidCursor => "invalid_cursor",
            Self::ConfirmationRequired => "confirmation_required",
            Self::DeletionNotCancellable => "deletion_not_cancellable",
            Self::DeletionAlreadyRequested => "deletion_already_requested",
            Self::DeletionNotRequested => "deletion_not_requested",
            Self::DeletionFinal => "deletion_final",
            Self::AccountReadOnly => "account_read_only",
            Self::AccountUnavailable => "account_unavailable",
            Self::Busy { .. } => "rate_limited",
            Self::Unavailable { .. } => "service_unavailable",
            Self::Upstream => "internal_error",
        }
    }
}

impl From<StorageError> for crate::problem::Problem {
    fn from(e: StorageError) -> Self {
        let p = crate::problem::Problem::new(e.code());
        match e {
            StorageError::Busy { retry_after }
            | StorageError::Unavailable { retry_after }
            | StorageError::IdempotencyKeyInUse { retry_after } => p.retry_after(retry_after),
            _ => p,
        }
    }
}

impl StorageError {
    pub fn is_not_now(self) -> bool {
        matches!(
            self,
            Self::Busy { .. } | Self::Unavailable { .. } | Self::IdempotencyKeyInUse { .. }
        )
    }
}

/// One page from storage: the items and the storage's own position for the
/// next page (`None` at the end). The API seals the position into its cursor;
/// a position is at most [`crate::cursor::MAX_POSITION`] bytes.
#[derive(Debug, Clone, PartialEq)]
pub struct Page<T> {
    pub items: Vec<T>,
    pub next: Option<String>,
}

#[derive(Debug, Clone)]
pub struct ObjectPage {
    pub objects: Vec<t::ObjectSummary>,
    /// Folder prefixes on this page, each ending in the delimiter.
    pub prefixes: Vec<String>,
    /// Storage's next position (`None` at the end), at most
    /// [`crate::cursor::MAX_POSITION`] bytes. Build it from the last key or
    /// prefix of the page (as the in-memory storage's `k<key>` and
    /// `p<prefix>` do); never pass on a backend's own opaque list cursor,
    /// which can be longer.
    pub next: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Confirmation<'a>(pub(crate) ConfirmationKind<'a>);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ConfirmationKind<'a> {
    Console,
    #[cfg_attr(not(any(test, feature = "test-support")), expect(dead_code))]
    Record(&'a str),
}

impl<'a> Confirmation<'a> {
    pub fn record_id(self) -> Option<&'a str> {
        match self.0 {
            ConfirmationKind::Console => None,
            ConfirmationKind::Record(id) => Some(id),
        }
    }
}

pub fn write_method(op: t::PresignWriteRequestOp) -> t::PresignedWriteUrlMethod {
    use t::{PresignWriteRequestOp as Op, PresignedWriteUrlMethod as M};
    match op {
        Op::Put | Op::MultipartPart => M::Put,
        Op::MultipartCreate | Op::MultipartComplete | Op::DeleteObjects => M::Post,
        Op::MultipartAbort => M::Delete,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Acting<'a> {
    pub tenant: &'a str,
    /// The member's user ID, the principal's `owner_ref`.
    pub principal: &'a str,
    pub idempotency_key: Option<&'a str>,
    /// Whether a person confirmed this request, and how; `None` for an API
    /// token or agent request. A bucket delete, a key that can write, a
    /// presigned URL that changes objects and a grant change need a
    /// confirmation, and a tenant deletion or its undo
    /// needs a [`Confirmation::Record`] ([`crate::confirm`]). The pipeline
    /// sets it ([`crate::confirm::of`]); every storage checks it with
    /// [`Acting::require`] before it changes anything.
    pub confirmation: Option<Confirmation<'a>>,
}

impl<'a> Acting<'a> {
    pub fn storage_key(&self) -> Option<&'a str> {
        self.confirmation
            .and_then(Confirmation::record_id)
            .or(self.idempotency_key)
    }
}

#[derive(Debug, Clone)]
pub struct Tenant {
    pub state: t::AccountState,
    pub access: t::AccountAccess,
    pub limits: t::AccountLimits,
    pub suspension: Option<t::Suspension>,
    pub deletion: Option<t::Deletion>,
    /// Storage's sequence number of the record that set `deletion`; `Some`
    /// exactly when `deletion` is. An undo names it, so a late retry of an
    /// undo can never cancel a newer deletion.
    pub deletion_seq: Option<u64>,
    pub created_at: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Reach {
    pub buckets: i64,
    pub objects: i64,
    pub stored_bytes: i64,
    pub keys: i64,
}

/// **Idempotency.** Storage makes a retry after a lost idempotency record
/// safe; how depends on the call:
///
/// - **Opening calls** (`create_bucket`, `create_key`, an `update_key` that
///   adds or widens a grant) deduplicate by (principal, key, request) for 24
///   hours when they carry a key ([`Acting::storage_key`]): the same request
///   answers its first result without running again, and another request
///   with the key is refused with [`StorageError::IdempotencyKeyReused`]
///   (never answered with the first result). A replayed key create answers
///   `secret_access_key: None`: storage never keeps a secret. While the first
///   request is still being applied, storage answers
///   [`StorageError::IdempotencyKeyInUse`].
/// - **Closing calls** (`delete_bucket`, `revoke_key`, the tenant deletion)
///   are idempotent by state and keep no record of the key, so storage never
///   refuses a reused key on them: each request is judged on its own. A
///   rename keeps no record of its own either, but is refused with
///   `IdempotencyKeyReused` when its key holds an opening call's record. A
///   repeated `revoke_key` answers `Ok`; a repeated
///   `delete_bucket` answers [`StorageError::BucketNotFound`]. A repeated
///   `delete_tenant` with the key of the deletion in force answers that
///   deletion; with any other key, `DeletionAlreadyRequested`.
/// - **The undo of a deletion** (`restore_tenant`) names the deletion it
///   undoes by its sequence number ([`Tenant::deletion_seq`]); a repeat
///   after it succeeded answers `Ok`, and a late retry can never cancel a
///   newer deletion.
/// - A rename or grant change whose effect the key already has answers the
///   key and changes nothing.
pub trait Storage {
    async fn tenant(&self, tenant: &str) -> Result<Tenant, StorageError>;
    async fn tenant_reach(&self, tenant: &str) -> Result<Reach, StorageError>;
    async fn delete_tenant(&self, acting: Acting<'_>) -> Result<t::Deletion, StorageError>;
    /// Erases an isolated release fixture tenant for this workspace. The
    /// operator verified the account marker and drained its workspaces.
    /// Returns its before count (0 or 1), with an after count of zero.
    /// `None` means the backend does not manage a tenant for this fixture.
    async fn erase_smoke_tenant(
        &self,
        _workspace: &str,
        _tenant: Option<&str>,
    ) -> Result<Option<u8>, StorageError> {
        Ok(None)
    }
    /// Cancels the scheduled customer deletion set by the record with
    /// sequence number `deletion_seq` (as [`Tenant::deletion_seq`] showed
    /// it). Another deletion answers `DeletionNotRequested`; one the customer
    /// did not start, `DeletionNotCancellable`.
    async fn restore_tenant(
        &self,
        acting: Acting<'_>,
        deletion_seq: u64,
    ) -> Result<(), StorageError>;
    /// Buckets in name order.
    async fn buckets(
        &self,
        tenant: &str,
        after: Option<&str>,
        limit: usize,
    ) -> Result<Page<t::Bucket>, StorageError>;
    async fn bucket(&self, tenant: &str, name: &str) -> Result<t::Bucket, StorageError>;
    async fn create_bucket(
        &self,
        acting: Acting<'_>,
        name: &str,
    ) -> Result<t::Bucket, StorageError>;
    /// Deletes an empty bucket.
    async fn delete_bucket(&self, acting: Acting<'_>, name: &str) -> Result<(), StorageError>;
    /// Access keys in creation order.
    async fn keys(
        &self,
        tenant: &str,
        after: Option<&str>,
        limit: usize,
    ) -> Result<Page<t::AccessKey>, StorageError>;
    /// The IDs of the tenant's S3 keys that are not revoked, disabled ones
    /// included, in creation order: what the operator's release fixture
    /// erase revokes ([`Self::keys`] lists active keys only). The default
    /// is the IDs of [`Self::keys`], for a storage without disabled keys.
    async fn unrevoked_key_ids(
        &self,
        tenant: &str,
        after: Option<&str>,
        limit: usize,
    ) -> Result<Page<String>, StorageError> {
        let p = self.keys(tenant, after, limit).await?;
        Ok(Page {
            items: p.items.into_iter().map(|k| k.id.to_string()).collect(),
            next: p.next,
        })
    }
    async fn key(&self, tenant: &str, id: &str) -> Result<t::AccessKey, StorageError>;
    async fn create_key(
        &self,
        acting: Acting<'_>,
        name: Option<&str>,
        grants: &[t::GrantInput],
    ) -> Result<t::AccessKeyCreated, StorageError>;
    /// Renames a key or adds or widens grants. `grants` are merged into the
    /// key's own (a grant on a bucket the key already has replaces it; a
    /// narrowing is refused with `GrantNarrowingRefused`). A storage that
    /// takes a whole grant list reads the key, merges, and sends the list
    /// with the version it read, merging again when the key changed in
    /// between.
    async fn update_key(
        &self,
        acting: Acting<'_>,
        id: &str,
        name: Option<&str>,
        grants: Option<&[t::GrantInput]>,
    ) -> Result<t::AccessKey, StorageError>;
    /// Revokes a key. Revoking a key that is already revoked answers `Ok`,
    /// so a retry finishes what the first request started. (A bucket-limited
    /// token's retry reads the key first, to hold it to its buckets, and a
    /// revoked key is not found: that retry answers `KeyNotFound`.)
    async fn revoke_key(&self, acting: Acting<'_>, id: &str) -> Result<(), StorageError>;
    async fn usage(&self, tenant: &str) -> Result<t::Usage, StorageError>;
    /// Daily usage, oldest first; only days after `after_day`
    /// (`YYYY-MM-DD`) when given.
    async fn usage_days(
        &self,
        tenant: &str,
        after_day: Option<&str>,
        after: Option<&str>,
        limit: usize,
    ) -> Result<Page<t::UsageDay>, StorageError>;
    /// Usage per bucket in name order.
    async fn usage_buckets(
        &self,
        tenant: &str,
        after: Option<&str>,
        limit: usize,
    ) -> Result<Page<t::BucketUsage>, StorageError>;
    /// The event feed from `after`; the answer's position is never `None`,
    /// is at most [`crate::cursor::MAX_POSITION`] bytes, and is `after`
    /// itself when no event follows it (clients stop polling on that).
    async fn events(
        &self,
        tenant: &str,
        after: Option<&str>,
        limit: usize,
    ) -> Result<(Vec<t::Event>, String), StorageError>;
    /// Objects of a bucket in key order (UTF-8 byte order), for the acting
    /// principal: storage checks the principal's grant on the bucket
    /// (tenancy design §6.4, `objects.list`). With `delimiter`, keys that
    /// continue past it after `prefix` are rolled up into prefixes. At most
    /// `limit` entries, objects and prefixes together.
    async fn objects(
        &self,
        acting: Acting<'_>,
        bucket: &str,
        prefix: Option<&str>,
        delimiter: Option<&str>,
        after: Option<&str>,
        limit: usize,
    ) -> Result<ObjectPage, StorageError>;
    async fn presign(
        &self,
        acting: Acting<'_>,
        request: &t::PresignRequest,
    ) -> Result<t::PresignedUrl, StorageError>;
    /// A presigned URL that changes objects. Needs a confirmed request.
    async fn presign_write(
        &self,
        acting: Acting<'_>,
        request: &t::PresignWriteRequest,
    ) -> Result<t::PresignedWriteUrl, StorageError>;
}

/// The clock and the random source. In the Workers shell the random source
/// is `crypto.getRandomValues`; it must be cryptographically secure, because
/// token secrets are drawn from it.
pub trait Env {
    /// Now, Unix milliseconds.
    fn now_ms(&self) -> u64;
    fn fill_random(&self, buf: &mut [u8]);
}

pub trait Ports {
    type Directory: Directory;
    type Idempotency: IdempotencyStore;
    type Audit: AuditStore;
    type Rate: RateLimiter;
    type Storage: Storage;
    type Env: Env;

    fn directory(&self) -> &Self::Directory;
    fn idempotency(&self) -> &Self::Idempotency;
    fn audit(&self) -> &Self::Audit;
    fn rate(&self) -> &Self::Rate;
    fn storage(&self) -> &Self::Storage;
    /// Gate issuing a new storage write capability. Existing storage credentials
    /// are checked at the storage data plane.
    async fn check_storage_write(&self, _workspace: &str) -> Result<(), crate::problem::Problem> {
        Ok(())
    }
    fn env(&self) -> &Self::Env;
}
