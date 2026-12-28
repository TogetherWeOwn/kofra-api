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

/// B6c, issue 68: after a lost Stripe reply and a period close, duplicate detection
/// must keep the original stored event_at and first_attempt_at intact for reconciliation
/// (keeping reconcile.rs event_in_period accurate) while stopping further retries.
fn assert_lost_reply_duplicate_preserves_original_timestamps(label: &str, dated_end: i64) {
    use super::super::super::reconcile::{Outcome, Window, reconcile_row};
    use super::totals::{FakeStripe, MeterQueueDb, QueuedReport};
    use pollster::block_on;
    use std::collections::BTreeMap;

    let start = NOV_1;
    let t0 = NOV_1 + DAY;
    let close = t0 + 3 * 3600;

    let report = QueuedReport {
        identifier: "rep-lost".into(),
        subscription_id: "sub_lost".into(),
        customer_id: "cus_lost".into(),
        meter_id: "mtr_dl".into(),
        event_name: "dl".into(),
        quantity: 750,
        event_at: t0,
        dated_end: Some(dated_end),
        current_end: Some(dated_end),
        live: true,
    };
    let db = MeterQueueDb::new(vec![report]);
    let stripe = FakeStripe::new(BTreeMap::from([("sub_lost".into(), Ok(start..close))]));
    stripe.lose_reply.set(true);

    // Hours 0..2: Stripe accepts once at t0, but the reply is lost.
    for hour in 0..3 {
        block_on(deliver_pending(&db, &stripe, || t0 + hour * 3600)).unwrap();
    }
    assert_eq!(stripe.accepted_events.borrow().len(), 1);
    assert_eq!(stripe.accepted_events.borrow().get("rep-lost"), Some(&t0));

    // Hour 3: Stripe rolls to the next period and stops dropping replies; re-dated send hits Duplicate.
    stripe
        .windows
        .borrow_mut()
        .insert("sub_lost".into(), Ok(close..(close + 30 * DAY)));
    stripe.lose_reply.set(false);
    block_on(deliver_pending(&db, &stripe, || close)).unwrap();

    // Single acceptance in Stripe and zero duplicate retries on later runs.
    assert_eq!(stripe.accepted_events.borrow().len(), 1);
    assert_eq!(stripe.accepted_events.borrow().get("rep-lost"), Some(&t0));
    let reads_after_dup = stripe.reads.borrow().len();
    let sends_after_dup = stripe.sent.borrow().len();
    block_on(deliver_pending(&db, &stripe, || close + 3600)).unwrap();
    assert_eq!(stripe.reads.borrow().len(), reads_after_dup);
    assert_eq!(stripe.sent.borrow().len(), sends_after_dup);

    let stored_event_at = db.reports.borrow()[0].event_at;
    let delivery = db.deliveries.borrow().get("rep-lost").cloned().unwrap();
    let reconciled = reconcile_row(
        Window { start, end: close },
        "cus_lost",
        "download",
        &db.reconcile_row_for("rep-lost"),
        750,
        750,
    )
    .unwrap();
    assert_eq!(delivery.accepted_at, None);
    assert_eq!(reconciled.delivery_accepted_before_close, Some(false));
    assert_eq!(reconciled.outcome, Outcome::DeliveryUnconfirmed);

    assert!(
        stored_event_at == t0
            && delivery.first_attempt_at == t0
            && reconciled.event_in_period == Some(true),
        "lost reply followed by duplicate after period close corrupted stored timestamps ({label}): \
         event_at={stored_event_at} (expected {t0}), first_attempt_at={} (expected {t0}), \
         event_in_period={:?}",
        delivery.first_attempt_at,
        reconciled.event_in_period
    );
}

#[test]
#[should_panic(
    expected = "lost reply followed by duplicate after period close corrupted stored timestamps (close_known_only_to_stripe)"
)]
fn lost_reply_followed_by_duplicate_after_close_known_only_to_stripe_preserves_original_timestamps()
{
    let t0 = NOV_1 + DAY;
    assert_lost_reply_duplicate_preserves_original_timestamps(
        "close_known_only_to_stripe",
        t0 + 10 * DAY,
    );
}

#[test]
#[should_panic(
    expected = "lost reply followed by duplicate after period close corrupted stored timestamps (close_known_to_d1)"
)]
fn lost_reply_followed_by_duplicate_after_close_known_to_d1_preserves_original_timestamps() {
    let t0 = NOV_1 + DAY;
    assert_lost_reply_duplicate_preserves_original_timestamps("close_known_to_d1", t0 + 3 * 3600);
}
