-- Billing records, children first. ?1 is the workspace. The same D1 batch
-- verifies the fixture and its lease, then closes the workspace before deleting.
-- Statements end with a semicolon at the end of a line.
DELETE FROM billing_meter_delivery
WHERE identifier IN (SELECT identifier FROM billing_meter_reports WHERE workspace_id = ?1);
DELETE FROM billing_meter_reports
WHERE workspace_id = ?1;
DELETE FROM billing_usage_periods
WHERE workspace_id = ?1;
DELETE FROM billing_storage_daily
WHERE workspace_id = ?1;
DELETE FROM billing_lifecycle_jobs
WHERE workspace_id = ?1;
DELETE FROM billing_customer_actions
WHERE workspace_id = ?1;
DELETE FROM billing_checkout_consent
WHERE workspace_id = ?1;
DELETE FROM billing_accounts
WHERE workspace_id = ?1;
