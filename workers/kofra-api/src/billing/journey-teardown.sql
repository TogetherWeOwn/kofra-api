-- Journey fixture teardown (src/billing/teardown.rs): one workspace's billing records,
-- children first. ?1 is the workspace, ?2 the journey fixture address pattern, ?3 the
-- teardown's billing lease token and ?4 now. Each statement deletes only while every member
-- of the workspace is a journey fixture and the teardown still holds the lease.
-- Statements end with `;` on their own line end; the Rust code and the tests split there.
DELETE FROM billing_meter_delivery
WHERE identifier IN (SELECT identifier FROM billing_meter_reports WHERE workspace_id = ?1)
  AND EXISTS (SELECT 1 FROM api_members WHERE workspace_id = ?1)
  AND NOT EXISTS (SELECT 1 FROM api_members AS m WHERE m.workspace_id = ?1
    AND NOT EXISTS (SELECT 1 FROM account_users AS u WHERE u.id = m.user_id AND u.email_key LIKE ?2))
  AND EXISTS (SELECT 1 FROM billing_accounts
    WHERE workspace_id = ?1 AND lease_token = ?3 AND lease_until > ?4);
DELETE FROM billing_meter_reports
WHERE workspace_id = ?1
  AND EXISTS (SELECT 1 FROM api_members WHERE workspace_id = ?1)
  AND NOT EXISTS (SELECT 1 FROM api_members AS m WHERE m.workspace_id = ?1
    AND NOT EXISTS (SELECT 1 FROM account_users AS u WHERE u.id = m.user_id AND u.email_key LIKE ?2))
  AND EXISTS (SELECT 1 FROM billing_accounts
    WHERE workspace_id = ?1 AND lease_token = ?3 AND lease_until > ?4);
DELETE FROM billing_usage_periods
WHERE workspace_id = ?1
  AND EXISTS (SELECT 1 FROM api_members WHERE workspace_id = ?1)
  AND NOT EXISTS (SELECT 1 FROM api_members AS m WHERE m.workspace_id = ?1
    AND NOT EXISTS (SELECT 1 FROM account_users AS u WHERE u.id = m.user_id AND u.email_key LIKE ?2))
  AND EXISTS (SELECT 1 FROM billing_accounts
    WHERE workspace_id = ?1 AND lease_token = ?3 AND lease_until > ?4);
DELETE FROM billing_storage_daily
WHERE workspace_id = ?1
  AND EXISTS (SELECT 1 FROM api_members WHERE workspace_id = ?1)
  AND NOT EXISTS (SELECT 1 FROM api_members AS m WHERE m.workspace_id = ?1
    AND NOT EXISTS (SELECT 1 FROM account_users AS u WHERE u.id = m.user_id AND u.email_key LIKE ?2))
  AND EXISTS (SELECT 1 FROM billing_accounts
    WHERE workspace_id = ?1 AND lease_token = ?3 AND lease_until > ?4);
DELETE FROM billing_lifecycle_jobs
WHERE workspace_id = ?1
  AND EXISTS (SELECT 1 FROM api_members WHERE workspace_id = ?1)
  AND NOT EXISTS (SELECT 1 FROM api_members AS m WHERE m.workspace_id = ?1
    AND NOT EXISTS (SELECT 1 FROM account_users AS u WHERE u.id = m.user_id AND u.email_key LIKE ?2))
  AND EXISTS (SELECT 1 FROM billing_accounts
    WHERE workspace_id = ?1 AND lease_token = ?3 AND lease_until > ?4);
DELETE FROM billing_customer_actions
WHERE workspace_id = ?1
  AND EXISTS (SELECT 1 FROM api_members WHERE workspace_id = ?1)
  AND NOT EXISTS (SELECT 1 FROM api_members AS m WHERE m.workspace_id = ?1
    AND NOT EXISTS (SELECT 1 FROM account_users AS u WHERE u.id = m.user_id AND u.email_key LIKE ?2))
  AND EXISTS (SELECT 1 FROM billing_accounts
    WHERE workspace_id = ?1 AND lease_token = ?3 AND lease_until > ?4);
DELETE FROM billing_checkout_consent
WHERE workspace_id = ?1
  AND EXISTS (SELECT 1 FROM api_members WHERE workspace_id = ?1)
  AND NOT EXISTS (SELECT 1 FROM api_members AS m WHERE m.workspace_id = ?1
    AND NOT EXISTS (SELECT 1 FROM account_users AS u WHERE u.id = m.user_id AND u.email_key LIKE ?2))
  AND EXISTS (SELECT 1 FROM billing_accounts
    WHERE workspace_id = ?1 AND lease_token = ?3 AND lease_until > ?4);
DELETE FROM billing_accounts
WHERE workspace_id = ?1
  AND EXISTS (SELECT 1 FROM api_members WHERE workspace_id = ?1)
  AND NOT EXISTS (SELECT 1 FROM api_members AS m WHERE m.workspace_id = ?1
    AND NOT EXISTS (SELECT 1 FROM account_users AS u WHERE u.id = m.user_id AND u.email_key LIKE ?2))
  AND EXISTS (SELECT 1 FROM billing_accounts
    WHERE workspace_id = ?1 AND lease_token = ?3 AND lease_until > ?4);
