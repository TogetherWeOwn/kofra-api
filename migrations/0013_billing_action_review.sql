-- NULL keeps unclassified requests visible for manual review.
ALTER TABLE billing_customer_actions ADD COLUMN manual_review INTEGER CHECK (manual_review IN (0, 1));
