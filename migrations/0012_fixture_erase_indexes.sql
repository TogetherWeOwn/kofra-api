-- Full indexes for the operator fixture erase (kofra-store `fixture`). The
-- workspace indexes of 0001 hold only unrevoked tokens, so the lookup of all
-- of a workspace's tokens, and the foreign-key check when its member is
-- deleted, read the whole table. An address's invites had no index at all.
CREATE INDEX api_tokens_by_workspace_all ON api_tokens (workspace_id);
CREATE INDEX account_invites_by_email_key ON account_invites (email_key);
