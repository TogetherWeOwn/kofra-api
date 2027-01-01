UPDATE billing_accounts
SET plan = ?4, base_price_id = ?5, overage_price_id = ?6, attempt_id = ?7,
    attempt_started_at = ?8, checkout_id = NULL, status = 'checkout_pending',
    founding_state = ?9, first_term_coupon_id = ?11, founder_group = ?12, plan_snapshot = ?13
WHERE workspace_id = ?1 AND lease_token = ?2 AND lease_until > ?3
  AND attempt_id IS NULL AND subscription_id IS NULL
  AND (?9 = 0 OR (founding_state = 1 AND founder_group = ?12) OR (
    SELECT count(*) FROM billing_accounts
    WHERE founder_group = ?12 AND founding_state > 0
      AND (founding_state = 1 OR status NOT IN ('canceled', 'incomplete_expired'))
  ) < ?10)
