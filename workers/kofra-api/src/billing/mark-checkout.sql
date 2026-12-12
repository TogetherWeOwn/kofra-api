UPDATE billing_accounts SET funnel_checkout_for = ?4
WHERE workspace_id = ?1 AND lease_token = ?2 AND lease_until > ?3
  AND funnel_checkout_for IS NOT ?4
