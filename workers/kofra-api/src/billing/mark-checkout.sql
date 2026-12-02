-- The funnel's checkout_start mark (src/billing/db.rs): ?1 workspace, ?2 lease token, ?3 now,
-- ?4 Checkout session. Fenced to the lease; changes one row only the first time a session is seen.
UPDATE billing_accounts SET funnel_checkout_for = ?4
WHERE workspace_id = ?1 AND lease_token = ?2 AND lease_until > ?3
  AND funnel_checkout_for IS NOT ?4
