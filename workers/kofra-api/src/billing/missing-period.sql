SELECT p.workspace_id, p.end_at
FROM billing_usage_periods AS p
JOIN billing_accounts AS a ON a.workspace_id = p.workspace_id
  AND a.subscription_id = p.subscription_id AND a.status NOT IN ('canceled', 'incomplete_expired')
WHERE p.end_at > ?1 AND p.end_at <= ?2
  AND NOT EXISTS (
    SELECT 1 FROM billing_usage_periods AS q
    WHERE q.workspace_id = p.workspace_id AND q.start_at > p.start_at AND q.start_at <= p.end_at)
ORDER BY p.end_at, p.workspace_id LIMIT 8
