INSERT OR IGNORE INTO billing_lifecycle_jobs (workspace_id, subscription_id, kind, due_at, message)
SELECT workspace_id, ?4, 'payment_failed', ?5, ?6
FROM billing_accounts AS account
WHERE workspace_id = ?1 AND lease_token = ?2 AND lease_until > ?3
  AND subscription_id = ?4 AND status IN ('past_due', 'unpaid')
  AND payment_failed_at <= ?5
  AND NOT EXISTS (
    SELECT 1 FROM billing_lifecycle_jobs AS notice
    WHERE notice.workspace_id = account.workspace_id AND notice.subscription_id = ?4
      AND notice.kind = 'payment_failed' AND notice.due_at >= account.payment_failed_at
      AND notice.message IS NOT NULL
  )
