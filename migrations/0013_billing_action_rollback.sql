-- A pre-0012 Worker omits manual_review and on conflict updates only kind.
-- Replace that no-op with one unclassified request. The old Worker requires
-- exactly one changed row, including trigger writes.
CREATE TRIGGER billing_legacy_cancel_retry
BEFORE INSERT ON billing_customer_actions
WHEN NEW.kind = 'cancel' AND NEW.manual_review IS NULL
BEGIN
  UPDATE billing_customer_actions
  SET manual_review = NULL, owner_id = NEW.owner_id, requested_at = NEW.requested_at
  WHERE workspace_id = NEW.workspace_id AND subscription_id = NEW.subscription_id
    AND kind = 'cancel' AND manual_review = 0;
  SELECT RAISE(IGNORE) WHERE changes() = 1;
END;
