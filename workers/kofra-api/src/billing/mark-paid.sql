-- The funnel's paid mark (src/billing/db.rs): ?1 workspace, ?2 lease token, ?3 now. Fenced to the
-- lease; returns the plan only the first time this subscription is active with a verified payment.
UPDATE billing_accounts SET funnel_paid_for = subscription_id
WHERE workspace_id = ?1 AND lease_token = ?2 AND lease_until > ?3
  AND status = 'active' AND payment_verified = 1
  AND subscription_id IS NOT NULL AND funnel_paid_for IS NOT subscription_id
RETURNING plan
