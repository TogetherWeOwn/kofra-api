INSERT INTO cost_workspace_coverage
    (day, last_workspace, last_created_at, expected, observed, stored_bytes, finished, complete)
    VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?7 AND ?4 = ?5)
    ON CONFLICT(day) DO UPDATE SET
        last_workspace = excluded.last_workspace,
        last_created_at = excluded.last_created_at,
        expected = cost_workspace_coverage.expected + excluded.expected,
        observed = cost_workspace_coverage.observed + excluded.observed,
        stored_bytes = cost_workspace_coverage.stored_bytes + excluded.stored_bytes,
        finished = excluded.finished,
        complete = excluded.finished
            AND cost_workspace_coverage.expected + excluded.expected
                = cost_workspace_coverage.observed + excluded.observed
    WHERE cost_workspace_coverage.last_workspace = ?8 AND cost_workspace_coverage.finished = 0;
