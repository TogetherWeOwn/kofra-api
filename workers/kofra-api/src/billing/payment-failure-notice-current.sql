SELECT 1 FROM billing_accounts AS account
WHERE workspace_id = ?1 AND subscription_id = ?2
  AND status IN ('past_due', 'unpaid') AND payment_failed_at <= ?3
  AND NOT EXISTS (
    SELECT 1 FROM billing_lifecycle_jobs AS notice
    WHERE notice.workspace_id = account.workspace_id AND notice.subscription_id = ?2
      AND notice.kind = 'payment_failed' AND notice.due_at >= account.payment_failed_at
      AND notice.due_at <> ?3 AND notice.message IS NOT NULL
      AND (notice.notified_at IS NOT NULL OR notice.due_at < ?3)
  )
