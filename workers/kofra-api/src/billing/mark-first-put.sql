UPDATE billing_accounts SET first_put_at = ?2
WHERE workspace_id = ?1 AND first_put_at IS NULL AND payment_verified = 1
RETURNING plan
