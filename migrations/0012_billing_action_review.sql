-- NULL keeps pre-migration requests visible until subscription reconciliation.
ALTER TABLE billing_customer_actions ADD COLUMN manual_review INTEGER CHECK (manual_review IN (0, 1));
