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
const EMPTY_PERIOD: i64 = -1;
const CLOSE_HOLD_SECS: i64 = 300;
const SEND_DEADLINE_SECS: u64 = 60;
const RETRY_WINDOW_SECS: i64 = 23 * 3600;
const _: () = assert!(SEND_DEADLINE_SECS as i64 * 2 <= CLOSE_HOLD_SECS);

const CAN_ENQUEUE: &str = "EXISTS (
        SELECT 1 FROM billing_usage_periods AS x
        WHERE x.workspace_id = ?2 AND x.start_at = ?3 AND x.next_check_at >= 0)
      AND NOT EXISTS (
        SELECT 1 FROM billing_usage_periods AS y
        WHERE y.workspace_id = ?2 AND y.start_at <> ?3
          AND y.next_check_at > ?9 AND y.start_at - y.start_at % 86400 < ?10
          AND EXISTS (SELECT 1 FROM billing_meter_reports AS r
                      WHERE r.workspace_id = y.workspace_id AND r.start_at = y.start_at))";

pub(super) async fn current(storage: &StoragePlane, tenant: &str) -> Option<Usage> {
    if matches!(storage, StoragePlane::Stub(_)) {
        return None;
    }
    storage.usage(tenant).await.ok()
}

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

enum Billable {
    Metered(Measured),
    Fixed { downloads: u128, days: u128 },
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
    if start <= 0
        || start % DAY != 0
        || end % DAY != 0
        || !(DAY..=super::MAX_PERIOD_DAYS * DAY).contains(&duration)
    {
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

/// Stripe starts a period at the Checkout instant, so it rarely falls on
/// midnight.
///
/// Stripe computes a renewal invoice's metered lines when it creates the
/// invoice and ignores events dated in a period that has already ended, so
/// [`deliver_at`] dates each attempt when it sends it: a timely report is billed
/// on the period's own invoice and a late one on the next, never dropped.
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

struct Days {
    after: String,
    rows: Vec<UsageDay>,
}

async fn days(storage: &impl Storage, tenant: &str, start: i64) -> Option<Days> {
    let after = utc_day(start - DAY)?.format(DAY_FORMAT).ok()?;
    let rows = storage
        .usage_days(
            tenant,
            Some(&after),
            None,
            (super::MAX_PERIOD_DAYS + 1) as usize,
        )
        .await
        .ok()?
        .items;
    Some(Days { after, rows })
}

impl Days {
    fn traffic(&self, start: i64, end: i64) -> Option<Traffic> {
        let expected = full_days(start, end)?;
        let first = utc_day(start)?;
        let end = utc_day(end)?;
        let mut days = BTreeMap::new();
        for row in &self.rows {
            let date = Date::parse(&row.day, DAY_FORMAT).ok()?;
            if row.day <= self.after {
                return None;
            }
            if date >= end || date < first {
                continue;
            }
            let requests = u64::try_from(row.requests_approx).ok()?;
            let downloaded = u64::try_from(row.downloaded_bytes)
                .ok()
                .filter(|&bytes| bytes <= MAX_SAFE_INT)?;
            if row.status != UsageDayStatus::Final
                || days
                    .insert(date, (requests, u128::from(downloaded)))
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
    let out = value
        .checked_add(denominator / 2)
        .ok_or(Fault::Unavailable)?
        / denominator;
    u64::try_from(out)
        .ok()
        .filter(|&mb| mb <= MAX_SAFE_INT)
        .ok_or(Fault::Unavailable)
}

fn quantities(
    measured: &Billable,
    plan: Plan,
    policy: &Policy,
) -> BillingResult<(Option<u64>, u64)> {
    let multiple = u128::from(policy.download_multiple);
    match (measured, plan.capacity_tb) {
        (Billable::Fixed { downloads, days }, Some(tb)) => {
            let allowance = u128::from(tb)
                .checked_mul(1_000_000_000_000)
                .and_then(|v| v.checked_mul(multiple))
                .and_then(|v| v.checked_mul(*days))
                .ok_or(Fault::Unavailable)?;
            let overage = downloads
                .checked_mul(*days)
                .ok_or(Fault::Unavailable)?
                .saturating_sub(allowance);
            let overage_mb = rounded(overage, days * MB)?;
            Ok((None, overage_mb))
        }
        (Billable::Metered(measured), None) => {
            let allowance = measured
                .storage_bytes
                .checked_mul(multiple)
                .ok_or(Fault::Unavailable)?;
            let overage = measured
                .downloads
                .checked_mul(measured.days)
                .ok_or(Fault::Unavailable)?
                .saturating_sub(allowance);
            let overage_mb = rounded(overage, measured.days * MB)?;
            let minimum = plan.minimum_monthly_cents.ok_or(Fault::Unavailable)?;
            if plan.cents == 0 {
                return Err(Fault::Unavailable);
            }
            let floor = minimum
                .checked_mul(1_000_000)
                .ok_or(Fault::Unavailable)?
                .div_ceil(plan.cents);
            let storage_mb = measured.storage_mb.max(floor);
            if storage_mb > MAX_SAFE_INT {
                return Err(Fault::Unavailable);
            }
            Ok((Some(storage_mb), overage_mb))
        }
        _ => Err(Fault::Unavailable),
    }
}

pub(super) async fn sample(db: &impl Db, storage: &StoragePlane) -> BillingResult<()> {
    sample_at(db, storage, now()).await
}

async fn sample_at(db: &impl Db, storage: &StoragePlane, time: i64) -> BillingResult<()> {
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
            vec![(&workspace).into(), next.into()],
        ));
        if db.batch(&batch).await.is_err() {
            #[cfg(target_arch = "wasm32")]
            worker::console_error!("cron: billing storage sample write failed");
            let _ = db::run(
                db,
                "UPDATE billing_accounts SET next_sample_at = max(next_sample_at, ?2) WHERE workspace_id = ?1",
                vec![workspace.into(), (time + 3600).into()],
            )
            .await;
        }
    }
    Ok(())
}

/// Only a webhook records the next period. Without one, that period's usage is
/// never billed, so report it once Stripe has had two days to retry.
async fn report_missing_periods(db: &impl Db, time: i64) -> BillingResult<()> {
    let ended = vec![(time - 34 * DAY).into(), (time - 2 * DAY).into()];
    let missing = db::run(db, include_str!("missing-period.sql"), ended).await?;
    for _ in missing.rows {
        worker::console_error!("cron: billing usage period is missing");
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
    report_missing_periods(db, time).await?;
    let rows = db::run(
        db,
        "SELECT w.tenant_id, p.* FROM billing_usage_periods AS p
         JOIN api_workspaces AS w ON w.id = p.workspace_id AND w.state = 'active'
         WHERE min(p.end_at, coalesce((SELECT min(q.start_at) FROM billing_usage_periods AS q
               WHERE q.workspace_id = p.workspace_id AND q.start_at > p.start_at), p.end_at)) < ?3
           AND p.end_at > ?2
           AND p.next_check_at BETWEEN 0 AND ?1
           AND NOT EXISTS (SELECT 1 FROM billing_meter_reports AS r
               WHERE r.workspace_id = p.workspace_id AND r.start_at = p.start_at)
         ORDER BY p.next_check_at, p.end_at, p.workspace_id LIMIT 8",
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
    deliver_pending(db, &stripe, now).await
}

trait MeterClient {
    async fn meter_window(
        &self,
        subscription_id: &str,
        customer_id: &str,
        meter_id: &str,
    ) -> BillingResult<std::ops::Range<i64>>;

    async fn send_meter_event(
        &self,
        identifier: &str,
        fields: &[(&str, &str)],
        idempotency_key: &stripe::CreateKey,
    ) -> BillingResult<stripe::MeterEventDelivery>;
}

impl MeterClient for stripe::Stripe {
    async fn meter_window(
        &self,
        subscription_id: &str,
        customer_id: &str,
        meter_id: &str,
    ) -> BillingResult<std::ops::Range<i64>> {
        webhook::meter_window(self, subscription_id, customer_id, meter_id).await
    }

    async fn send_meter_event(
        &self,
        identifier: &str,
        fields: &[(&str, &str)],
        idempotency_key: &stripe::CreateKey,
    ) -> BillingResult<stripe::MeterEventDelivery> {
        let send = self.meter_event(identifier, fields, idempotency_key);
        let timer = worker::Delay::from(std::time::Duration::from_secs(SEND_DEADLINE_SECS));
        match futures_util::future::select(Box::pin(send), Box::pin(timer)).await {
            futures_util::future::Either::Left((answer, _)) => answer,
            futures_util::future::Either::Right(_) => Err(Fault::Unavailable),
        }
    }
}

async fn deliver_pending(
    db: &impl Db,
    client: &impl MeterClient,
    clock: impl Fn() -> i64,
) -> BillingResult<()> {
    let time = clock();
    // Stripe keeps metering a subscription without a usable card, so only its storage access stops.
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
           a.subscription_id = p.subscription_id AND a.status IN ('active', 'past_due', 'card_missing') AS live
         FROM billing_meter_reports AS r
         JOIN billing_usage_periods AS p ON p.workspace_id = r.workspace_id AND p.start_at = r.start_at
         JOIN billing_accounts AS a ON a.workspace_id = r.workspace_id
         LEFT JOIN billing_meter_delivery AS d ON r.identifier = d.identifier
         WHERE r.event_at > ?1 AND d.accepted_at IS NULL
           AND (d.first_attempt_at IS NULL OR d.first_attempt_at > ?2)
         ORDER BY coalesce(d.last_attempt_at, 0), r.event_at, r.identifier LIMIT 8",
        vec![(time - 34 * DAY).into(), (time - RETRY_WINDOW_SECS).into(), time.into()]).await?.rows;
    for row in pending {
        if deliver_at(db, client, &row, &clock).await.is_err() {
            #[cfg(target_arch = "wasm32")]
            worker::console_error!("cron: billing meter event delivery failed");
        }
    }
    Ok(())
}

#[derive(Deserialize)]
struct Meter {
    id: String,
    livemode: bool,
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
    #[serde(rename = "type")]
    kind: String,
    event_payload_key: String,
}
#[derive(Deserialize)]
struct ValueSettings {
    event_payload_key: String,
}

impl Meter {
    fn valid(&self, id: &str, live: bool) -> bool {
        self.id == id
            && self.livemode == live
            && self.status == "active"
            && self.default_aggregation.formula == "sum"
            && self.customer_mapping.kind == "by_id"
            && self.customer_mapping.event_payload_key == "stripe_customer_id"
            && self.value_settings.event_payload_key == "value"
            && !self.event_name.is_empty()
            && self.event_name.len() <= 100
    }
}

async fn meter_name(stripe: &stripe::Stripe, id: &str) -> BillingResult<String> {
    if !stripe::object_id(id, "mtr_") {
        return Err(Fault::Unavailable);
    }
    let meter: Meter = stripe.get(&format!("/billing/meters/{id}")).await?;
    if !meter.valid(id, stripe.live) {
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
    let bounds = db::one(
        db,
        "SELECT (NOT EXISTS (SELECT 1 FROM billing_usage_periods
              WHERE workspace_id = ?1 AND subscription_id = ?2 AND start_at < ?3)
           AND NOT EXISTS (SELECT 1 FROM billing_accounts
              WHERE workspace_id = ?1 AND subscription_id = ?2
                AND contract_started_at IS NOT NULL
                AND contract_started_at < ?3 - ?3 % 86400)) AS first,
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
    let plan = Plan::from_row(row)?;
    let measured = match traffic(storage, &row.text("tenant_id")?, days.0, days.1).await {
        Some(traffic) => measure_for_plan(db, &workspace, days.0, days.1, traffic, &plan).await?,
        None => None,
    };
    let Some(measured) = measured else {
        if time > days.1 + 2 * DAY {
            worker::console_error!("cron: billing usage report is missing daily usage");
        }
        return Ok(time + 3600);
    };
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
    let batch = report_batch(&workspace, &customer, start, days, time, events)?;
    db.batch(&batch).await?;
    Ok(time + 3600)
}

async fn measure_for_plan(
    db: &impl Db,
    workspace: &str,
    start: i64,
    end: i64,
    traffic: Traffic,
    plan: &Plan,
) -> BillingResult<Option<Billable>> {
    if plan.capacity_tb.is_some() {
        let Some(days) = full_days(start, end) else {
            return Ok(None);
        };
        return Ok(Some(Billable::Fixed {
            downloads: traffic.downloads,
            days: u128::try_from(days).map_err(|_| Fault::Unavailable)?,
        }));
    }
    Ok(measure(db, workspace, start, end, traffic)
        .await?
        .map(Billable::Metered))
}

fn report_batch(
    workspace: &str,
    customer: &str,
    start: i64,
    days: (i64, i64),
    time: i64,
    events: Vec<(&'static str, String, u64)>,
) -> BillingResult<Vec<Stmt>> {
    let mut batch = vec![Stmt::new(
        format!(
            "UPDATE billing_usage_periods SET next_check_at = ?1
         WHERE workspace_id = ?2 AND start_at = ?3 AND NOT EXISTS (
           SELECT 1 FROM billing_meter_reports AS r WHERE r.workspace_id = ?2 AND r.start_at = ?3)
           AND {CAN_ENQUEUE}"
        ),
        vec![
            days.1.into(),
            workspace.into(),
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
    for (meter, event, quantity) in events {
        if quantity > MAX_SAFE_INT {
            return Err(Fault::Unavailable);
        }
        batch.push(Stmt::new(
            format!("INSERT INTO billing_meter_reports
              (identifier, workspace_id, start_at, meter, event_name, quantity, event_at, customer_id)
             SELECT ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8 WHERE {CAN_ENQUEUE}
             ON CONFLICT(workspace_id, start_at, meter) DO NOTHING"),
            vec![format!("kofra-{workspace}-{start}-{meter}").into(), workspace.into(), start.into(),
              meter.into(), event.into(), i64::try_from(quantity).map_err(|_| Fault::Unavailable)?.into(),
              time.into(), customer.into(), days.0.into(), days.1.into()],
        ));
    }
    Ok(batch)
}

fn closing(end: Option<i64>, time: i64) -> bool {
    end.is_some_and(|end| (end - CLOSE_HOLD_SECS..end).contains(&time))
}

fn sendable(window: &std::ops::Range<i64>, at: i64) -> bool {
    window.contains(&at) && window.end - at > CLOSE_HOLD_SECS
}

#[derive(Debug, PartialEq, Eq)]
enum DeliveryPlan {
    Hold,
    Retry,
    Send(i64),
}

fn plan_delivery(
    original_at: i64,
    dated_end: Option<i64>,
    window: &std::ops::Range<i64>,
    time: i64,
) -> DeliveryPlan {
    if closing(Some(window.end), time) {
        return DeliveryPlan::Hold;
    }
    let event_at = if dated_end.is_some_and(|end| time >= end) || original_at < window.start {
        time
    } else {
        original_at
    };
    if !window.contains(&event_at) {
        return DeliveryPlan::Retry;
    }
    if !sendable(window, time) {
        return DeliveryPlan::Hold;
    }
    DeliveryPlan::Send(event_at)
}

async fn deliver_at(
    db: &impl Db,
    client: &impl MeterClient,
    row: &Row,
    clock: &impl Fn() -> i64,
) -> BillingResult<()> {
    let identifier = row.text("identifier")?;
    let time = clock();
    let dated_end = row
        .opt_u64("dated_end")?
        .and_then(|end| i64::try_from(end).ok());
    let current_end = row
        .opt_u64("current_end")?
        .and_then(|end| i64::try_from(end).ok());
    if closing(dated_end, time) || closing(current_end, time) {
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
    let first_attempt_at = delivery.i64("first_attempt_at")?;
    if delivery.opt_u64("accepted_at")?.is_some() || time >= first_attempt_at + RETRY_WINDOW_SECS {
        return Ok(());
    }
    if row.opt_u64("live")? != Some(1) {
        return leave_for_reconciliation(db, identifier, time).await;
    }
    let original_at = row.i64("event_at")?;
    let customer = row.text("customer_id")?;
    let window = client
        .meter_window(
            &row.text("subscription_id")?,
            &customer,
            &row.text("meter_id")?,
        )
        .await?;
    let send_at = clock();
    if send_at >= first_attempt_at + RETRY_WINDOW_SECS {
        return Ok(());
    }
    let event_at = match plan_delivery(original_at, dated_end, &window, send_at) {
        DeliveryPlan::Hold => return Ok(()),
        DeliveryPlan::Retry => return Err(Fault::Unavailable),
        DeliveryPlan::Send(at) => at,
    };
    if event_at != original_at {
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
    let key = stripe::CreateKey::meter_event(&identifier, event_at);
    let fields = [
        ("identifier", identifier.as_str()),
        ("timestamp", &timestamp),
        ("event_name", &event),
        ("payload[stripe_customer_id]", &customer),
        ("payload[value]", &quantity),
    ];
    if !sendable(&window, clock()) {
        return Ok(());
    }
    let answer = client.send_meter_event(&identifier, &fields, &key).await?;
    if matches!(answer, stripe::MeterEventDelivery::Duplicate) {
        return leave_for_reconciliation(db, identifier, time).await;
    }
    db::run(
        db,
        "UPDATE billing_meter_delivery SET accepted_at = ?2 WHERE identifier = ?1 AND accepted_at IS NULL
         AND EXISTS (SELECT 1 FROM billing_meter_reports WHERE identifier = ?1 AND event_at = ?3)",
        vec![identifier.into(), clock().into(), event_at.into()],
    )
    .await?;
    Ok(())
}

async fn leave_for_reconciliation(
    db: &impl Db,
    identifier: String,
    time: i64,
) -> BillingResult<()> {
    let retired = db::run(
        db,
        "INSERT INTO billing_meter_delivery (identifier, first_attempt_at, last_attempt_at)
         VALUES (?1, ?2, ?2)
         ON CONFLICT(identifier) DO UPDATE SET first_attempt_at = min(first_attempt_at, ?2)
         WHERE accepted_at IS NULL",
        vec![identifier.into(), (time - RETRY_WINDOW_SECS).into()],
    )
    .await?;
    if retired.changes > 0 {
        #[cfg(target_arch = "wasm32")]
        worker::console_error!("cron: billing usage left for reconciliation");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use kofra_api_core::{memory::Memory, ports::StorageError};

    mod known_broken;
    mod totals;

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
        days.rows.insert(0, row("2026-10-31"));
        assert!(days.traffic(NOV_1, NOV_1 + DAY).is_none());
    }

    #[test]
    fn billing_uses_raw_average_before_the_minimum_and_rounds_once() {
        let measured = Billable::Metered(Measured {
            storage_mb: 100_000,
            storage_bytes: 100_000_000_000 * 31,
            downloads: 301_500_000_000,
            days: 31,
        });
        assert_eq!(
            quantities(
                &measured,
                Plan::find(&super::super::tests::test_policy(), "storage-1m").unwrap(),
                &super::super::tests::test_policy()
            )
            .unwrap(),
            (Some(166_667), 1500)
        );
        let fixed = Billable::Fixed {
            downloads: 301_500_000_000,
            days: 31,
        };
        assert_eq!(
            quantities(
                &fixed,
                Plan::find(&super::super::tests::test_policy(), "vault-12m").unwrap(),
                &super::super::tests::test_policy()
            )
            .unwrap(),
            (None, 0)
        );
    }

    #[test]
    fn identical_daily_storage_bills_the_same_across_february_leap_year_and_december() {
        let policy = super::super::tests::test_policy();
        let payg = Plan::find(&policy, "storage-1m").unwrap();
        let vault = Plan::find(&policy, "vault-12m").unwrap();
        let daily_bytes: i64 = 300_000_000_000;
        let downloads: u128 = 901_500_000_000;
        let utc_midnight = |year, month| {
            Date::from_calendar_date(year, month, 1)
                .unwrap()
                .with_time(Time::MIDNIGHT)
                .assume_utc()
                .unix_timestamp()
        };
        for (start, end, expected_days) in [
            (
                utc_midnight(2026, time::Month::February),
                utc_midnight(2026, time::Month::March),
                28_usize,
            ),
            (
                utc_midnight(2028, time::Month::February),
                utc_midnight(2028, time::Month::March),
                29_usize,
            ),
            (
                utc_midnight(2026, time::Month::December),
                utc_midnight(2027, time::Month::January),
                31_usize,
            ),
        ] {
            let db = Fixed(vec![
                Row(vec![("stored_bytes".into(), daily_bytes.into())]);
                expected_days
            ]);
            let measured = pollster::block_on(measure(
                &db,
                "ws_a",
                start,
                end,
                Traffic {
                    requests: 100,
                    downloads,
                },
            ))
            .unwrap()
            .unwrap();
            assert_eq!(measured.days, expected_days as u128);
            assert_eq!(measured.storage_mb, 300_000);
            assert_eq!(measured.storage_mb / 1000, 300);
            let fixed = Billable::Fixed {
                downloads: measured.downloads,
                days: measured.days,
            };
            assert_eq!(
                quantities(&Billable::Metered(measured), payg.clone(), &policy).unwrap(),
                (Some(300_000), 1500)
            );
            assert_eq!(
                quantities(&fixed, vault.clone(), &policy).unwrap(),
                (None, 0)
            );
        }
    }

    struct Fixed(Vec<Row>);

    impl Db for Fixed {
        async fn run(&self, _: &Stmt) -> Result<kofra_store::Done, kofra_store::DbError> {
            Ok(kofra_store::Done {
                rows: self.0.clone(),
                changes: 0,
            })
        }

        async fn batch(&self, _: &[Stmt]) -> Result<Vec<kofra_store::Done>, kofra_store::DbError> {
            Err(kofra_store::DbError::Other)
        }
    }

    #[test]
    fn usage_stays_unbilled_until_every_day_has_a_snapshot_and_final_traffic() {
        let snapshots =
            |days: usize| Fixed(vec![Row(vec![("stored_bytes".into(), 5_i64.into())]); days]);
        let measured = |days: usize| {
            pollster::block_on(measure(
                &snapshots(days),
                "ws_a",
                NOV_1,
                NOV_1 + 30 * DAY,
                Traffic::default(),
            ))
            .unwrap()
        };
        assert!(measured(29).is_none());
        assert!(measured(30).is_some());
        assert!(measured(31).is_none());

        let row = |day: &str, status: &str| -> UsageDay {
            serde_json::from_value(serde_json::json!({
                "day": day, "status": status, "requests_approx": 1,
                "downloaded_bytes": 0, "uploaded_bytes": 0, "peak_stored_bytes": 0,
            }))
            .unwrap()
        };
        let traffic = |rows: Vec<UsageDay>| {
            Days {
                after: "2026-10-31".into(),
                rows,
            }
            .traffic(NOV_1, NOV_1 + 2 * DAY)
        };
        assert!(traffic(vec![row("2026-11-01", "final"), row("2026-11-02", "final")]).is_some());
        assert!(traffic(vec![row("2026-11-01", "final")]).is_none());
        assert!(
            traffic(vec![
                row("2026-11-01", "final"),
                row("2026-11-02", "provisional")
            ])
            .is_none()
        );
        assert!(
            traffic(vec![
                row("2026-11-01", "final"),
                row("2026-11-01", "final"),
                row("2026-11-02", "final")
            ])
            .is_none()
        );
    }

    #[test]
    fn every_report_write_checks_eligibility_and_the_watermark_goes_first() {
        let events = vec![
            ("download", "event_d".to_owned(), 5),
            ("storage", "event_s".to_owned(), 7),
        ];
        let batch = report_batch("ws_a", "cus_a", NOV_1, (NOV_1, NOV_5), NOV_5, events).unwrap();
        assert_eq!(batch.len(), 3);
        assert!(
            batch[0]
                .sql
                .starts_with("UPDATE billing_usage_periods SET next_check_at")
        );
        assert!(
            batch[1..]
                .iter()
                .all(|stmt| stmt.sql.starts_with("INSERT INTO billing_meter_reports"))
        );
        assert!(batch.iter().all(|stmt| stmt.sql.contains(CAN_ENQUEUE)));
    }

    #[test]
    fn nothing_is_sent_in_the_last_minutes_of_a_period() {
        let end = NOV_5;
        assert!(!closing(Some(end), end - CLOSE_HOLD_SECS - 1));
        assert!(closing(Some(end), end - CLOSE_HOLD_SECS));
        assert!(closing(Some(end), end - 1));
        assert!(!closing(Some(end), end));
        assert!(!closing(None, end - 1));
        let window = NOV_1..end;
        assert!(sendable(&window, end - CLOSE_HOLD_SECS - 1));
        assert!(!sendable(&window, end - CLOSE_HOLD_SECS));
        assert!(!sendable(&window, end));
        assert!(!sendable(&window, NOV_1 - 1));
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
        let start = midnight + 13 * 3600 + 37 * 60;
        let end = start + 31 * DAY;
        let last = midnight + 31 * DAY;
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
        assert_eq!(
            report_window(end, end + 30 * DAY, false, None, None, end + 31 * DAY),
            ReportWindow::Days(last, last + 30 * DAY)
        );
        for first in [true, false] {
            assert_eq!(
                report_window(midnight, last, first, None, None, last),
                ReportWindow::Days(midnight, last)
            );
        }
        assert_eq!(
            report_window(start, start + 33 * DAY, false, None, None, start + 40 * DAY),
            ReportWindow::Retry
        );
        assert_eq!(
            report_window(
                midnight + DAY - 60,
                midnight + 32 * DAY + 60,
                false,
                None,
                None,
                midnight + 33 * DAY
            ),
            ReportWindow::Days(midnight, midnight + 32 * DAY)
        );
        assert_eq!(
            report_window(end, start, false, None, None, end + DAY),
            ReportWindow::Retry
        );
        let reset = midnight + 14 * DAY + 600;
        assert_eq!(
            report_window(start, end, false, Some(reset), None, end),
            ReportWindow::Days(midnight, midnight + 14 * DAY)
        );
        assert_eq!(
            report_window(reset, reset + 31 * DAY, true, None, None, reset + 31 * DAY),
            ReportWindow::Days(midnight + 15 * DAY, midnight + 45 * DAY)
        );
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
