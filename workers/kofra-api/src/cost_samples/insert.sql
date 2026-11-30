INSERT INTO cost_workspace_days (day, workspace_id, observed_at, stored_bytes)
    SELECT ?1, samples.key, ?2, samples.value FROM json_each(?3) AS samples
    WHERE COALESCE((SELECT last_workspace FROM cost_workspace_coverage WHERE day = ?1), '') = ?4
      AND NOT EXISTS (SELECT 1 FROM cost_workspace_coverage WHERE day = ?1 AND finished = 1);
