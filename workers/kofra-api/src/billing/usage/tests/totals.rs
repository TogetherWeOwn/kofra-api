//! Checks every combination of present, missing, repeated and unfinished days
//! up to a bound. `.agents/skills/verify-usage-totals` says what this proves.

use super::super::*;
use pollster::block_on;

const START: i64 = 1_793_491_200;
const STATUSES: [UsageDayStatus; 3] = [
    UsageDayStatus::Final,
    UsageDayStatus::Provisional,
    UsageDayStatus::UnderReview,
];
const MAX_DAYS: i64 = 3;
const MAX_ROWS: usize = 4;

/// Day 0 is the day before the window, day 1 its first day.
#[derive(Clone, Copy)]
struct Seen {
    day: i64,
    status: UsageDayStatus,
}

fn row(seen: Seen) -> UsageDay {
    UsageDay {
        day: utc_day(START + (seen.day - 1) * DAY)
            .unwrap()
            .format(DAY_FORMAT)
            .unwrap(),
        status: seen.status,
        downloaded_bytes: 0,
        requests_approx: 0,
        peak_stored_bytes: 7_000_000_000,
        peak_stored_bytes_measured: Some(false),
        uploaded_bytes: 5_000_000_000,
        uploaded_bytes_measured: Some(false),
    }
}

fn total(rows: &[UsageDay], days: i64) -> Option<(u64, u128)> {
    let read = Days {
        after: row(Seen {
            day: 0,
            status: UsageDayStatus::Final,
        })
        .day,
        rows: rows.to_vec(),
    };
    let total = read.traffic(START, START + days * DAY)?;
    Some((total.requests, total.downloads))
}

/// Whether the rows have a total. If they do, each day must be in it once,
/// through a final row. A row is in the total when a change to it moves the total.
fn check(seen: &[Seen], days: i64) -> bool {
    let rows: Vec<UsageDay> = seen.iter().copied().map(row).collect();
    let Some(before) = total(&rows, days) else {
        return false;
    };
    let case: Vec<_> = seen.iter().map(|s| (s.day, s.status)).collect();
    let changed = |i: usize, change: fn(&mut UsageDay)| {
        let mut rows = rows.clone();
        change(&mut rows[i]);
        total(&rows, days)
    };
    let counts = |i: usize| {
        for unmeasured in [
            changed(i, |row| row.peak_stored_bytes = 0),
            changed(i, |row| row.uploaded_bytes = 0),
        ] {
            assert_eq!(
                unmeasured,
                Some(before),
                "a field that nobody measured is in the total: {case:?}"
            );
        }
        let after = changed(i, |row| {
            row.requests_approx += 1;
            row.downloaded_bytes += 2;
        });
        let once = Some((before.0 + 1, before.1 + 2));
        assert!(
            after == Some(before) || after == once,
            "row {i} does not count once: {case:?}"
        );
        after == once
    };
    let counted: Vec<bool> = (0..rows.len()).map(counts).collect();
    assert!(
        seen.iter().all(|s| s.day > 0),
        "a row on or before `after` was accepted in a total: {case:?}"
    );
    for day in 1..=days {
        let matching: Vec<_> = seen.iter().filter(|s| s.day == day).collect();
        assert_eq!(
            matching.len(),
            1,
            "day {day} appears {} times in input rows but got a total: {case:?}",
            matching.len()
        );
        assert_eq!(
            matching[0].status,
            UsageDayStatus::Final,
            "day {day} has non-final input row but got a total: {case:?}"
        );
    }
    for day in 0..=days + 1 {
        let rows: Vec<_> = (0..seen.len())
            .filter(|i| counted[*i] && seen[*i].day == day)
            .collect();
        let wanted = usize::from((1..=days).contains(&day));
        assert!(
            rows.len() == wanted,
            "day {day} counts {} times, not {wanted}, in a total of {days} days: {case:?}",
            rows.len()
        );
        for i in rows {
            assert!(
                seen[i].status == UsageDayStatus::Final,
                "day {day} is not final but is in the total: {case:?}"
            );
        }
    }
    true
}

#[test]
fn a_total_needs_one_final_row_for_every_day() {
    let (mut cases, mut totals) = (0_u32, 0_u32);
    for days in 1..=MAX_DAYS {
        let choices: Vec<Seen> = (0..=days + 1)
            .flat_map(|day| STATUSES.map(|status| Seen { day, status }))
            .collect();
        for count in 0..=MAX_ROWS {
            for code in 0..choices.len().pow(count as u32) {
                let seen: Vec<Seen> = (0..count)
                    .map(|i| choices[code / choices.len().pow(i as u32) % choices.len()])
                    .collect();
                cases += 1;
                totals += u32::from(check(&seen, days));
            }
        }
    }
    println!("{cases} cases, {totals} with a total");
    assert!(totals > 0, "no case has a total, so nothing was checked");
}

#[test]
fn one_bad_day_in_a_month_leaves_no_total() {
    for days in 28..=32 {
        let month: Vec<Seen> = (1..=days)
            .map(|day| Seen {
                day,
                status: UsageDayStatus::Final,
            })
            .collect();
        assert!(
            check(&month, days),
            "a full month of {days} days has a total"
        );
        for bad in 0..month.len() {
            let mut missing = month.clone();
            missing.remove(bad);
            assert!(!check(&missing, days), "day {} is missing", bad + 1);
            let mut twice = month.clone();
            twice.insert(bad, month[bad]);
            assert!(!check(&twice, days), "day {} is there twice", bad + 1);
            for status in &STATUSES[1..] {
                let mut open = month.clone();
                open[bad].status = *status;
                assert!(!check(&open, days), "day {} is {status}", bad + 1);
            }
        }
    }
}

#[test]
fn clamped_or_unsafe_downloads_never_produce_a_total() {
    for downloaded in [i64::MAX, MAX_SAFE_INT as i64 + 1] {
        let mut day = row(Seen {
            day: 1,
            status: UsageDayStatus::Final,
        });
        day.downloaded_bytes = downloaded;
        assert!(
            total(&[day], 1).is_none(),
            "downloaded_bytes={downloaded} must not produce a billable total"
        );
    }
    let mut safe = row(Seen {
        day: 1,
        status: UsageDayStatus::Final,
    });
    safe.downloaded_bytes = MAX_SAFE_INT as i64;
    assert_eq!(total(&[safe], 1), Some((0, u128::from(MAX_SAFE_INT))));
}

#[test]
fn overflowing_request_and_quantity_sums_are_refused() {
    let half_plus_one = (MAX_SAFE_INT / 2 + 1) as i64;
    let mut day1 = row(Seen {
        day: 1,
        status: UsageDayStatus::Final,
    });
    day1.requests_approx = half_plus_one;
    let mut day2 = row(Seen {
        day: 2,
        status: UsageDayStatus::Final,
    });
    day2.requests_approx = half_plus_one;
    assert!(
        total(&[day1, day2], 2).is_none(),
        "request sum exceeding MAX_SAFE_INT must not produce a total"
    );

    let big_days: Vec<_> = (1..=3)
        .map(|day| {
            let mut r = row(Seen {
                day,
                status: UsageDayStatus::Final,
            });
            r.requests_approx = i64::MAX;
            r
        })
        .collect();
    assert!(
        total(&big_days, 3).is_none(),
        "request sum overflowing u64 must not produce a total"
    );

    assert!(rounded(u128::MAX, 2).is_err());
    assert!(rounded((u128::from(MAX_SAFE_INT) + 1) * MB, MB).is_err());

    let policy = super::super::super::tests::test_policy();
    let prepaid = Plan::find(&policy, "vault-12m").unwrap();
    let payg = Plan::find(&policy, "storage-1m").unwrap();
    assert!(
        quantities(
            &Billable::Fixed {
                downloads: u128::MAX,
                days: 2,
            },
            prepaid,
            &policy
        )
        .is_err()
    );
    assert!(
        quantities(
            &Billable::Metered(Measured {
                storage_mb: 1,
                storage_bytes: u128::MAX,
                downloads: 0,
                days: 1,
            }),
            payg,
            &policy
        )
        .is_err()
    );
}

#[test]
fn corrupted_zero_cent_plan_snapshot_is_refused() {
    let raw = serde_json::json!({
        "id": "storage-1m",
        "label": "Broken",
        "setting": "STRIPE_PRICE_STORAGE_1M",
        "product": "storage",
        "months": 1,
        "capacity_tb": null,
        "cents": 0,
        "minimum_monthly_cents": 100,
        "first_term": null,
        "founders_cap": null
    })
    .to_string();
    let row = Row(vec![("plan_snapshot".into(), raw.into())]);
    assert!(Plan::from_row(&row).is_err());

    for bad in [
        serde_json::json!({
            "id": "vault-12m", "label": "Zero TB", "setting": "S", "product": "vault",
            "months": 12, "capacity_tb": 0, "cents": 1000, "minimum_monthly_cents": null,
            "first_term": null, "founders_cap": null
        }),
        serde_json::json!({
            "id": "storage-1m", "label": "Zero min", "setting": "S", "product": "storage",
            "months": 1, "capacity_tb": null, "cents": 100, "minimum_monthly_cents": 0,
            "first_term": null, "founders_cap": null
        }),
        serde_json::json!({
            "id": "storage-12m", "label": "PAYG 12m", "setting": "S", "product": "storage",
            "months": 12, "capacity_tb": null, "cents": 100, "minimum_monthly_cents": 100,
            "first_term": null, "founders_cap": null
        }),
        serde_json::json!({
            "id": "vault-1m", "label": "Fixed 1m", "setting": "S", "product": "vault",
            "months": 1, "capacity_tb": 25, "cents": 1000, "minimum_monthly_cents": null,
            "first_term": null, "founders_cap": null
        }),
    ] {
        let row = Row(vec![("plan_snapshot".into(), bad.to_string().into())]);
        assert!(
            Plan::from_row(&row).is_err(),
            "corrupted snapshot accepted: {bad}"
        );
    }
}

/// Answers the way the SQL in `measure` asks: one sample per day, in the window.
struct Samples(Vec<i64>);

impl Db for Samples {
    async fn run(&self, stmt: &Stmt) -> Result<kofra_store::Done, kofra_store::DbError> {
        let [
            _,
            kofra_store::Value::Int(start),
            kofra_store::Value::Int(end),
        ] = stmt.params[..]
        else {
            return Err(kofra_store::DbError::Other);
        };
        let rows = self.0.iter().filter(|day| (start..end).contains(*day));
        Ok(kofra_store::Done {
            rows: rows
                .map(|_| Row(vec![("stored_bytes".into(), 0_i64.into())]))
                .collect(),
            changes: 0,
        })
    }

    async fn batch(&self, _: &[Stmt]) -> Result<Vec<kofra_store::Done>, kofra_store::DbError> {
        Err(kofra_store::DbError::Other)
    }
}

fn measured(sampled: Vec<i64>, days: i64) -> bool {
    let end = START + days * DAY;
    block_on(measure(
        &Samples(sampled),
        "ws_a",
        START,
        end,
        Traffic::default(),
    ))
    .unwrap()
    .is_some()
}

#[test]
fn a_measured_period_needs_a_storage_sample_for_every_day() {
    for days in 1..=8 {
        for set in 0..1_u32 << (days + 2) {
            let sampled = |day: i64| set & (1 << day) != 0;
            let samples = (0..=days + 1)
                .filter(|day| sampled(*day))
                .map(|day| START + (day - 1) * DAY)
                .collect();
            assert_eq!(
                measured(samples, days),
                (1..=days).all(sampled),
                "{days} days, samples {set:b}"
            );
        }
    }
    for days in 28..=32 {
        let all: Vec<i64> = (0..days).map(|day| START + day * DAY).collect();
        assert!(measured(all.clone(), days));
        for missing in 0..all.len() {
            let mut some = all.clone();
            some.remove(missing);
            assert!(!measured(some, days), "day {} has no sample", missing + 1);
        }
    }
}

#[test]
fn fixed_capacity_overage_bills_without_storage_samples_while_payg_requires_them() {
    let policy = super::super::super::tests::test_policy();
    let prepaid = Plan::find(&policy, "vault-12m").unwrap();
    let payg = Plan::find(&policy, "storage-1m").unwrap();
    let traffic = Traffic {
        requests: 10,
        downloads: 100_000_000_000_000,
    };
    let empty = Samples(Vec::new());
    let fixed = block_on(measure_for_plan(
        &empty,
        "ws_a",
        START,
        START + 30 * DAY,
        Traffic {
            requests: traffic.requests,
            downloads: traffic.downloads,
        },
        &prepaid,
    ))
    .unwrap()
    .expect("fixed plan measures without storage samples");
    assert_eq!(
        quantities(&fixed, prepaid, &policy).unwrap(),
        (None, 25_000_000)
    );
    assert!(
        block_on(measure_for_plan(
            &empty,
            "ws_a",
            START,
            START + 30 * DAY,
            traffic,
            &payg,
        ))
        .unwrap()
        .is_none()
    );
}

#[test]
fn delivery_redates_into_stripes_authoritative_window_and_holds_before_close() {
    let window = 800..20_000;
    assert_eq!(
        plan_delivery(500, Some(10_000), &window, 1_500),
        DeliveryPlan::Send(1_500)
    );
    assert_eq!(
        plan_delivery(900, Some(10_000), &window, 1_500),
        DeliveryPlan::Send(900)
    );
    assert_eq!(
        plan_delivery(500, Some(10_000), &window, 20_000 - CLOSE_HOLD_SECS),
        DeliveryPlan::Hold
    );
    assert_eq!(
        plan_delivery(500, Some(10_000), &window, 25_000),
        DeliveryPlan::Retry
    );
    assert!(
        report_batch(
            "ws_a",
            "cus_a",
            START,
            (START, START + DAY),
            START + DAY,
            vec![("download", "e".into(), MAX_SAFE_INT + 1)],
        )
        .is_err()
    );
}

#[test]
fn stripe_meter_requires_matching_livemode_and_by_id_mapping() {
    let meter = |livemode: bool, kind: &str| Meter {
        id: "mtr_fixture".into(),
        livemode,
        status: "active".into(),
        event_name: "kofra_download_mb".into(),
        default_aggregation: Aggregation {
            formula: "sum".into(),
        },
        customer_mapping: CustomerMapping {
            kind: kind.into(),
            event_payload_key: "stripe_customer_id".into(),
        },
        value_settings: ValueSettings {
            event_payload_key: "value".into(),
        },
    };
    assert!(meter(true, "by_id").valid("mtr_fixture", true));
    assert!(!meter(false, "by_id").valid("mtr_fixture", true));
    assert!(!meter(true, "by_email").valid("mtr_fixture", true));
}

#[test]
fn one_failing_storage_sample_write_does_not_halt_other_workspaces() {
    use std::cell::RefCell;

    struct FailFirst {
        rows: Vec<Row>,
        batches: RefCell<Vec<String>>,
        runs: RefCell<Vec<String>>,
    }

    impl Db for FailFirst {
        async fn run(&self, stmt: &Stmt) -> Result<kofra_store::Done, kofra_store::DbError> {
            self.runs.borrow_mut().push(stmt.sql.clone());
            if stmt.sql.starts_with("SELECT a.workspace_id") {
                return Ok(kofra_store::Done {
                    rows: self.rows.clone(),
                    changes: 0,
                });
            }
            Ok(kofra_store::Done {
                rows: Vec::new(),
                changes: 1,
            })
        }

        async fn batch(
            &self,
            stmts: &[Stmt],
        ) -> Result<Vec<kofra_store::Done>, kofra_store::DbError> {
            let ws = match &stmts[0].params[0] {
                kofra_store::Value::Text(ws) => ws.clone(),
                _ => String::new(),
            };
            self.batches.borrow_mut().push(ws.clone());
            if ws == "ws_bad" {
                return Err(kofra_store::DbError::Other);
            }
            Ok(vec![
                kofra_store::Done {
                    rows: Vec::new(),
                    changes: 1,
                };
                stmts.len()
            ])
        }
    }

    let db = FailFirst {
        rows: vec![
            Row(vec![
                ("workspace_id".into(), "ws_bad".into()),
                ("tenant_id".into(), "t_bad".into()),
            ]),
            Row(vec![
                ("workspace_id".into(), "ws_good".into()),
                ("tenant_id".into(), "t_good".into()),
            ]),
        ],
        batches: RefCell::new(Vec::new()),
        runs: RefCell::new(Vec::new()),
    };
    let plane = StoragePlane::Stub(Box::new(crate::storage::StubStorage::new(0)));
    block_on(sample_at(&db, &plane, 10_000)).unwrap();
    assert_eq!(*db.batches.borrow(), vec!["ws_bad", "ws_good"]);
    assert!(
        db.runs
            .borrow()
            .iter()
            .any(|sql| sql.contains("UPDATE billing_accounts SET next_sample_at"))
    );
}

#[derive(Clone)]
pub(super) struct QueuedReport {
    pub(super) identifier: String,
    pub(super) subscription_id: String,
    pub(super) customer_id: String,
    pub(super) meter_id: String,
    pub(super) event_name: String,
    pub(super) quantity: i64,
    pub(super) event_at: i64,
    pub(super) dated_end: Option<i64>,
    pub(super) current_end: Option<i64>,
    pub(super) live: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct DeliveryState {
    pub(super) first_attempt_at: i64,
    pub(super) last_attempt_at: i64,
    pub(super) accepted_at: Option<i64>,
}

pub(super) struct MeterQueueDb {
    pub(super) reports: std::cell::RefCell<Vec<QueuedReport>>,
    pub(super) deliveries: std::cell::RefCell<BTreeMap<String, DeliveryState>>,
}

impl MeterQueueDb {
    pub(super) fn new(reports: Vec<QueuedReport>) -> Self {
        Self {
            reports: std::cell::RefCell::new(reports),
            deliveries: std::cell::RefCell::new(BTreeMap::new()),
        }
    }

    pub(super) fn reconcile_row_for(&self, identifier: &str) -> Row {
        let r = self
            .reports
            .borrow()
            .iter()
            .find(|r| r.identifier == identifier)
            .cloned()
            .expect("queued report");
        let accepted = self
            .deliveries
            .borrow()
            .get(identifier)
            .and_then(|d| d.accepted_at);
        Row(vec![
            ("report_customer".into(), r.customer_id.into()),
            ("quantity".into(), r.quantity.into()),
            ("event_at".into(), r.event_at.into()),
            (
                "accepted_at".into(),
                accepted.map_or(kofra_store::Value::Null, kofra_store::Value::Int),
            ),
        ])
    }

    fn report_row(r: &QueuedReport) -> Row {
        let opt = |v: Option<i64>| v.map_or(kofra_store::Value::Null, kofra_store::Value::Int);
        Row(vec![
            ("identifier".into(), r.identifier.clone().into()),
            ("subscription_id".into(), r.subscription_id.clone().into()),
            ("customer_id".into(), r.customer_id.clone().into()),
            ("meter_id".into(), r.meter_id.clone().into()),
            ("event_name".into(), r.event_name.clone().into()),
            ("quantity".into(), r.quantity.into()),
            ("event_at".into(), r.event_at.into()),
            ("dated_end".into(), opt(r.dated_end)),
            ("current_end".into(), opt(r.current_end)),
            ("live".into(), i64::from(r.live).into()),
        ])
    }
}

impl Db for MeterQueueDb {
    async fn run(&self, stmt: &Stmt) -> Result<kofra_store::Done, kofra_store::DbError> {
        let int = |idx: usize| match stmt.params[idx] {
            kofra_store::Value::Int(v) => v,
            _ => panic!("expected int param at {idx} in {}", stmt.sql),
        };
        let text = |idx: usize| match &stmt.params[idx] {
            kofra_store::Value::Text(v) => v.clone(),
            _ => panic!("expected text param at {idx} in {}", stmt.sql),
        };

        if stmt.sql.starts_with("SELECT r.*, p.subscription_id") {
            let min_event = int(0);
            let min_first = int(1);
            let reports = self.reports.borrow();
            let deliveries = self.deliveries.borrow();
            let mut due: Vec<(&QueuedReport, i64)> = reports
                .iter()
                .filter_map(|r| {
                    let d = deliveries.get(&r.identifier);
                    let accepted = d.and_then(|d| d.accepted_at).is_some();
                    let expired = d.is_some_and(|d| d.first_attempt_at <= min_first);
                    (r.event_at > min_event && !accepted && !expired)
                        .then_some((r, d.map_or(0, |d| d.last_attempt_at)))
                })
                .collect();
            due.sort_by(|(a, a_last), (b, b_last)| {
                a_last
                    .cmp(b_last)
                    .then(a.event_at.cmp(&b.event_at))
                    .then(a.identifier.cmp(&b.identifier))
            });
            let rows = due
                .into_iter()
                .take(8)
                .map(|(r, _)| Self::report_row(r))
                .collect();
            return Ok(kofra_store::Done { rows, changes: 0 });
        }

        if stmt.sql.contains("RETURNING first_attempt_at, accepted_at") {
            let id = text(0);
            let at = int(1);
            let mut deliveries = self.deliveries.borrow_mut();
            let entry = deliveries.entry(id).or_insert(DeliveryState {
                first_attempt_at: at,
                last_attempt_at: at,
                accepted_at: None,
            });
            entry.last_attempt_at = at;
            let row = Row(vec![
                ("first_attempt_at".into(), entry.first_attempt_at.into()),
                (
                    "accepted_at".into(),
                    entry
                        .accepted_at
                        .map_or(kofra_store::Value::Null, kofra_store::Value::Int),
                ),
            ]);
            return Ok(kofra_store::Done {
                rows: vec![row],
                changes: 1,
            });
        }

        if stmt
            .sql
            .contains("SET first_attempt_at = min(first_attempt_at, ?2)")
        {
            let id = text(0);
            let cutoff = int(1);
            let mut deliveries = self.deliveries.borrow_mut();
            let changes = match deliveries.get_mut(&id) {
                None => {
                    deliveries.insert(
                        id,
                        DeliveryState {
                            first_attempt_at: cutoff,
                            last_attempt_at: cutoff,
                            accepted_at: None,
                        },
                    );
                    1
                }
                Some(entry) if entry.accepted_at.is_none() => {
                    entry.first_attempt_at = entry.first_attempt_at.min(cutoff);
                    1
                }
                Some(_) => 0,
            };
            return Ok(kofra_store::Done {
                rows: Vec::new(),
                changes,
            });
        }

        if stmt
            .sql
            .starts_with("UPDATE billing_meter_reports SET event_at = ?2")
        {
            let id = text(0);
            let new_at = int(1);
            let old_at = int(2);
            let unaccepted = self
                .deliveries
                .borrow()
                .get(&id)
                .is_some_and(|d| d.accepted_at.is_none());
            let mut reports = self.reports.borrow_mut();
            let mut changes = 0;
            if unaccepted
                && let Some(r) = reports
                    .iter_mut()
                    .find(|r| r.identifier == id && r.event_at == old_at)
            {
                r.event_at = new_at;
                changes = 1;
            }
            return Ok(kofra_store::Done {
                rows: Vec::new(),
                changes,
            });
        }

        if stmt
            .sql
            .starts_with("UPDATE billing_meter_delivery SET accepted_at = ?2")
        {
            let id = text(0);
            let accepted_at = int(1);
            let expected_event_at = int(2);
            let report_matches = self
                .reports
                .borrow()
                .iter()
                .any(|r| r.identifier == id && r.event_at == expected_event_at);
            let mut deliveries = self.deliveries.borrow_mut();
            let mut changes = 0;
            if report_matches
                && let Some(d) = deliveries.get_mut(&id)
                && d.accepted_at.is_none()
            {
                d.accepted_at = Some(accepted_at);
                changes = 1;
            }
            return Ok(kofra_store::Done {
                rows: Vec::new(),
                changes,
            });
        }

        panic!("unexpected SQL in MeterQueueDb: {}", stmt.sql);
    }

    async fn batch(&self, _: &[Stmt]) -> Result<Vec<kofra_store::Done>, kofra_store::DbError> {
        Err(kofra_store::DbError::Other)
    }
}

pub(super) struct FakeStripe {
    pub(super) windows: std::cell::RefCell<BTreeMap<String, BillingResult<std::ops::Range<i64>>>>,
    pub(super) outcomes: std::cell::RefCell<BTreeMap<String, stripe::MeterEventDelivery>>,
    pub(super) lose_reply: std::cell::Cell<bool>,
    pub(super) idempotent_answers: std::cell::RefCell<BTreeMap<String, stripe::MeterEventDelivery>>,
    pub(super) accepted_events: std::cell::RefCell<BTreeMap<String, i64>>,
    pub(super) reads: std::cell::RefCell<Vec<String>>,
    pub(super) sent: std::cell::RefCell<Vec<(String, String)>>,
    pub(super) advance_on_read: Option<Box<dyn Fn()>>,
}

impl FakeStripe {
    pub(super) fn new(windows: BTreeMap<String, BillingResult<std::ops::Range<i64>>>) -> Self {
        Self {
            windows: std::cell::RefCell::new(windows),
            outcomes: std::cell::RefCell::new(BTreeMap::new()),
            lose_reply: std::cell::Cell::new(false),
            idempotent_answers: std::cell::RefCell::new(BTreeMap::new()),
            accepted_events: std::cell::RefCell::new(BTreeMap::new()),
            reads: std::cell::RefCell::new(Vec::new()),
            sent: std::cell::RefCell::new(Vec::new()),
            advance_on_read: None,
        }
    }
}

impl MeterClient for FakeStripe {
    async fn meter_window(
        &self,
        subscription_id: &str,
        _customer_id: &str,
        _meter_id: &str,
    ) -> BillingResult<std::ops::Range<i64>> {
        self.reads.borrow_mut().push(subscription_id.to_owned());
        if let Some(advance) = &self.advance_on_read {
            advance();
        }
        match self.windows.borrow().get(subscription_id) {
            Some(Ok(range)) => Ok(range.clone()),
            Some(Err(_)) | None => Err(Fault::Unavailable),
        }
    }

    async fn send_meter_event(
        &self,
        identifier: &str,
        fields: &[(&str, &str)],
        idempotency_key: &stripe::CreateKey,
    ) -> BillingResult<stripe::MeterEventDelivery> {
        let idempotency_key = idempotency_key.as_str();
        let ts = fields
            .iter()
            .find(|(k, _)| *k == "timestamp")
            .map(|(_, v)| (*v).to_owned())
            .unwrap_or_default();
        self.sent
            .borrow_mut()
            .push((identifier.to_owned(), ts.clone()));
        let answer = if let Some(forced) = self.outcomes.borrow().get(identifier) {
            match forced {
                stripe::MeterEventDelivery::Duplicate => stripe::MeterEventDelivery::Duplicate,
                stripe::MeterEventDelivery::Acknowledged => {
                    stripe::MeterEventDelivery::Acknowledged
                }
            }
        } else if let Some(cached) = self.idempotent_answers.borrow().get(idempotency_key) {
            match cached {
                stripe::MeterEventDelivery::Duplicate => stripe::MeterEventDelivery::Duplicate,
                stripe::MeterEventDelivery::Acknowledged => {
                    stripe::MeterEventDelivery::Acknowledged
                }
            }
        } else {
            let outcome = if self.accepted_events.borrow().contains_key(identifier) {
                stripe::MeterEventDelivery::Duplicate
            } else {
                let parsed = ts.parse::<i64>().unwrap_or(0);
                self.accepted_events
                    .borrow_mut()
                    .insert(identifier.to_owned(), parsed);
                stripe::MeterEventDelivery::Acknowledged
            };
            self.idempotent_answers.borrow_mut().insert(
                idempotency_key.to_owned(),
                match outcome {
                    stripe::MeterEventDelivery::Duplicate => stripe::MeterEventDelivery::Duplicate,
                    stripe::MeterEventDelivery::Acknowledged => {
                        stripe::MeterEventDelivery::Acknowledged
                    }
                },
            );
            outcome
        };
        if self.lose_reply.get() {
            return Err(Fault::Unavailable);
        }
        Ok(answer)
    }
}

#[test]
fn failing_stripe_reads_do_not_starve_healthy_reports_and_expire_after_retry_window() {
    let start = START - 5 * DAY;
    let end = START + 25 * DAY;
    let t0 = START;

    for scenario in ["missing_meter_item", "event_outside_stripe_period"] {
        let mut reports = Vec::new();
        let mut windows = BTreeMap::new();
        for i in 0..8 {
            let sub = format!("sub_bad{i}");
            reports.push(QueuedReport {
                identifier: format!("rep-bad{i}"),
                subscription_id: sub.clone(),
                customer_id: format!("cus_bad{i}"),
                meter_id: "mtr_dl".into(),
                event_name: "dl".into(),
                quantity: 1000,
                event_at: t0 - DAY + i,
                dated_end: Some(end),
                current_end: Some(end),
                live: true,
            });
            windows.insert(
                sub,
                if scenario == "missing_meter_item" {
                    Err(Fault::Unavailable)
                } else {
                    Ok(start..(t0 - 2 * DAY))
                },
            );
        }
        reports.push(QueuedReport {
            identifier: "rep-good".into(),
            subscription_id: "sub_good".into(),
            customer_id: "cus_good".into(),
            meter_id: "mtr_dl".into(),
            event_name: "dl".into(),
            quantity: 1000,
            event_at: t0 - DAY + 8,
            dated_end: Some(end),
            current_end: Some(end),
            live: true,
        });
        windows.insert("sub_good".into(), Ok(start..end));

        let db = MeterQueueDb::new(reports);
        let stripe = FakeStripe::new(windows);
        let clock = std::cell::Cell::new(t0);

        // Run 1 picks the 8 earlier failing reports; none are sent, all record an attempt.
        block_on(deliver_pending(&db, &stripe, || clock.get())).unwrap();
        assert!(
            stripe.sent.borrow().is_empty(),
            "{scenario}: failing reports must not send"
        );
        assert_eq!(
            db.deliveries.borrow().len(),
            8,
            "{scenario}: each failed attempt must record billing_meter_delivery"
        );

        // Run 2 (one hour later) must pick the unattempted healthy report ahead of the 8 failing ones.
        clock.set(t0 + 3600);
        block_on(deliver_pending(&db, &stripe, || clock.get())).unwrap();
        assert_eq!(
            stripe.sent.borrow().as_slice(),
            &[("rep-good".to_owned(), (t0 - DAY + 8).to_string())],
            "{scenario}: healthy report must be delivered on run 2"
        );
        assert_eq!(
            db.deliveries
                .borrow()
                .get("rep-good")
                .and_then(|d| d.accepted_at),
            Some(t0 + 3600)
        );

        // Run 3 must not re-send the accepted healthy report.
        clock.set(t0 + 7200);
        block_on(deliver_pending(&db, &stripe, || clock.get())).unwrap();
        assert_eq!(
            stripe.sent.borrow().len(),
            1,
            "{scenario}: accepted report must never duplicate-send"
        );

        // At 23h (RETRY_WINDOW_SECS), all 8 failing reports expire and stop consuming Stripe reads.
        let reads_before_expiry = stripe.reads.borrow().len();
        clock.set(t0 + RETRY_WINDOW_SECS);
        block_on(deliver_pending(&db, &stripe, || clock.get())).unwrap();
        assert_eq!(
            stripe.reads.borrow().len(),
            reads_before_expiry,
            "{scenario}: stuck reports must expire after RETRY_WINDOW_SECS"
        );
    }
}

#[test]
fn deliver_preserves_send_time_guards_duplicate_reconciliation_and_no_duplicate_sends() {
    let start = START - 5 * DAY;
    let end = START + 25 * DAY;

    // 1. Send-time guard: clock crossing into CLOSE_HOLD_SECS during meter_window aborts send.
    let clock = std::rc::Rc::new(std::cell::Cell::new(end - CLOSE_HOLD_SECS - 10));
    let report = QueuedReport {
        identifier: "rep-hold".into(),
        subscription_id: "sub_hold".into(),
        customer_id: "cus_hold".into(),
        meter_id: "mtr_dl".into(),
        event_name: "dl".into(),
        quantity: 500,
        event_at: START,
        dated_end: Some(end + 1000),
        current_end: Some(end + 1000),
        live: true,
    };
    let db = MeterQueueDb::new(vec![report.clone()]);
    let mut stripe = FakeStripe::new(BTreeMap::from([("sub_hold".into(), Ok(start..end))]));
    let tick = clock.clone();
    stripe.advance_on_read = Some(Box::new(move || tick.set(end - CLOSE_HOLD_SECS)));
    block_on(deliver_pending(&db, &stripe, || clock.get())).unwrap();
    assert!(
        stripe.sent.borrow().is_empty(),
        "must not send once send_at enters CLOSE_HOLD_SECS"
    );

    // Once Stripe opens the next period, the report re-dates and sends once.
    let next_start = end;
    let next_end = end + 30 * DAY;
    stripe
        .windows
        .borrow_mut()
        .insert("sub_hold".into(), Ok(next_start..next_end));
    stripe.advance_on_read = None;
    clock.set(next_start + 600);
    block_on(deliver_pending(&db, &stripe, || clock.get())).unwrap();
    assert_eq!(
        stripe.sent.borrow().as_slice(),
        &[("rep-hold".to_owned(), (next_start + 600).to_string())]
    );

    // 2. Duplicate response leaves delivery unconfirmed and expires retries immediately.
    let dup = QueuedReport {
        identifier: "rep-dup".into(),
        subscription_id: "sub_dup".into(),
        ..report.clone()
    };
    let db_dup = MeterQueueDb::new(vec![dup]);
    let stripe_dup = FakeStripe::new(BTreeMap::from([("sub_dup".into(), Ok(start..end))]));
    stripe_dup
        .outcomes
        .borrow_mut()
        .insert("rep-dup".into(), stripe::MeterEventDelivery::Duplicate);
    block_on(deliver_pending(&db_dup, &stripe_dup, || START + 1000)).unwrap();
    assert_eq!(stripe_dup.sent.borrow().len(), 1);
    let dup_state = db_dup.deliveries.borrow().get("rep-dup").cloned().unwrap();
    assert_eq!(dup_state.accepted_at, None);
    assert!(dup_state.first_attempt_at <= START + 1000 - RETRY_WINDOW_SECS);
    let reads_after_dup = stripe_dup.reads.borrow().len();
    block_on(deliver_pending(&db_dup, &stripe_dup, || START + 4600)).unwrap();
    assert_eq!(stripe_dup.reads.borrow().len(), reads_after_dup);

    // 3. Non-live report retires for reconciliation without calling Stripe.
    let dead = QueuedReport {
        identifier: "rep-dead".into(),
        subscription_id: "sub_dead".into(),
        live: false,
        ..report
    };
    let db_dead = MeterQueueDb::new(vec![dead]);
    let stripe_dead = FakeStripe::new(BTreeMap::new());
    block_on(deliver_pending(&db_dead, &stripe_dead, || START + 1000)).unwrap();
    assert!(stripe_dead.reads.borrow().is_empty());
    assert!(stripe_dead.sent.borrow().is_empty());
    let dead_state = db_dead
        .deliveries
        .borrow()
        .get("rep-dead")
        .cloned()
        .unwrap();
    assert_eq!(dead_state.accepted_at, None);
    assert!(dead_state.first_attempt_at <= START + 1000 - RETRY_WINDOW_SECS);
}

#[test]
fn lost_reply_replayed_before_close_accepts_once_preserving_timestamps_and_reconciles() {
    use super::super::super::reconcile::{Outcome, Window, reconcile_row};

    let start = START - 5 * DAY;
    let end = START + 3 * 3600;
    let t0 = START;
    let report = QueuedReport {
        identifier: "rep-replay".into(),
        subscription_id: "sub_replay".into(),
        customer_id: "cus_replay".into(),
        meter_id: "mtr_dl".into(),
        event_name: "dl".into(),
        quantity: 750,
        event_at: t0,
        dated_end: Some(end),
        current_end: Some(end),
        live: true,
    };
    let db = MeterQueueDb::new(vec![report]);
    let stripe = FakeStripe::new(BTreeMap::from([("sub_replay".into(), Ok(start..end))]));
    stripe.lose_reply.set(true);

    // Run 0: Stripe stores the event at t0 once, reply is lost.
    block_on(deliver_pending(&db, &stripe, || t0)).unwrap();
    assert_eq!(stripe.accepted_events.borrow().get("rep-replay"), Some(&t0));
    assert_eq!(
        db.deliveries.borrow().get("rep-replay"),
        Some(&DeliveryState {
            first_attempt_at: t0,
            last_attempt_at: t0,
            accepted_at: None,
        })
    );

    // Run 1 (before close): idempotent replay accepts once, keeping original event_at and first_attempt_at.
    stripe.lose_reply.set(false);
    block_on(deliver_pending(&db, &stripe, || t0 + 3600)).unwrap();
    assert_eq!(stripe.accepted_events.borrow().len(), 1);
    assert_eq!(stripe.accepted_events.borrow().get("rep-replay"), Some(&t0));
    assert_eq!(db.reports.borrow()[0].event_at, t0);
    assert_eq!(
        db.deliveries.borrow().get("rep-replay"),
        Some(&DeliveryState {
            first_attempt_at: t0,
            last_attempt_at: t0 + 3600,
            accepted_at: Some(t0 + 3600),
        })
    );

    // Reconcile against fake Stripe summary: confirmed before close with event_in_period true.
    let reconciled = reconcile_row(
        Window { start, end },
        "cus_replay",
        "download",
        &db.reconcile_row_for("rep-replay"),
        750,
        750,
    )
    .unwrap();
    assert_eq!(reconciled.delivery_accepted_before_close, Some(true));
    assert_eq!(reconciled.event_in_period, Some(true));
    assert_eq!(reconciled.outcome, Outcome::SummaryMatch);

    // Run 2 does not re-send.
    let sent_before = stripe.sent.borrow().len();
    block_on(deliver_pending(&db, &stripe, || t0 + 7200)).unwrap();
    assert_eq!(stripe.sent.borrow().len(), sent_before);
}

#[test]
fn never_sent_report_redates_when_close_known_only_to_stripe_without_stranding() {
    let end = START + 3 * 3600;
    let far = START + 10 * DAY;
    let t0 = START;
    let report = QueuedReport {
        identifier: "rep-unsent".into(),
        subscription_id: "sub_unsent".into(),
        customer_id: "cus_unsent".into(),
        meter_id: "mtr_dl".into(),
        event_name: "dl".into(),
        quantity: 750,
        event_at: t0,
        dated_end: Some(far),
        current_end: Some(far),
        live: true,
    };
    let db = MeterQueueDb::new(vec![report]);
    let stripe = FakeStripe::new(BTreeMap::from([(
        "sub_unsent".into(),
        Err(Fault::Unavailable),
    )]));

    // Run 0..2: Stripe read fails; event is never sent.
    for hour in 0..3 {
        block_on(deliver_pending(&db, &stripe, || t0 + hour * 3600)).unwrap();
    }
    assert!(stripe.accepted_events.borrow().is_empty());

    // Run 3: Stripe closed the period while D1 still holds far; plan_delivery re-dates and sends once.
    stripe
        .windows
        .borrow_mut()
        .insert("sub_unsent".into(), Ok(end..(end + 30 * DAY)));
    block_on(deliver_pending(&db, &stripe, || end)).unwrap();
    assert_eq!(
        stripe.accepted_events.borrow().get("rep-unsent"),
        Some(&end)
    );
    assert_eq!(db.reports.borrow()[0].event_at, end);
    assert_eq!(
        db.deliveries.borrow().get("rep-unsent"),
        Some(&DeliveryState {
            first_attempt_at: t0,
            last_attempt_at: end,
            accepted_at: Some(end),
        })
    );
}
