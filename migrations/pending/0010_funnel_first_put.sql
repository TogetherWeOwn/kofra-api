-- The self-serve funnel's once-only marks (Unix seconds and Stripe IDs). Each step is
-- counted when its mark is first set, so a retried request or webhook never counts twice.
-- first_put_at: a paid workspace's first stored object was first seen.
ALTER TABLE billing_accounts ADD COLUMN first_put_at INTEGER;
-- funnel_checkout_for: the Checkout session last counted as checkout_start.
ALTER TABLE billing_accounts ADD COLUMN funnel_checkout_for TEXT;
-- funnel_paid_for: the subscription last counted as paid (payment verified).
ALTER TABLE billing_accounts ADD COLUMN funnel_paid_for TEXT;
