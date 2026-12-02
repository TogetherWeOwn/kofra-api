-- The funnel's first_put mark (src/billing/mod.rs): ?1 workspace, ?2 now. Returns the plan only the
-- first time, and only for a workspace with a verified payment. Not lease-fenced on purpose:
-- one conditional statement on a column no other writer touches is atomic on its own.
UPDATE billing_accounts SET first_put_at = ?2
WHERE workspace_id = ?1 AND first_put_at IS NULL AND payment_verified = 1
RETURNING plan
