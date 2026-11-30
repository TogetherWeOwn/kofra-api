//! Logical usage snapshots from the existing read-only storage port.

use std::collections::BTreeMap;
use std::time::Duration;

use futures_util::StreamExt;
use kofra_api_core::ports::Storage;
use kofra_store::{Db, DbError, Stmt, params};
use worker::js_sys::Date;
use worker::wasm_bindgen::JsValue;

const DAY_MS: u64 = 86_400_000;
const SAMPLE_WINDOW_MS: u64 = 2 * 3_600_000;
const PAGE_SIZE: usize = 8;

// The data and its cursor advance in one transaction. Both statements compare
// the cursor, so two cron invocations that fetched the same page only count it once.
const INSERT_SAMPLES: &str =
    "INSERT INTO cost_workspace_days (day, workspace_id, observed_at, stored_bytes)
    SELECT ?1, samples.key, ?2, samples.value FROM json_each(?3) AS samples
    WHERE COALESCE((SELECT last_workspace FROM cost_workspace_coverage WHERE day = ?1), '') = ?4
      AND NOT EXISTS (SELECT 1 FROM cost_workspace_coverage WHERE day = ?1 AND finished = 1)";
const ADVANCE: &str = "INSERT INTO cost_workspace_coverage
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
    WHERE cost_workspace_coverage.last_workspace = ?8 AND cost_workspace_coverage.finished = 0";

pub fn sample_cutoff(scheduled: u64, now: u64) -> Option<u64> {
    let midnight = scheduled - scheduled % DAY_MS;
    (midnight >= DAY_MS
        && scheduled - midnight < SAMPLE_WINDOW_MS
        && (midnight..midnight + SAMPLE_WINDOW_MS).contains(&now))
    .then_some(midnight)
}

pub async fn sample(
    db: &impl Db,
    storage: &impl Storage,
    midnight: u64,
    now: u64,
) -> Result<(), DbError> {
    let prior = u32::try_from((midnight - DAY_MS) / DAY_MS).map_err(|_| DbError::Other)?;
    let iso = Date::new(&JsValue::from_f64(f64::from(prior) * 86_400_000.0))
        .to_iso_string()
        .as_string()
        .ok_or(DbError::Other)?;
    let day = iso.get(..10).ok_or(DbError::Other)?;

    let state = db
        .run(&Stmt::new(
            "SELECT last_workspace, last_created_at, finished FROM cost_workspace_coverage WHERE day = ?1",
            params![day],
        ))
        .await?;
    let (mut cursor, mut created_at) = (String::new(), 0);
    if let Some(state) = state.rows.first() {
        if state.bool("finished")? {
            return Ok(());
        }
        cursor = state.text("last_workspace")?;
        created_at = state.u64("last_created_at")?;
    }

    let page = db
        .run(&Stmt::new(
            "SELECT id, tenant_id, created_at FROM api_workspaces
         WHERE state = 'active' AND tenant_id IS NOT NULL
           AND (created_at, id) > (?1, ?2) AND created_at < ?3
         ORDER BY created_at, id LIMIT ?4",
            params![
                created_at,
                cursor.as_str(),
                midnight,
                (PAGE_SIZE + 1) as u64
            ],
        ))
        .await?;
    let finished = page.rows.len() <= PAGE_SIZE;
    let workspaces = page
        .rows
        .iter()
        .take(PAGE_SIZE)
        .map(|row| {
            Ok((
                row.text("id")?,
                row.text("tenant_id")?,
                row.u64("created_at")?,
            ))
        })
        .collect::<Result<Vec<_>, DbError>>()?;
    let (last, last_created_at) = workspaces
        .last()
        .map_or((cursor.as_str(), created_at), |(id, _, created_at)| {
            (id.as_str(), *created_at)
        });
    let samples: BTreeMap<_, _> =
        futures_util::stream::iter(workspaces.iter().map(|(id, tenant, _)| async move {
            let timeout = worker::Delay::from(Duration::from_secs(10));
            match futures_util::future::select(Box::pin(storage.usage(tenant)), Box::pin(timeout))
                .await
            {
                futures_util::future::Either::Left((Ok(sample), _)) if sample.stored_bytes >= 0 => {
                    Some((id.as_str(), sample.stored_bytes))
                }
                _ => None,
            }
        }))
        .buffer_unordered(2)
        .filter_map(std::future::ready)
        .collect()
        .await;

    let stored_bytes: i64 = samples.values().sum();
    let json = serde_json::to_string(&samples).map_err(|_| DbError::Other)?;
    db.batch(&[
        Stmt::new(
            INSERT_SAMPLES,
            params![day, now, json.as_str(), cursor.as_str()],
        ),
        Stmt::new(
            ADVANCE,
            params![
                day,
                last,
                last_created_at,
                workspaces.len() as u64,
                samples.len() as u64,
                stored_bytes,
                u8::from(finished),
                cursor.as_str()
            ],
        ),
    ])
    .await?;
    Ok(())
}
