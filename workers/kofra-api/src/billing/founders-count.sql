SELECT count(*) AS active FROM billing_accounts
WHERE founder_group = ?1
  AND founding_state > 0
  AND founding_state = 2
  AND subscription_id IS NOT NULL
  AND status NOT IN ('canceled', 'incomplete_expired')
