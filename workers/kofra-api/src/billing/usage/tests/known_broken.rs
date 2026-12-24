//! Rules of the `verify-usage-totals` catalog that are false today. Each test
//! states the rule and passes only while it fails, so a fix turns the test red:
//! drop `should_panic` then, and mark the rule proven.

use super::super::super::tests::test_policy;
use super::*;

/// B19 (positive after-midnight offsets 1..=CLOSE_HOLD_SECS), issue 234.
#[test]
#[should_panic(expected = "closes after midnight leave no sendable second")]
fn a_period_closing_just_after_midnight_can_be_reported_before_it_closes() {
    let unsendable: Vec<i64> = (1..=CLOSE_HOLD_SECS)
        .filter(|&after_midnight| {
            let end = NOV_1 + after_midnight;
            let window = end - 30 * DAY..end;
            let mut seconds = NOV_1..end;
            assert!(!seconds.is_empty());
            !seconds.any(|time| sendable(&window, time))
        })
        .collect();
    assert!(
        unsendable.is_empty(),
        "closes after midnight leave no sendable second: {}..={}",
        unsendable[0],
        unsendable[unsendable.len() - 1]
    );
}

/// B19 (exact-midnight close through report_window and plan_delivery), issue 234.
#[test]
#[should_panic(
    expected = "an exact-midnight close cannot be generated and delivered before the period closes"
)]
fn a_period_closing_at_exact_midnight_can_be_reported_before_it_closes() {
    let start = NOV_1 - 30 * DAY;
    let end = NOV_1;
    let window = start..end;
    let reportable_before_close = ((end - 3600)..end).any(|time| {
        matches!(
            report_window(start, end, false, None, None, time),
            ReportWindow::Days(_, _)
        ) && matches!(
            plan_delivery(time, Some(end), &window, time),
            DeliveryPlan::Send(_)
        )
    });
    assert!(
        matches!(
            report_window(start, end, false, None, None, end),
            ReportWindow::Days(_, _)
        ),
        "report generation unlocks only at midnight"
    );
    let deliverable_at_midnight = matches!(
        plan_delivery(end, Some(end), &window, end),
        DeliveryPlan::Send(_)
    );
    assert!(
        reportable_before_close || deliverable_at_midnight,
        "an exact-midnight close cannot be generated and delivered before the period closes"
    );
}

/// B21a, issue 234.
#[test]
#[should_panic(expected = "a later policy changed an agreed allowance")]
fn a_subscriber_keeps_the_download_allowance_agreed_at_checkout() {
    let overage = |policy: &Policy| {
        let used = Billable::Fixed {
            downloads: 100_000_000_000_000,
            days: 30,
        };
        let agreed = Plan::find(&test_policy(), "vault-12m").unwrap();
        quantities(&used, agreed, policy).unwrap()
    };
    let mut later = test_policy();
    later.download_multiple -= 1;
    assert_eq!(
        overage(&test_policy()),
        overage(&later),
        "a later policy changed an agreed allowance"
    );
}

/// B21b, issue 234.
#[test]
#[should_panic(expected = "a split month bills the minimum twice")]
fn a_month_split_by_a_cycle_reset_bills_one_monthly_minimum() {
    let billed = |days| {
        let idle = Billable::Metered(Measured {
            storage_mb: 0,
            storage_bytes: 0,
            downloads: 0,
            days,
        });
        let plan = Plan::find(&test_policy(), "storage-1m").unwrap();
        quantities(&idle, plan, &test_policy()).unwrap().0.unwrap()
    };
    assert_eq!(
        billed(13) + billed(17),
        billed(30),
        "a split month bills the minimum twice"
    );
}
