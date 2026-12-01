-- Existing accounts have no recorded acceptance. The account creation time
-- dates the acceptance for new rows with a legal version.
ALTER TABLE account_users ADD COLUMN legal_version TEXT;
