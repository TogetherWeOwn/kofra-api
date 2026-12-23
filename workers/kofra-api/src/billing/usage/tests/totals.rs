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
    for days in 28..=31 {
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
    for days in 28..=31 {
        let all: Vec<i64> = (0..days).map(|day| START + day * DAY).collect();
        assert!(measured(all.clone(), days));
        for missing in 0..all.len() {
            let mut some = all.clone();
            some.remove(missing);
            assert!(!measured(some, days), "day {} has no sample", missing + 1);
        }
    }
}
