UPDATE billing_accounts SET funnel_paid_for = subscription_id
WHERE workspace_id = ?1 AND lease_token = ?2 AND lease_until > ?3
  AND status = 'active' AND payment_verified = 1
  AND subscription_id IS NOT NULL AND funnel_paid_for IS NOT subscription_id
RETURNING plan
