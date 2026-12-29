-- How many requests to add the download price to an annual plan Stripe has ended
-- with an error. It is part of the next request's idempotency key: Stripe repeats a
-- saved error for at least a day, and a request that may still run needs its old key.
ALTER TABLE billing_accounts ADD COLUMN overage_failures INTEGER NOT NULL DEFAULT 0;
