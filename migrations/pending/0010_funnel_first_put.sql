-- When a paid workspace's first stored object was first seen (Unix seconds).
-- Set once, so the self-serve funnel counts each workspace's first upload once.
ALTER TABLE billing_accounts ADD COLUMN first_put_at INTEGER;
