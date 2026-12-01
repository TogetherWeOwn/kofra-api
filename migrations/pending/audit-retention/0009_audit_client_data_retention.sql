-- Index only rows that still contain client data, so later purges skip
-- the rows already cleared. The existing security event index serves deletion.
CREATE INDEX api_audit_client_data_by_time ON api_audit (created_at)
  WHERE ip IS NOT NULL OR user_agent IS NOT NULL;
CREATE INDEX account_security_events_client_data_by_time ON account_security_events (at)
  WHERE ip IS NOT NULL OR user_agent <> '';
