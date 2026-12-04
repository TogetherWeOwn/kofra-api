-- Abort the transaction via api_audit's ID CHECK if this workspace is no
-- longer an eligible fixture or its billing state changed during cleanup.
-- ?1 is the workspace, ?2 the fixture pattern, ?3 the lease token (NULL
-- for a workspace without billing records), and ?4 the current time.
INSERT INTO api_audit (id, workspace_id, created_at, actor_type, operation, dry_run, outcome, request_id)
SELECT 'fixture_changed', '', 0, 'token', '', 0, 'refused', ''
WHERE NOT EXISTS (SELECT 1 FROM api_workspaces WHERE id = ?1)
   OR NOT EXISTS (SELECT 1 FROM api_members WHERE workspace_id = ?1)
   OR EXISTS (SELECT 1 FROM api_members AS m WHERE m.workspace_id = ?1
        AND NOT EXISTS (SELECT 1 FROM account_users AS u WHERE u.id = m.user_id AND u.email_key LIKE ?2))
   OR CASE WHEN ?3 IS NULL
          THEN EXISTS (SELECT 1 FROM billing_accounts WHERE workspace_id = ?1)
          ELSE NOT EXISTS (SELECT 1 FROM billing_accounts
                           WHERE workspace_id = ?1 AND lease_token = ?3 AND lease_until > ?4)
      END;
