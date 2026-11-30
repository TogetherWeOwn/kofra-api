-- Analytics results are keyed by UTC day and dataset. A failed refresh leaves
-- the last successful observation in place.
CREATE TABLE cost_analytics_days (
  day          TEXT NOT NULL,
  dataset      TEXT NOT NULL,
  observed_at  INTEGER NOT NULL,
  row_count    INTEGER NOT NULL CHECK (row_count >= 0),
  usage        TEXT NOT NULL CHECK (json_valid(usage) AND json_type(usage) = 'object'),
  PRIMARY KEY (day, dataset)
) STRICT, WITHOUT ROWID;

-- Each tenant sample is current logical usage near the end of the prior UTC
-- day. A missing sample is distinct from measured zero bytes.
CREATE TABLE cost_workspace_days (
  day           TEXT NOT NULL,
  workspace_id  TEXT NOT NULL REFERENCES api_workspaces (id) ON DELETE CASCADE,
  observed_at   INTEGER NOT NULL,
  stored_bytes  INTEGER NOT NULL CHECK (stored_bytes >= 0),
  PRIMARY KEY (day, workspace_id)
) STRICT, WITHOUT ROWID;
CREATE INDEX cost_workspace_days_by_workspace ON cost_workspace_days (workspace_id, day);

CREATE TABLE cost_workspace_coverage (
  day             TEXT PRIMARY KEY,
  last_workspace  TEXT NOT NULL,
  last_created_at  INTEGER NOT NULL,
  expected        INTEGER NOT NULL CHECK (expected >= 0),
  observed        INTEGER NOT NULL CHECK (observed BETWEEN 0 AND expected),
  stored_bytes    INTEGER NOT NULL CHECK (stored_bytes >= 0),
  finished        INTEGER NOT NULL CHECK (finished IN (0, 1)),
  complete        INTEGER NOT NULL CHECK (complete IN (0, 1)),
  CHECK (complete = (finished = 1 AND observed = expected))
) STRICT, WITHOUT ROWID;

CREATE INDEX api_workspaces_cost_sampling ON api_workspaces (created_at, id)
  WHERE state = 'active' AND tenant_id IS NOT NULL;
