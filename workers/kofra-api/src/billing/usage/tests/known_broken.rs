//! Rules of the `verify-usage-totals` catalog that are false today. Each test
//! states the rule and passes only while it fails, so a fix turns the test red:
//! drop `should_panic` then, and mark the rule proven.

use super::super::super::tests::test_policy;
use super::*;

/// B19, issue 234.
#[test]
#[should_panic(expected = "leaves no second to report it in")]
fn a_period_closing_just_after_midnight_can_be_reported_before_it_closes() {
    for after_midnight in 0..3600 {
        let end = NOV_1 + after_midnight;
        let window = end - 30 * DAY..end;
        assert!(
            (NOV_1..end).any(|time| sendable(&window, time)),
            "a close {after_midnight}s after midnight leaves no second to report it in"
        );
    }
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
