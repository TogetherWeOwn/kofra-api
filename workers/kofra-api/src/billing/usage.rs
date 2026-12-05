//! Local usage estimates and meter delivery. A report requires one stored-byte
//! snapshot and one final traffic row for every UTC day its period covers.
use std::collections::BTreeMap;

use kofra_api_core::ports::Storage;
use kofra_api_types::{Usage, UsageDay, UsageDayStatus};
use kofra_store::{Db, Row, Stmt};
use serde::Deserialize;
use time::{Date, OffsetDateTime, Time, macros::format_description};
use worker::Env;

use super::{BillingResult, Fault, Plan, db, now, policy::Policy, stripe, stripe_config, webhook};
use crate::StoragePlane;

const DAY: i64 = 86_400;
const MB: u128 = 1_000_000;
const MAX_SAFE_INT: u64 = (1 << 53) - 1;
// A negative next_check_at retires a period without creating a meter report.
const EMPTY_PERIOD: i64 = -1;
/// No meter event is sent this close to the end of the period it is dated in.
const CLOSE_HOLD_SECS: i64 = 300;
/// A meter event request is abandoned after this long, well inside the hold.
const SEND_DEADLINE_SECS: u64 = 60;
const RETRY_WINDOW_SECS: i64 = 23 * 3600;

pub(super) async fn current(storage: &StoragePlane, tenant: &str) -> Option<Usage> {
    if matches!(storage, StoragePlane::Stub(_)) {
        return None;
    }
    storage.usage(tenant).await.ok()
}

/// Whether Checkout readiness depends on yesterday's traffic: the plane is
/// real and the tenant has a storage limit.
fn checkout_measurable(storage: &StoragePlane, current: Option<&Usage>) -> bool {
    !matches!(storage, StoragePlane::Stub(_))
        && current.is_some_and(|usage| usage.storage_limit_bytes.is_some())
}

pub(super) async fn checkout_ready(
    storage: &StoragePlane,
    tenant: &str,
    current: Option<&Usage>,
) -> bool {
    if !checkout_measurable(storage, current) {
        return false;
    }
    let end = now().div_euclid(DAY) * DAY;
    traffic(storage, tenant, end - DAY, end).await.is_some()
}

struct Measured {
    storage_mb: u64,
    storage_bytes: u128,
    downloads: u128,
    days: u128,
}

#[derive(Default)]
struct Traffic {
    requests: u64,
    downloads: u128,
}

fn utc_day(timestamp: i64) -> Option<Date> {
    OffsetDateTime::from_unix_timestamp(timestamp)
        .ok()
        .map(OffsetDateTime::date)
}

fn full_days(start: i64, end: i64) -> Option<usize> {
    let duration = end.checked_sub(start)?;
    if start <= 0 || start % DAY != 0 || end % DAY != 0 || !(DAY..=31 * DAY).contains(&duration) {
        return None;
    }
    usize::try_from(duration / DAY).ok()
}

#[derive(Debug, PartialEq, Eq)]
enum ReportWindow {
    Retry,
    Empty,
    Days(i64, i64),
}

/// The UTC days a Stripe billing period `[start, end)` is billed for, once
/// they have all ended at `time`.
///
/// Stripe starts a period at the Checkout instant, so it rarely falls on
/// midnight. A renewal period is billed for the days from the one it starts in
/// up to the one it ends in, excluded: consecutive periods share their
/// boundary, so each day is billed once. A subscription's `first` period starts
/// at the next midnight instead, so the part of the Checkout day before the
/// subscription is never billed and needs no snapshot. The report runs once the
/// last day has ended, normally before the period itself ends.
///
/// Stripe computes a renewal invoice's metered lines when it creates the
/// invoice and ignores events dated in a period that has already ended, so
/// [`deliver`] dates each attempt when it sends it: a timely report is billed
/// on the period's own invoice and a late one on the next, never dropped.
///
/// A period that a later one overlaps, after a billing cycle reset or an
/// immediate cancellation and a new subscription, stops at the day the `next`
/// period starts in. Whatever order the webhooks arrive in, a report also
/// starts no earlier than the `billed` day that ends the days of every earlier
/// reported period, so no day is billed twice.
fn report_window(
    start: i64,
    end: i64,
    first: bool,
    next: Option<i64>,
    billed: Option<i64>,
    time: i64,
) -> ReportWindow {
    let floor = |at: i64| at - at.rem_euclid(DAY);
    let start_day = floor(start);
    let through = floor(next.map_or(end, |next| end.min(next)));
    if start_day <= 0 || start >= end || through > time {
        return ReportWindow::Retry;
    }

    // Recorded period ends are immutable. Later periods can only clip
    // `through` further, and earlier reports can only advance `billed`.
    // An earlier webhook can still change whether this is the first period,
    // so prove emptiness even if the opening day becomes billable.
    let earliest = billed.map_or(start_day, |billed| start_day.max(billed));
    if earliest >= through {
        return ReportWindow::Empty;
    }
    let first_day = if first && start_day != start {
        start_day + DAY
    } else {
        start_day
    };
    let from = first_day.max(earliest);
    if full_days(from, through).is_some() {
        ReportWindow::Days(from, through)
    } else {
        ReportWindow::Retry
    }
}

const DAY_FORMAT: &[time::format_description::BorrowedFormatItem<'static>] =
    format_description!("[year]-[month]-[day]");

/// The plane's daily usage from the UTC day of `start` on, one read for every
/// window a caller tallies.
struct Days {
    after: String,
    rows: Vec<UsageDay>,
}

async fn days(storage: &impl Storage, tenant: &str, start: i64) -> Option<Days> {
    let after = utc_day(start - DAY)?.format(DAY_FORMAT).ok()?;
    let rows = storage
        .usage_days(tenant, Some(&after), None, 32)
        .await
        .ok()?
        .items;
    Some(Days { after, rows })
}

impl Days {
    /// The traffic of the UTC days `[start, end)`, if each has exactly one
    /// final row.
    fn traffic(&self, start: i64, end: i64) -> Option<Traffic> {
        let expected = full_days(start, end)?;
        let first = utc_day(start)?;
        let end = utc_day(end)?;
        let mut days = BTreeMap::new();
        for row in &self.rows {
            let date = Date::parse(&row.day, DAY_FORMAT).ok()?;
            if date >= end {
                break;
            }
            if row.day <= self.after {
                return None;
            }
            if date < first {
                continue;
            }
            if row.status != UsageDayStatus::Final
                || days
                    .insert(
                        date,
                        (
                            u64::try_from(row.requests_approx).ok()?,
                            u128::try_from(row.downloaded_bytes).ok()?,
                        ),
                    )
                    .is_some()
            {
                return None;
            }
        }
        if days.len() != expected {
            return None;
        }
        let mut total = Traffic::default();
        for (requests, downloads) in days.into_values() {
            total.requests = total.requests.checked_add(requests)?;
            total.downloads += downloads;
        }
        (total.requests <= MAX_SAFE_INT).then_some(total)
    }
}

async fn traffic(storage: &StoragePlane, tenant: &str, start: i64, end: i64) -> Option<Traffic> {
    full_days(start, end)?;
    days(storage, tenant, start).await?.traffic(start, end)
}

async fn measure(
    db: &impl Db,
    workspace: &str,
    start: i64,
    end: i64,
    traffic: Traffic,
) -> BillingResult<Option<Measured>> {
    let Some(days) = full_days(start, end) else {
        return Ok(None);
    };
    let rows = db::run(
        db,
        "SELECT stored_bytes FROM billing_storage_daily
         WHERE workspace_id = ?1 AND day >= ?2 AND day < ?3 ORDER BY day",
        vec![workspace.into(), start.into(), end.into()],
    )
    .await?
    .rows;
    if rows.len() != days {
        return Ok(None);
    }
    let mut storage_bytes = 0_u128;
    for row in rows {
        storage_bytes += u128::from(row.u64("stored_bytes")?);
    }
    let days = u128::try_from(days).map_err(|_| Fault::Unavailable)?;
    Ok(Some(Measured {
        storage_mb: rounded(storage_bytes, days * MB)?,
        storage_bytes,
        downloads: traffic.downloads,
        days,
    }))
}

pub(super) struct Display {
    pub storage_mb: Option<u64>,
    pub requests: Option<u64>,
}

/// What the billing page shows: whether Checkout's usage is ready, and this
/// month's measured usage. One read of the plane's daily usage serves both.
pub(super) async fn overview(
    db: &impl Db,
    storage: &StoragePlane,
    workspace: &str,
    tenant: &str,
    current: Option<&Usage>,
) -> BillingResult<(bool, Display)> {
    let end = now().div_euclid(DAY) * DAY;
    let start = month_start(end).ok_or(Fault::Unavailable)?;
    let (ready, requests) = month_traffic(
        storage,
        tenant,
        checkout_measurable(storage, current),
        start,
        end,
    )
    .await;
    let measured = measure(db, workspace, start, end, Traffic::default()).await?;
    Ok((
        ready,
        Display {
            storage_mb: measured.map(|value| value.storage_mb),
            requests,
        },
    ))
}

/// Midnight of the first day of the month that ends at midnight `end`.
fn month_start(end: i64) -> Option<i64> {
    Some(
        utc_day(end)?
            .replace_day(1)
            .ok()?
            .with_time(Time::MIDNIGHT)
            .assume_utc()
            .unix_timestamp(),
    )
}

/// Whether yesterday's traffic is final (when `checkout` asks), and the
/// requests of the month's full days `[start, end)`. On the first of the
/// month only yesterday is read.
async fn month_traffic(
    storage: &impl Storage,
    tenant: &str,
    checkout: bool,
    start: i64,
    end: i64,
) -> (bool, Option<u64>) {
    let yesterday = end - DAY;
    let month = full_days(start, end).is_some();
    if !checkout && !month {
        return (false, None);
    }
    let Some(days) = days(storage, tenant, start.min(yesterday)).await else {
        return (false, None);
    };
    (
        checkout && days.traffic(yesterday, end).is_some(),
        days.traffic(start, end).map(|value| value.requests),
    )
}

fn rounded(value: u128, denominator: u128) -> BillingResult<u64> {
    u64::try_from((value + denominator / 2) / denominator).map_err(|_| Fault::Unavailable)
}

fn quantities(
    measured: &Measured,
    plan: Plan,
    policy: &Policy,
) -> BillingResult<(Option<u64>, u64)> {
    let multiple = u128::from(policy.download_multiple);
    let allowance = plan
        .capacity_tb
        .map_or(measured.storage_bytes * multiple, |tb| {
            u128::from(tb) * 1_000_000_000_000 * multiple * measured.days
        });
    let overage = (measured.downloads * measured.days).saturating_sub(allowance);
    let overage_mb = rounded(overage, measured.days * MB)?;
    let storage_mb = plan.minimum_monthly_cents.map(|minimum| {
        let floor = (minimum * 1_000_000).div_ceil(plan.cents);
        measured.storage_mb.max(floor)
    });
    Ok((storage_mb, overage_mb))
}

pub(super) async fn sample(db: &impl Db, storage: &StoragePlane) -> BillingResult<()> {
    let time = now();
    let day = time.div_euclid(DAY) * DAY;
    let rows = db::run(db,
        "SELECT a.workspace_id, w.tenant_id FROM billing_accounts AS a INDEXED BY billing_accounts_sample
         JOIN api_workspaces AS w ON w.id = a.workspace_id AND w.state = 'active'
         WHERE a.next_sample_at <= ?1 ORDER BY a.next_sample_at, a.workspace_id LIMIT 16",
        vec![time.into()]).await?.rows;
    for row in rows {
        let workspace = row.text("workspace_id")?;
        let tenant = row.text("tenant_id")?;
        let usage = current(storage, &tenant).await;
        let mut batch = Vec::new();
        let next = if let Some(usage) = usage {
            batch.push(Stmt::new(
                "INSERT OR IGNORE INTO billing_storage_daily (workspace_id, day, stored_bytes) VALUES (?1, ?2, ?3)",
                vec![(&workspace).into(), day.into(), usage.stored_bytes.into()],
            ));
            day + DAY
        } else {
            time + 3600
        };
        batch.push(Stmt::new(
            "UPDATE billing_accounts SET next_sample_at = max(next_sample_at, ?2) WHERE workspace_id = ?1",
            vec![workspace.into(), next.into()],
        ));
        db.batch(&batch).await?;
    }
    Ok(())
}

pub(super) async fn report(
    db: &impl Db,
    env: &Env,
    storage: &StoragePlane,
    policy: &Policy,
) -> BillingResult<()> {
    let stripe = stripe_config(env)?;
    let time = now();
    let rows = db::run(
        db,
        "SELECT w.tenant_id, p.* FROM billing_usage_periods AS p
         JOIN api_workspaces AS w ON w.id = p.workspace_id AND w.state = 'active'
         WHERE p.end_at < ?3 AND p.end_at > ?2
           AND p.next_check_at BETWEEN 0 AND ?1
           AND NOT EXISTS (SELECT 1 FROM billing_meter_reports AS r
               WHERE r.workspace_id = p.workspace_id AND r.start_at = p.start_at)
         ORDER BY p.next_check_at, p.end_at, p.workspace_id LIMIT 8",
        // `end_at` before the next UTC midnight: the period's last day has ended.
        vec![
            time.into(),
            (time - 34 * DAY).into(),
            (time - time.rem_euclid(DAY) + DAY).into(),
        ],
    )
    .await?
    .rows;
    for row in rows {
        let next_check_at = enqueue(db, storage, &stripe, &row, policy, time)
            .await
            .unwrap_or_else(|_| {
                worker::console_error!("cron: billing usage report could not be prepared");
                time + 3600
            });
        db::run(
            db,
            "UPDATE billing_usage_periods SET next_check_at = ?3
            WHERE workspace_id = ?1 AND start_at = ?2 AND next_check_at >= 0 AND NOT EXISTS (
              SELECT 1 FROM billing_meter_reports AS r
              WHERE r.workspace_id = ?1 AND r.start_at = ?2)",
            vec![
                row.text("workspace_id")?.into(),
                row.i64("start_at")?.into(),
                next_check_at.into(),
            ],
        )
        .await?;
    }
    let pending = db::run(db,
        "SELECT r.*, p.subscription_id,
           CASE r.meter WHEN 'download' THEN p.download_meter_id
                        WHEN 'storage' THEN p.storage_meter_id END AS meter_id,
           (SELECT min(at) FROM (
              SELECT end_at AS at FROM (
                SELECT q.end_at FROM billing_usage_periods AS q
                 WHERE q.workspace_id = r.workspace_id AND q.subscription_id = p.subscription_id
                   AND q.start_at <= r.event_at ORDER BY q.start_at DESC LIMIT 1)
              UNION ALL
              SELECT q.start_at FROM billing_usage_periods AS q
               WHERE q.workspace_id = r.workspace_id AND q.subscription_id = p.subscription_id
                 AND q.start_at > r.event_at)) AS dated_end,
           (SELECT min(at) FROM (
              SELECT end_at AS at FROM (
                SELECT q.end_at FROM billing_usage_periods AS q
                 WHERE q.workspace_id = r.workspace_id AND q.subscription_id = p.subscription_id
                   AND q.start_at <= ?3 ORDER BY q.start_at DESC LIMIT 1)
              UNION ALL
              SELECT q.start_at FROM billing_usage_periods AS q
               WHERE q.workspace_id = r.workspace_id AND q.subscription_id = p.subscription_id
                 AND q.start_at > ?3)) AS current_end,
           a.subscription_id = p.subscription_id AND a.status IN ('active', 'past_due') AS live
         FROM billing_meter_reports AS r
         JOIN billing_usage_periods AS p ON p.workspace_id = r.workspace_id AND p.start_at = r.start_at
         JOIN billing_accounts AS a ON a.workspace_id = r.workspace_id
         LEFT JOIN billing_meter_delivery AS d ON r.identifier = d.identifier
         WHERE r.event_at > ?1 AND d.accepted_at IS NULL
           AND (d.first_attempt_at IS NULL OR d.first_attempt_at > ?2)
         ORDER BY coalesce(d.last_attempt_at, 0), r.event_at, r.identifier LIMIT 8",
        vec![(time - 34 * DAY).into(), (time - RETRY_WINDOW_SECS).into(), time.into()]).await?.rows;
    for row in pending {
        if deliver(db, &stripe, &row).await.is_err() {
            worker::console_error!("cron: billing meter event delivery failed");
        }
    }
    Ok(())
}

#[derive(Deserialize)]
struct Meter {
    id: String,
    status: String,
    event_name: String,
    default_aggregation: Aggregation,
    customer_mapping: CustomerMapping,
    value_settings: ValueSettings,
}

#[derive(Deserialize)]
struct Aggregation {
    formula: String,
}
#[derive(Deserialize)]
struct CustomerMapping {
    event_payload_key: String,
}
#[derive(Deserialize)]
struct ValueSettings {
    event_payload_key: String,
}

async fn meter_name(stripe: &stripe::Stripe, id: &str) -> BillingResult<String> {
    if !stripe::object_id(id, "mtr_") {
        return Err(Fault::Unavailable);
    }
    let meter: Meter = stripe.get(&format!("/billing/meters/{id}")).await?;
    if meter.id != id
        || meter.status != "active"
        || meter.default_aggregation.formula != "sum"
        || meter.customer_mapping.event_payload_key != "stripe_customer_id"
        || meter.value_settings.event_payload_key != "value"
        || meter.event_name.is_empty()
        || meter.event_name.len() > 100
    {
        return Err(Fault::Unavailable);
    }
    Ok(meter.event_name)
}

async fn enqueue(
    db: &impl Db,
    storage: &StoragePlane,
    stripe: &stripe::Stripe,
    row: &Row,
    policy: &Policy,
    time: i64,
) -> BillingResult<i64> {
    let start = row.i64("start_at")?;
    let end = row.i64("end_at")?;
    let workspace = row.text("workspace_id")?;
    let customer = row.text("customer_id")?;
    // `first`: no earlier period of this subscription. `next`: the period
    // after this one. `billed`: the day after the last day any earlier
    // reported period of the workspace covered. A reported period is never
    // checked again, so its `next_check_at` keeps the end of its report's days.
    let bounds = db::one(
        db,
        "SELECT NOT EXISTS (SELECT 1 FROM billing_usage_periods
              WHERE workspace_id = ?1 AND subscription_id = ?2 AND start_at < ?3) AS first,
           (SELECT min(start_at) FROM billing_usage_periods
              WHERE workspace_id = ?1 AND start_at > ?3) AS next,
           (SELECT max(p.next_check_at) FROM billing_usage_periods AS p
              WHERE p.workspace_id = ?1 AND p.start_at < ?3 AND EXISTS (
                SELECT 1 FROM billing_meter_reports AS r
                WHERE r.workspace_id = p.workspace_id AND r.start_at = p.start_at)) AS billed",
        vec![
            (&workspace).into(),
            row.text("subscription_id")?.into(),
            start.into(),
        ],
    )
    .await?
    .ok_or(Fault::Unavailable)?;
    let at = |name: &str| -> BillingResult<Option<i64>> {
        Ok(bounds
            .opt_u64(name)?
            .and_then(|value| i64::try_from(value).ok()))
    };
    let days = match report_window(
        start,
        end,
        bounds.i64("first")? == 1,
        at("next")?,
        at("billed")?,
        time,
    ) {
        ReportWindow::Days(from, through) => (from, through),
        ReportWindow::Retry => return Ok(time + 3600),
        ReportWindow::Empty => return Ok(EMPTY_PERIOD),
    };
    let measured = match traffic(storage, &row.text("tenant_id")?, days.0, days.1).await {
        Some(traffic) => measure(db, &workspace, days.0, days.1, traffic).await?,
        None => None,
    };
    let Some(measured) = measured else {
        // Usage stays unbilled until every day has a snapshot and final
        // traffic. Two days late, that needs a person and reconciliation.
        if time > days.1 + 2 * DAY {
            worker::console_error!("cron: billing usage report is missing daily usage");
        }
        return Ok(time + 3600);
    };
    let plan = Plan::from_row(row)?;
    let (storage_mb, download_mb) = quantities(&measured, plan, policy)?;
    let mut events = vec![(
        "download",
        meter_name(stripe, &row.text("download_meter_id")?).await?,
        download_mb,
    )];
    if let Some(storage_mb) = storage_mb {
        let meter = meter_name(stripe, &row.text("storage_meter_id")?).await?;
        if events[0].1 == meter {
            return Err(Fault::Unavailable);
        }
        events.push(("storage", meter, storage_mb));
    }
    // Every write in the transaction checks that the period is still eligible
    // and no other report covers these days. `?2`, `?3`: workspace and period
    // start. `?9`, `?10`: the report's days.
    const CAN_ENQUEUE: &str = "EXISTS (
        SELECT 1 FROM billing_usage_periods AS x
        WHERE x.workspace_id = ?2 AND x.start_at = ?3 AND x.next_check_at >= 0)
      AND NOT EXISTS (
        SELECT 1 FROM billing_usage_periods AS y
        WHERE y.workspace_id = ?2 AND y.start_at <> ?3
          AND y.next_check_at > ?9 AND y.start_at - y.start_at % 86400 < ?10
          AND EXISTS (SELECT 1 FROM billing_meter_reports AS r
                      WHERE r.workspace_id = y.workspace_id AND r.start_at = y.start_at))";
    let statements = events.into_iter().map(|(meter, event, quantity)| {
        Ok(Stmt::new(
            format!("INSERT INTO billing_meter_reports
              (identifier, workspace_id, start_at, meter, event_name, quantity, event_at, customer_id)
             SELECT ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8 WHERE {CAN_ENQUEUE}
             ON CONFLICT(workspace_id, start_at, meter) DO NOTHING"),
            vec![format!("kofra-{workspace}-{start}-{meter}").into(), (&workspace).into(), start.into(),
              meter.into(), event.into(), i64::try_from(quantity).map_err(|_| Fault::Unavailable)?.into(),
              time.into(), (&customer).into(), days.0.into(), days.1.into()],
        ))
    }).collect::<BillingResult<Vec<_>>>()?;
    // The watermark is written first, under the same condition and only while
    // no report exists for this period, so a run that lost the race can't move
    // it.
    let mut batch = vec![Stmt::new(
        format!(
            "UPDATE billing_usage_periods SET next_check_at = ?1
         WHERE workspace_id = ?2 AND start_at = ?3 AND NOT EXISTS (
           SELECT 1 FROM billing_meter_reports AS r WHERE r.workspace_id = ?2 AND r.start_at = ?3)
           AND {CAN_ENQUEUE}"
        ),
        vec![
            days.1.into(),
            (&workspace).into(),
            start.into(),
            kofra_store::Value::Null,
            kofra_store::Value::Null,
            kofra_store::Value::Null,
            kofra_store::Value::Null,
            kofra_store::Value::Null,
            days.0.into(),
            days.1.into(),
        ],
    )];
    batch.extend(statements);
    db.batch(&batch).await?;
    Ok(time + 3600)
}

async fn deliver(db: &impl Db, stripe: &stripe::Stripe, row: &Row) -> BillingResult<()> {
    let identifier = row.text("identifier")?;
    let time = now();
    // The end of the subscription period the event is dated in, once known: its
    // recorded end, or the start of a later period that replaced it.
    let dated_end = row
        .opt_u64("dated_end")?
        .and_then(|end| i64::try_from(end).ok());
    // The end of the subscription period open now: a re-dated event lands in it.
    let current_end = row
        .opt_u64("current_end")?
        .and_then(|end| i64::try_from(end).ok());
    // Nothing is sent in the last minutes of either period, so an event can't
    // reach Stripe dated in a period that closed while it was in flight.
    if [dated_end, current_end]
        .into_iter()
        .flatten()
        .any(|end| (end - CLOSE_HOLD_SECS..end).contains(&time))
    {
        return Ok(());
    }
    let delivery = db::one(
        db,
        "INSERT INTO billing_meter_delivery (identifier, first_attempt_at, last_attempt_at) VALUES (?1, ?2, ?2)
         ON CONFLICT(identifier) DO UPDATE SET last_attempt_at = excluded.last_attempt_at
         RETURNING first_attempt_at, accepted_at",
        vec![(&identifier).into(), time.into()],
    )
    .await?
    .ok_or(Fault::Unavailable)?;
    // Stripe deduplicates for 24 hours. After that, an ambiguous attempt
    // requires a manual reconciliation with the meter summary.
    if delivery.opt_u64("accepted_at")?.is_some()
        || time >= delivery.i64("first_attempt_at")? + RETRY_WINDOW_SECS
    {
        return Ok(());
    }
    // Only the workspace's live subscription is billed: an ended or replaced
    // subscription has no next invoice of its own, and a late event would land
    // on another subscription's. Such an event is left for reconciliation.
    if row.opt_u64("live")? != Some(1) {
        return leave_for_reconciliation(db, identifier, time).await;
    }
    // A retry keeps its time, and so its idempotent replay, while the period it
    // is dated in is open. After that Stripe would accept the event without
    // billing it, so the retry is dated now and billed on the subscription's
    // next invoice. If the earlier attempt did arrive, Stripe refuses the
    // repeated identifier, which we can leave for reconciliation immediately.
    let mut event_at = row.i64("event_at")?;
    let original_at = event_at;
    if dated_end.is_some_and(|end| time >= end) {
        event_at = time;
    }
    let customer = row.text("customer_id")?;
    // Stripe can close a period before a webhook updates D1. Confirm the
    // timestamp against the actual metered item before sending or re-dating.
    let window = webhook::meter_window(
        stripe,
        &row.text("subscription_id")?,
        &customer,
        &row.text("meter_id")?,
    )
    .await?;
    if !window.contains(&event_at) {
        return Err(Fault::Unavailable);
    }
    if event_at != original_at {
        // A concurrent run can re-date or acknowledge the report while the
        // Stripe lookup is in flight. Its persisted timestamp wins.
        let updated = db::run(
            db,
            "UPDATE billing_meter_reports SET event_at = ?2 WHERE identifier = ?1 AND event_at = ?3
             AND EXISTS (SELECT 1 FROM billing_meter_delivery WHERE identifier = ?1 AND accepted_at IS NULL)",
            vec![(&identifier).into(), event_at.into(), original_at.into()],
        )
        .await?;
        if updated.changes != 1 {
            return Ok(());
        }
    }
    let timestamp = event_at.to_string();
    let quantity = row.i64("quantity")?.to_string();
    let event = row.text("event_name")?;
    let key = format!("{identifier}-{timestamp}");
    let fields = [
        ("identifier", identifier.as_str()),
        ("timestamp", &timestamp),
        ("event_name", &event),
        ("payload[stripe_customer_id]", &customer),
        ("payload[value]", &quantity),
    ];
    let send_at = now();
    if !window.contains(&send_at) || window.end - send_at <= CLOSE_HOLD_SECS {
        return Ok(());
    }
    // Abandon the request well inside the hold before the period closes, so
    // Stripe either receives it while the period is open or not at all.
    let send = stripe.meter_event(&identifier, &fields, &key);
    let timer = worker::Delay::from(std::time::Duration::from_secs(SEND_DEADLINE_SECS));
    let answer = match futures_util::future::select(Box::pin(send), Box::pin(timer)).await {
        futures_util::future::Either::Left((answer, _)) => answer?,
        futures_util::future::Either::Right(_) => return Err(Fault::Unavailable),
    };
    if matches!(answer, stripe::MeterEventDelivery::Duplicate) {
        return leave_for_reconciliation(db, identifier, time).await;
    }
    // A reply for an older timestamp cannot confirm the report's new one.
    db::run(
        db,
        "UPDATE billing_meter_delivery SET accepted_at = ?2 WHERE identifier = ?1 AND accepted_at IS NULL
         AND EXISTS (SELECT 1 FROM billing_meter_reports WHERE identifier = ?1 AND event_at = ?3)",
        vec![identifier.into(), now().into(), event_at.into()],
    )
    .await?;
    Ok(())
}

async fn leave_for_reconciliation(
    db: &impl Db,
    identifier: String,
    time: i64,
) -> BillingResult<()> {
    // Expire retries without recording an acknowledgment. A Stripe duplicate
    // gives us neither the original event time nor the invoice it reached.
    let retired = db::run(
        db,
        "UPDATE billing_meter_delivery SET first_attempt_at = min(first_attempt_at, ?2)
         WHERE identifier = ?1 AND accepted_at IS NULL",
        vec![identifier.into(), (time - RETRY_WINDOW_SECS).into()],
    )
    .await?;
    if retired.changes > 0 {
        worker::console_error!("cron: billing usage left for reconciliation");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use kofra_api_core::{memory::Memory, ports::StorageError};

    // 2026-11-01T00:00:00Z and 2026-11-05T00:00:00Z.
    const NOV_1: i64 = 1_793_491_200;
    const NOV_5: i64 = NOV_1 + 4 * DAY;

    fn plane(days: &[(&str, &str, i64)]) -> Memory {
        let memory = Memory::new(0);
        memory.storage.add_tenant("t_a");
        for (day, status, requests) in days {
            memory.storage.add_usage_day(
                "t_a",
                serde_json::from_value(serde_json::json!({
                    "day": day, "status": status, "requests_approx": requests,
                    "downloaded_bytes": 10, "uploaded_bytes": 0, "peak_stored_bytes": 0,
                }))
                .unwrap(),
            );
        }
        // Any second read of the plane fails.
        memory.storage.fail_skip.set(1);
        memory.storage.fail_next.set(Some(StorageError::Upstream));
        memory
    }

    fn month(memory: &Memory, checkout: bool, start: i64, end: i64) -> (bool, Option<u64>) {
        let result =
            pollster::block_on(month_traffic(&memory.storage, "t_a", checkout, start, end));
        assert!(
            memory.storage.fail_next.get().is_some(),
            "one read of the plane"
        );
        result
    }

    #[test]
    fn one_read_serves_checkout_and_the_month() {
        let memory = plane(&[
            ("2026-10-31", "final", 1000),
            ("2026-11-01", "final", 1),
            ("2026-11-02", "final", 2),
            ("2026-11-03", "final", 4),
            ("2026-11-04", "final", 8),
            ("2026-11-05", "provisional", 16),
        ]);
        assert_eq!(month(&memory, true, NOV_1, NOV_5), (true, Some(15)));
    }

    #[test]
    fn an_unfinished_earlier_day_leaves_checkout_ready() {
        let memory = plane(&[
            ("2026-11-01", "final", 1),
            ("2026-11-02", "provisional", 2),
            ("2026-11-03", "final", 4),
            ("2026-11-04", "final", 8),
        ]);
        assert_eq!(month(&memory, true, NOV_1, NOV_5), (true, None));
        let memory = plane(&[("2026-11-01", "final", 1), ("2026-11-03", "final", 4)]);
        assert_eq!(month(&memory, true, NOV_1, NOV_5), (false, None));
    }

    #[test]
    fn the_first_of_the_month_reads_only_yesterday() {
        let memory = plane(&[("2026-10-30", "final", 2), ("2026-10-31", "final", 3)]);
        assert_eq!(month(&memory, true, NOV_1, NOV_1), (true, None));
        let memory = plane(&[("2026-10-31", "provisional", 3)]);
        assert_eq!(month(&memory, true, NOV_1, NOV_1), (false, None));
    }

    #[test]
    fn the_month_alone_is_read_without_checkout() {
        let memory = plane(&[
            ("2026-11-01", "final", 1),
            ("2026-11-02", "final", 2),
            ("2026-11-03", "final", 4),
            ("2026-11-04", "final", 8),
        ]);
        assert_eq!(month(&memory, false, NOV_1, NOV_5), (false, Some(15)));
        let memory = plane(&[]);
        assert_eq!(month(&memory, false, NOV_1, NOV_1), (false, None));
        // Nothing was read at all.
        assert_eq!(memory.storage.fail_skip.get(), 1);
    }

    #[test]
    fn a_day_before_the_read_is_refused() {
        let row = |day: &str| -> UsageDay {
            serde_json::from_value(serde_json::json!({
                "day": day, "status": "final", "requests_approx": 1,
                "downloaded_bytes": 0, "uploaded_bytes": 0, "peak_stored_bytes": 0,
            }))
            .unwrap()
        };
        let mut days = Days {
            after: "2026-10-31".into(),
            rows: vec![row("2026-11-01")],
        };
        assert_eq!(
            days.traffic(NOV_1, NOV_1 + DAY).map(|t| t.requests),
            Some(1)
        );
        // The plane answered a day it was not asked for: the whole read is refused.
        days.rows.insert(0, row("2026-10-31"));
        assert!(days.traffic(NOV_1, NOV_1 + DAY).is_none());
    }

    #[test]
    fn billing_uses_raw_average_before_the_minimum_and_rounds_once() {
        let measured = Measured {
            storage_mb: 100_000,
            storage_bytes: 100_000_000_000 * 31,
            downloads: 301_500_000_000,
            days: 31,
        };
        assert_eq!(
            quantities(
                &measured,
                Plan::find(&super::super::tests::test_policy(), "storage-1m").unwrap(),
                &super::super::tests::test_policy()
            )
            .unwrap(),
            (Some(166_667), 1500)
        );
        assert_eq!(
            quantities(
                &measured,
                Plan::find(&super::super::tests::test_policy(), "vault-12m").unwrap(),
                &super::super::tests::test_policy()
            )
            .unwrap(),
            (None, 0)
        );
    }

    #[test]
    fn partial_days_cannot_be_billed_using_whole_day_traffic() {
        let start = 20_000 * DAY;
        assert_eq!(full_days(start, start + 31 * DAY), Some(31));
        assert_eq!(full_days(start + 3600, start + 31 * DAY + 3600), None);
    }

    #[test]
    fn a_checkout_period_is_billed_for_the_utc_days_it_covers_once_they_end() {
        let midnight = 20_000 * DAY;
        // A Checkout at 13:37 UTC renews at 13:37 a month later.
        let start = midnight + 13 * 3600 + 37 * 60;
        let end = start + 31 * DAY;
        let last = midnight + 31 * DAY;
        // The first period skips the Checkout day; a renewal includes its first day.
        assert_eq!(
            report_window(start, end, true, None, None, last - 1),
            ReportWindow::Retry
        );
        assert_eq!(
            report_window(start, end, true, None, None, last),
            ReportWindow::Days(midnight + DAY, last)
        );
        assert_eq!(
            report_window(start, end, false, None, None, end + DAY),
            ReportWindow::Days(midnight, last)
        );
        // The next period starts on the day this one left out.
        assert_eq!(
            report_window(end, end + 30 * DAY, false, None, None, end + 31 * DAY),
            ReportWindow::Days(last, last + 30 * DAY)
        );
        // An aligned period reports as soon as it ends, first or not.
        for first in [true, false] {
            assert_eq!(
                report_window(midnight, last, first, None, None, last),
                ReportWindow::Days(midnight, last)
            );
        }
        // A malformed or excessively long window stays out of delivery.
        assert_eq!(
            report_window(start, start + 32 * DAY, false, None, None, start + 40 * DAY),
            ReportWindow::Retry
        );
        assert_eq!(
            report_window(end, start, false, None, None, end + DAY),
            ReportWindow::Retry
        );
        // A billing cycle reset on day 14 cuts the stale period at that day.
        let reset = midnight + 14 * DAY + 600;
        assert_eq!(
            report_window(start, end, false, Some(reset), None, end),
            ReportWindow::Days(midnight, midnight + 14 * DAY)
        );
        assert_eq!(
            report_window(reset, reset + 31 * DAY, true, None, None, reset + 31 * DAY),
            ReportWindow::Days(midnight + 15 * DAY, midnight + 45 * DAY)
        );
        // A reset whose webhook arrived after the stale period was reported
        // starts after every day that report could have covered.
        assert_eq!(
            report_window(
                reset,
                reset + 31 * DAY,
                false,
                None,
                Some(last),
                reset + 31 * DAY
            ),
            ReportWindow::Days(last, midnight + 45 * DAY)
        );
        // A normal renewal leaves the days unchanged.
        assert_eq!(
            report_window(start, end, false, Some(end), None, end),
            ReportWindow::Days(midnight, last)
        );
    }

    #[test]
    fn only_durable_bounds_retire_an_empty_window() {
        let midnight = 20_000 * DAY;
        let start = midnight + 3600;
        let end = start + 30 * DAY;
        let time = end + DAY;
        let same_day_reset = start + 3600;
        assert_eq!(
            report_window(start, end, true, Some(same_day_reset), None, time),
            ReportWindow::Empty
        );
        assert_eq!(
            report_window(start, end, false, None, Some(midnight + 31 * DAY), time),
            ReportWindow::Empty
        );
        assert_eq!(
            report_window(start, start + 3600, false, None, None, time),
            ReportWindow::Empty
        );
        // An older period arriving later can make the opening day billable.
        assert_eq!(
            report_window(start, start + DAY, true, None, None, time),
            ReportWindow::Retry
        );
        let next_day_reset = same_day_reset + DAY;
        assert_eq!(
            report_window(start, end, true, Some(next_day_reset), None, time),
            ReportWindow::Retry
        );
        assert_eq!(
            report_window(start, end, false, Some(next_day_reset), None, time),
            ReportWindow::Days(midnight, midnight + DAY)
        );
    }
}
