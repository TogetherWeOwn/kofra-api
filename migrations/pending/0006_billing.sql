-- Private console billing data. Timestamps are Unix seconds (Stripe uses seconds).
-- Workspace IDs map uniquely to the storage tenant in api_workspaces.
CREATE TABLE billing_accounts (
  workspace_id TEXT PRIMARY KEY REFERENCES api_workspaces (id),
  customer_id TEXT UNIQUE,
  subscription_id TEXT UNIQUE,
  status TEXT NOT NULL DEFAULT 'none',
  plan TEXT,
  base_price_id TEXT,
  overage_price_id TEXT,
  attempt_id TEXT UNIQUE,
  attempt_started_at INTEGER,
  checkout_id TEXT UNIQUE,
  next_sample_at INTEGER NOT NULL DEFAULT 0,
  lease_token TEXT,
  lease_until INTEGER NOT NULL DEFAULT 0,
  CHECK ((attempt_id IS NULL) = (attempt_started_at IS NULL)),
  CHECK ((plan IS NULL) = (base_price_id IS NULL)),
  CHECK ((plan IS NULL) = (overage_price_id IS NULL))
) STRICT;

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
  accepted_at INTEGER
) STRICT;
