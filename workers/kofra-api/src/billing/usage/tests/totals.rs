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
