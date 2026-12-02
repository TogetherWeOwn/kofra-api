-- Private console billing data. Timestamps are Unix seconds (Stripe uses seconds).
-- Workspace IDs map uniquely to the storage tenant in api_workspaces.
CREATE TABLE billing_accounts (
  workspace_id TEXT PRIMARY KEY REFERENCES api_workspaces (id),
  customer_id TEXT UNIQUE,
  subscription_id TEXT UNIQUE,
  status TEXT NOT NULL DEFAULT 'none',
  plan TEXT,
  plan_snapshot TEXT CHECK (plan_snapshot IS NULL OR json_valid(plan_snapshot)),
  founder_group TEXT,
  base_price_id TEXT,
  overage_price_id TEXT,
  first_term_coupon_id TEXT,
  attempt_id TEXT UNIQUE,
  attempt_started_at INTEGER,
  checkout_id TEXT UNIQUE,
  founding_state INTEGER NOT NULL DEFAULT 0 CHECK (founding_state IN (0, 1, 2)),
  ever_billed INTEGER NOT NULL DEFAULT 0 CHECK (ever_billed IN (0, 1)),
  contract_started_at INTEGER,
  funded_through INTEGER,
  payment_verified INTEGER NOT NULL DEFAULT 0 CHECK (payment_verified IN (0, 1)),
  cancellation_scheduled_at INTEGER,
  payment_failed_at INTEGER,
  billing_ended_at INTEGER,
  next_lifecycle_at INTEGER,
  next_sample_at INTEGER NOT NULL DEFAULT 0,
  lease_token TEXT,
  lease_until INTEGER NOT NULL DEFAULT 0,
  CHECK ((attempt_id IS NULL) = (attempt_started_at IS NULL)),
  CHECK ((plan IS NULL) = (base_price_id IS NULL)),
  CHECK ((plan IS NULL) = (plan_snapshot IS NULL)),
  CHECK ((founding_state = 0) = (founder_group IS NULL)),
  CHECK (founding_state <> 2 OR subscription_id IS NOT NULL),
  CHECK ((plan IS NULL) = (overage_price_id IS NULL))
) STRICT;

CREATE INDEX billing_founding_reservations ON billing_accounts (founder_group, founding_state, status) WHERE founding_state > 0;
CREATE INDEX billing_accounts_lifecycle ON billing_accounts (next_lifecycle_at, workspace_id)
  WHERE next_lifecycle_at IS NOT NULL;

CREATE TABLE billing_checkout_consent (
  attempt_id TEXT PRIMARY KEY,
  workspace_id TEXT NOT NULL REFERENCES billing_accounts (workspace_id),
  owner_id TEXT NOT NULL,
  plan TEXT NOT NULL,
  terms_revision TEXT NOT NULL,
  terms_snapshot TEXT NOT NULL CHECK (json_valid(terms_snapshot)),
  start_now INTEGER NOT NULL CHECK (start_now IN (0, 1)),
  tax_region TEXT NOT NULL,
  consented_at INTEGER NOT NULL
) STRICT;

CREATE TABLE billing_customer_actions (
  workspace_id TEXT NOT NULL REFERENCES billing_accounts (workspace_id),
  subscription_id TEXT NOT NULL,
  owner_id TEXT NOT NULL,
  kind TEXT NOT NULL CHECK (kind IN ('cancel', 'withdraw')),
  requested_at INTEGER NOT NULL,
  PRIMARY KEY (workspace_id, subscription_id, kind)
) STRICT;

CREATE TABLE billing_lifecycle_jobs (
  workspace_id TEXT NOT NULL REFERENCES billing_accounts (workspace_id),
  subscription_id TEXT NOT NULL,
  kind TEXT NOT NULL,
  due_at INTEGER NOT NULL,
  message TEXT,
  notified_at INTEGER,
  last_try_at INTEGER NOT NULL DEFAULT 0,
  PRIMARY KEY (workspace_id, subscription_id, kind, due_at)
) STRICT;

CREATE INDEX billing_notice_queue ON billing_lifecycle_jobs (last_try_at, due_at)
  WHERE message IS NOT NULL AND notified_at IS NULL;

CREATE INDEX billing_accounts_sample ON billing_accounts (next_sample_at, workspace_id);

CREATE TABLE billing_webhook_events (
  id TEXT PRIMARY KEY,
  received_at INTEGER NOT NULL,
  processed_at INTEGER
) STRICT;

CREATE TABLE billing_storage_daily (
  workspace_id TEXT NOT NULL REFERENCES billing_accounts (workspace_id),
  day INTEGER NOT NULL,
  stored_bytes INTEGER NOT NULL CHECK (stored_bytes >= 0),
  CHECK (day % 86400 = 0),
  PRIMARY KEY (workspace_id, day)
) STRICT;

CREATE TABLE billing_usage_periods (
  workspace_id TEXT NOT NULL REFERENCES billing_accounts (workspace_id),
  start_at INTEGER NOT NULL,
  end_at INTEGER NOT NULL CHECK (end_at > start_at),
  customer_id TEXT NOT NULL,
  subscription_id TEXT NOT NULL,
  plan TEXT NOT NULL,
  plan_snapshot TEXT NOT NULL CHECK (json_valid(plan_snapshot)),
  next_check_at INTEGER NOT NULL DEFAULT 0,
  download_meter_id TEXT NOT NULL,
  storage_meter_id TEXT,
  PRIMARY KEY (workspace_id, start_at)
) STRICT;

CREATE INDEX billing_usage_periods_close ON billing_usage_periods (end_at, workspace_id);

-- The quantity and timestamp are immutable. Delivery attempts are kept separately.
CREATE TABLE billing_meter_reports (
  identifier TEXT PRIMARY KEY,
  workspace_id TEXT NOT NULL,
  start_at INTEGER NOT NULL,
  meter TEXT NOT NULL,
  event_name TEXT NOT NULL,
  quantity INTEGER NOT NULL CHECK (quantity >= 0),
  event_at INTEGER NOT NULL,
  customer_id TEXT NOT NULL,
  UNIQUE (workspace_id, start_at, meter),
  FOREIGN KEY (workspace_id, start_at) REFERENCES billing_usage_periods (workspace_id, start_at)
) STRICT;

CREATE TABLE billing_meter_delivery (
  identifier TEXT PRIMARY KEY REFERENCES billing_meter_reports (identifier),
  first_attempt_at INTEGER NOT NULL,
  last_attempt_at INTEGER NOT NULL,
  accepted_at INTEGER
) STRICT;
