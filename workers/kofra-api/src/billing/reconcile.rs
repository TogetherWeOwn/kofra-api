//! Read-only comparison of one closed period's reports with Stripe summaries.
//! An event summary is evidence of aggregation, not of invoice settlement.

use kofra_api_core::{ids, problem::Problem};
use kofra_store::{Db, Row};
use serde::{Deserialize, Serialize};
use worker::{Env, Url};

use super::{BillingResult, Fault, db, now, stripe, stripe_config};

pub(crate) const PATH: &str = "/operator/v1/billing/meter-reconciliation";
const MINUTE: i64 = 60;
const DAY: i64 = 86_400;
const MAX_PERIOD: i64 = super::MAX_PERIOD_DAYS * DAY;
const MAX_QUANTITY: u64 = (1 << 53) - 1;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Input {
    workspace_id: String,
    period_start: i64,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) struct Window {
    pub(super) start: i64,
    pub(super) end: i64,
}

impl Window {
    fn summary_windows(self) -> BillingResult<(Self, Self)> {
        // Stripe requires minute boundaries. Compare the inner and outer
        // totals to detect usage that cannot be assigned across a boundary.
        if self.start <= 0
            || self.end > i64::MAX - MINUTE
            || !self
                .end
                .checked_sub(self.start)
                .is_some_and(|span| (MINUTE * 2..=MAX_PERIOD).contains(&span))
        {
            return Err(Fault::Unavailable);
        }
        let floor = |time| time / MINUTE * MINUTE;
        let ceil = |time| floor(time + MINUTE - 1);
        Ok((
            Self {
                start: ceil(self.start),
                end: floor(self.end),
            },
            Self {
                start: floor(self.start),
                end: ceil(self.end),
            },
        ))
    }
}

struct Period {
    window: Window,
    customer: String,
    download_meter: String,
    storage_meter: String,
}

#[derive(Debug, Deserialize)]
struct SummaryList {
    has_more: bool,
    data: Vec<Summary>,
}

#[derive(Debug, Deserialize)]
struct Summary {
    meter: String,
    livemode: bool,
    start_time: i64,
    end_time: i64,
    aggregated_value: serde_json::Number,
}

impl SummaryList {
    fn quantity(self, meter: &str, live: bool, window: Window) -> BillingResult<u64> {
        if self.has_more {
            return Err(Fault::Unavailable);
        }
        match self.data.as_slice() {
            [] => Ok(0),
            [row]
                if row.meter == meter
                    && row.livemode == live
                    && row.start_time == window.start
                    && row.end_time == window.end =>
            {
                summary_quantity(&row.aggregated_value).ok_or(Fault::Unavailable)
            }
            _ => Err(Fault::Unavailable),
        }
    }
}

fn summary_quantity(value: &serde_json::Number) -> Option<u64> {
    // Stripe exposes a JSON number. Meter reports count whole MB, even when
    // the provider encodes the aggregate as a decimal such as 5.0.
    if let Some(integer) = value.as_u64() {
        return (integer <= MAX_QUANTITY).then_some(integer);
    }
    let decimal = value.as_f64()?;
    (decimal.fract() == 0.0 && (0.0..=MAX_QUANTITY as f64).contains(&decimal))
        .then_some(decimal as u64)
}

#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Outcome {
    SummaryMatch,
    QuantityMismatch,
    BoundaryUsage,
    ReportMissing,
    DeliveryUnconfirmed,
}

#[derive(Debug, PartialEq, Eq, Serialize)]
pub(super) struct MeterResult {
    pub(super) meter: &'static str,
    pub(super) report_mb: Option<u64>,
    pub(super) stripe_inner_mb: Option<u64>,
    pub(super) stripe_outer_mb: Option<u64>,
    pub(super) delivery_accepted_before_close: Option<bool>,
    pub(super) event_in_period: Option<bool>,
    pub(super) outcome: Outcome,
}

fn compare(expected: u64, inner: u64, outer: u64, accepted_in_period: bool) -> Outcome {
    if inner != outer {
        Outcome::BoundaryUsage
    } else if expected != inner {
        Outcome::QuantityMismatch
    } else if !accepted_in_period {
        Outcome::DeliveryUnconfirmed
    } else {
        Outcome::SummaryMatch
    }
}

async fn summary(
    stripe: &stripe::ReadOnly<'_>,
    customer: &str,
    meter: &str,
    window: Window,
) -> BillingResult<u64> {
    if !stripe::object_id(customer, "cus_") || !stripe::object_id(meter, "mtr_") {
        return Err(Fault::Unavailable);
    }
    let path = format!("/billing/meters/{meter}/event_summaries");
    let mut url =
        Url::parse(&format!("https://api.stripe.com{path}")).map_err(|_| Fault::Unavailable)?;
    url.query_pairs_mut()
        .append_pair("customer", customer)
        .append_pair("start_time", &window.start.to_string())
        .append_pair("end_time", &window.end.to_string())
        .append_pair("limit", "2");
    let path = format!("{path}?{}", url.query().ok_or(Fault::Unavailable)?);
    let list: SummaryList = stripe.get(&path).await?;
    list.quantity(meter, stripe.live(), window)
}

pub(super) fn reconcile_row(
    window: Window,
    customer: &str,
    kind: &'static str,
    report: &Row,
    stripe_inner_mb: u64,
    stripe_outer_mb: u64,
) -> BillingResult<MeterResult> {
    if report.text("report_customer")? != customer {
        return Err(Fault::Unavailable);
    }
    let quantity = report.u64("quantity")?;
    let accepted = report
        .opt_u64("accepted_at")?
        .and_then(|at| i64::try_from(at).ok())
        .is_some_and(|at| at < window.end);
    let event_in_period = (window.start..window.end).contains(&report.i64("event_at")?);
    Ok(MeterResult {
        meter: kind,
        report_mb: Some(quantity),
        stripe_inner_mb: Some(stripe_inner_mb),
        stripe_outer_mb: Some(stripe_outer_mb),
        delivery_accepted_before_close: Some(accepted),
        event_in_period: Some(event_in_period),
        outcome: compare(
            quantity,
            stripe_inner_mb,
            stripe_outer_mb,
            accepted && event_in_period,
        ),
    })
}

async fn reconcile_meter(
    stripe: Option<&stripe::ReadOnly<'_>>,
    period: &Period,
    kind: &'static str,
    meter: &str,
    report: Option<&Row>,
) -> BillingResult<MeterResult> {
    let Some(report) = report else {
        return Ok(MeterResult {
            meter: kind,
            report_mb: None,
            stripe_inner_mb: None,
            stripe_outer_mb: None,
            delivery_accepted_before_close: None,
            event_in_period: None,
            outcome: Outcome::ReportMissing,
        });
    };
    let stripe = stripe.ok_or(Fault::Unavailable)?;
    if report.text("report_customer")? != period.customer {
        return Err(Fault::Unavailable);
    }
    let (inner, outer) = period.window.summary_windows()?;
    let stripe_inner_mb = summary(stripe, &period.customer, meter, inner).await?;
    let stripe_outer_mb = if outer == inner {
        stripe_inner_mb
    } else {
        summary(stripe, &period.customer, meter, outer).await?
    };
    reconcile_row(
        period.window,
        &period.customer,
        kind,
        report,
        stripe_inner_mb,
        stripe_outer_mb,
    )
}

pub(crate) async fn read(
    db: &impl Db,
    env: &Env,
    body: &[u8],
) -> Result<serde_json::Value, Problem> {
    let unavailable = |_| Problem::new("service_unavailable").retry_after(5);
    let invalid = || {
        Problem::new("validation_failed")
            .detail("Supply a workspace_id and period_start in Unix seconds.")
    };
    if body
        .iter()
        .copied()
        .find(|byte| !byte.is_ascii_whitespace())
        != Some(b'{')
    {
        return Err(invalid());
    }
    let input: Input = serde_json::from_slice(body).map_err(|_| invalid())?;
    let time = now();
    if !ids::is_id(&input.workspace_id, "ws") || !(1..time).contains(&input.period_start) {
        return Err(invalid());
    }
    let rows = db::run(
        db,
        "SELECT p.customer_id, p.download_meter_id, p.storage_meter_id,
           coalesce((SELECT q.start_at FROM billing_usage_periods AS q
             WHERE q.workspace_id = p.workspace_id AND q.subscription_id = p.subscription_id
               AND q.start_at > p.start_at AND q.start_at < p.end_at
             ORDER BY q.start_at LIMIT 1), p.end_at) AS period_end,
           r.meter, r.quantity, r.event_at, r.customer_id AS report_customer,
           d.accepted_at
         FROM billing_usage_periods AS p
         LEFT JOIN billing_meter_reports AS r ON r.workspace_id = p.workspace_id AND r.start_at = p.start_at
         LEFT JOIN billing_meter_delivery AS d ON d.identifier = r.identifier
         WHERE p.workspace_id = ?1 AND p.start_at = ?2
           AND p.storage_meter_id IS NOT NULL AND p.end_at - p.start_at <= ?3 LIMIT 3",
        vec![input.workspace_id.into(), input.period_start.into(), MAX_PERIOD.into()],
    )
    .await
    .map_err(unavailable)?
    .rows;
    let row = rows.first().ok_or_else(|| Problem::new("not_found"))?;
    let period = period(row, input.period_start).map_err(unavailable)?;
    if period.storage_meter == period.download_meter {
        return Err(unavailable(Fault::Unavailable));
    }
    if period.window.end > time - DAY {
        // Delivery retries can run for 23 hours and Stripe aggregates asynchronously.
        return Ok(serde_json::json!({"status": "waiting_for_summary"}));
    }
    let reports = reports(&rows).map_err(unavailable)?;
    let config = (reports.0.is_some() || reports.1.is_some())
        .then(|| stripe_config(env))
        .transpose()
        .map_err(unavailable)?;
    let stripe = config.as_ref().map(stripe::Stripe::read_only);
    let download = reconcile_meter(
        stripe.as_ref(),
        &period,
        "download",
        &period.download_meter,
        reports.0,
    );
    let storage = reconcile_meter(
        stripe.as_ref(),
        &period,
        "storage",
        &period.storage_meter,
        reports.1,
    );
    let (download, storage) = futures_util::try_join!(download, storage).map_err(unavailable)?;
    Ok(serde_json::json!({
        "status": "compared",
        "period_start": period.window.start,
        "period_end": period.window.end,
        "download": download,
        "storage": storage,
    }))
}

fn period(row: &Row, start: i64) -> BillingResult<Period> {
    Ok(Period {
        window: Window {
            start,
            end: row.i64("period_end")?,
        },
        customer: row.text("customer_id")?,
        download_meter: row.text("download_meter_id")?,
        storage_meter: row.text("storage_meter_id")?,
    })
}

fn reports(rows: &[Row]) -> BillingResult<(Option<&Row>, Option<&Row>)> {
    let (mut download, mut storage) = (None, None);
    for row in rows {
        let slot = match row.opt_text("meter")?.as_deref() {
            Some("download") => &mut download,
            Some("storage") => &mut storage,
            None if rows.len() == 1 => break,
            _ => return Err(Fault::Unavailable),
        };
        if slot.replace(row).is_some() {
            return Err(Fault::Unavailable);
        }
    }
    Ok((download, storage))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn minute_windows_keep_partial_boundary_usage_separate() {
        let window = Window {
            start: 61,
            end: 239,
        };
        let (inner, outer) = window.summary_windows().unwrap();
        assert_eq!(
            inner,
            Window {
                start: 120,
                end: 180
            }
        );
        assert_eq!(
            outer,
            Window {
                start: 60,
                end: 240
            }
        );
        assert_eq!(outer.summary_windows().unwrap(), (outer, outer));
        assert!(Window { start: 61, end: 80 }.summary_windows().is_err());
    }

    #[test]
    fn matching_totals_require_confirmed_delivery_inside_the_period() {
        assert_eq!(compare(5, 5, 5, true), Outcome::SummaryMatch);
        assert_eq!(compare(5, 0, 0, true), Outcome::QuantityMismatch);
        assert_eq!(compare(5, 4, 5, true), Outcome::BoundaryUsage);
        assert_eq!(compare(0, 0, 0, false), Outcome::DeliveryUnconfirmed);
    }

    #[test]
    fn only_a_complete_summary_from_the_requested_meter_mode_and_window_counts() {
        let window = Window {
            start: 60,
            end: 240,
        };
        let meter = "mtr_fixture";
        let response = |has_more, livemode, end_time| SummaryList {
            has_more,
            data: vec![Summary {
                meter: meter.into(),
                livemode,
                start_time: 60,
                end_time,
                aggregated_value: 5.into(),
            }],
        };
        assert_eq!(
            response(false, false, 240)
                .quantity(meter, false, window)
                .unwrap(),
            5
        );
        assert!(
            response(false, true, 240)
                .quantity(meter, false, window)
                .is_err()
        );
        assert!(
            response(false, false, 180)
                .quantity(meter, false, window)
                .is_err()
        );
        assert!(
            response(true, false, 240)
                .quantity(meter, false, window)
                .is_err()
        );
        assert!(
            response(false, false, 240)
                .quantity("mtr_other", false, window)
                .is_err()
        );
        assert_eq!(
            SummaryList {
                has_more: false,
                data: vec![]
            }
            .quantity(meter, false, window)
            .unwrap(),
            0
        );
    }

    #[test]
    fn stripe_numbers_must_represent_safe_whole_megabytes() {
        let quantity = |value| summary_quantity(&serde_json::from_str(value).unwrap());
        assert_eq!(quantity("5.0"), Some(5));
        assert_eq!(quantity("5.1"), None);
        assert_eq!(quantity("-1"), None);
        assert_eq!(quantity("9007199254740991"), Some(MAX_QUANTITY));
        assert_eq!(quantity("9007199254740992"), None);
    }

    #[test]
    fn reconcile_row_reports_event_in_period_and_accepted_before_close_flags() {
        let window = Window {
            start: 1_000,
            end: 2_000,
        };
        let row = |event_at: i64, accepted_at: Option<i64>| {
            Row(vec![
                ("report_customer".into(), "cus_a".into()),
                ("quantity".into(), 5_i64.into()),
                ("event_at".into(), event_at.into()),
                (
                    "accepted_at".into(),
                    accepted_at.map_or(kofra_store::Value::Null, kofra_store::Value::Int),
                ),
            ])
        };

        // Confirmed inside the period matches the summary.
        let confirmed =
            reconcile_row(window, "cus_a", "download", &row(1_500, Some(1_600)), 5, 5).unwrap();
        assert_eq!(confirmed.delivery_accepted_before_close, Some(true));
        assert_eq!(confirmed.event_in_period, Some(true));
        assert_eq!(confirmed.outcome, Outcome::SummaryMatch);

        // Lost reply with original event_at preserved inside the period keeps event_in_period true
        // while still flagging DeliveryUnconfirmed because accepted_at is absent.
        let unconfirmed_preserved =
            reconcile_row(window, "cus_a", "download", &row(1_500, None), 5, 5).unwrap();
        assert_eq!(
            unconfirmed_preserved.delivery_accepted_before_close,
            Some(false)
        );
        assert_eq!(unconfirmed_preserved.event_in_period, Some(true));
        assert_eq!(unconfirmed_preserved.outcome, Outcome::DeliveryUnconfirmed);

        // If event_at was rewritten at or past period end, event_in_period flips false even when
        // Stripe's summary for the closed period contains the originally accepted quantity.
        let unconfirmed_rewritten =
            reconcile_row(window, "cus_a", "download", &row(2_000, None), 5, 5).unwrap();
        assert_eq!(
            unconfirmed_rewritten.delivery_accepted_before_close,
            Some(false)
        );
        assert_eq!(unconfirmed_rewritten.event_in_period, Some(false));
        assert_eq!(unconfirmed_rewritten.outcome, Outcome::DeliveryUnconfirmed);

        // Accepted on or after close never counts as accepted before close.
        let accepted_at_close =
            reconcile_row(window, "cus_a", "download", &row(1_500, Some(2_000)), 5, 5).unwrap();
        assert_eq!(
            accepted_at_close.delivery_accepted_before_close,
            Some(false)
        );
        assert_eq!(accepted_at_close.event_in_period, Some(true));
        assert_eq!(accepted_at_close.outcome, Outcome::DeliveryUnconfirmed);

        // Re-dated never-sent report billed on the next period leaves 0 in the closed summary.
        let redated_next =
            reconcile_row(window, "cus_a", "download", &row(2_100, Some(2_100)), 0, 0).unwrap();
        assert_eq!(redated_next.delivery_accepted_before_close, Some(false));
        assert_eq!(redated_next.event_in_period, Some(false));
        assert_eq!(redated_next.outcome, Outcome::QuantityMismatch);
    }
}
