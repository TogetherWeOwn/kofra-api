//! Billing deadlines and durable work records. Storage and notification workers
//! need to check the workspace's current subscription again when handling a job.
use kofra_store::{Db, Value};

use super::{BillingResult, db, now, policy::Policy};

const DAY: i64 = 86_400;

struct Timeline {
    read_only_at: Option<i64>,
    end_at: i64,
    delete_at: i64,
}

impl Timeline {
    fn new(policy: &Policy, payment_failed_at: Option<i64>, ended_at: Option<i64>) -> Option<Self> {
        let read_only_at = payment_failed_at.map(|at| at + DAY * policy.dunning_retry_days);
        let end_at = ended_at
            .into_iter()
            .chain(read_only_at.map(|at| at + DAY * policy.read_only_before_end_days))
            .max()?;
        Some(Self {
            read_only_at,
            end_at,
            delete_at: end_at + DAY * policy.data_retention_after_end_days,
        })
    }

    fn jobs(&self, policy: &Policy) -> Vec<(&'static str, i64)> {
        let mut jobs = vec![("end_subscription", self.end_at)];
        if let Some(at) = self.read_only_at {
            jobs.push(("read_only", at));
        }
        if policy.billing_data_delete_enabled {
            jobs.extend(
                policy
                    .deletion_warning_days
                    .iter()
                    .map(|days| ("deletion_warning", self.delete_at - days * DAY)),
            );
            jobs.push(("delete_data", self.delete_at));
        }
        jobs
    }
}

/// Queue work only for a subscription with a verified paid invoice. This
/// Worker has no storage endpoint capable of applying these transitions.
pub(super) async fn schedule_due(db: &impl Db, policy: &Policy) -> BillingResult<()> {
    let time = now();
    let rows = db::run(
        db,
        "SELECT workspace_id, subscription_id, payment_failed_at, billing_ended_at
         FROM billing_accounts WHERE next_lifecycle_at <= ?1
         AND ever_billed = 1 AND subscription_id IS NOT NULL
         ORDER BY next_lifecycle_at, workspace_id LIMIT 16",
        vec![time.into()],
    )
    .await?
    .rows;
    for row in rows {
        let workspace = row.text("workspace_id")?;
        let lease = match db::Lease::acquire(db, &workspace).await {
            Ok(lease) => lease,
            Err(_) => continue,
        };
        let result = async {
            let state = db::account(db, &workspace)
                .await?
                .ok_or(super::Fault::Unavailable)?;
            let failed = state
                .opt_u64("payment_failed_at")?
                .map(i64::try_from)
                .transpose()
                .ok()
                .flatten();
            let ended = state
                .opt_u64("billing_ended_at")?
                .map(i64::try_from)
                .transpose()
                .ok()
                .flatten();
            let subscription = state.text("subscription_id")?;
            let mut next = None;
            if let Some(timeline) = Timeline::new(policy, failed, ended) {
                for (kind, at) in timeline.jobs(policy) {
                    if at <= time {
                        lease.queue_job(&subscription, kind, at).await?;
                    } else {
                        next = Some(next.map_or(at, |old: i64| old.min(at)));
                    }
                }
            }
            lease
                .update(
                    "next_lifecycle_at = ?4",
                    vec![next.map_or(Value::Null, Value::from)],
                )
                .await
        }
        .await;
        lease.finish(result).await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unpaid_billing_reaches_day_74_after_day_67_and_day_73_warnings() {
        let base = 100 * DAY;
        let policy = super::super::tests::test_policy();
        let timeline = Timeline::new(&policy, Some(base), None).unwrap();
        assert_eq!(
            timeline.jobs(&policy),
            vec![
                ("end_subscription", base + 44 * DAY),
                ("read_only", base + 14 * DAY),
                ("deletion_warning", base + 67 * DAY),
                ("deletion_warning", base + 73 * DAY),
                ("delete_data", base + 74 * DAY),
            ]
        );
        assert!(Timeline::new(&policy, None, None).is_none());
    }

    #[test]
    fn stripe_cancellation_during_retries_cannot_accelerate_deletion() {
        let start = 100 * DAY;
        let policy = super::super::tests::test_policy();
        let timeline = Timeline::new(&policy, Some(start), Some(start + 14 * DAY)).unwrap();
        assert_eq!(timeline.end_at, start + 44 * DAY);
        assert_eq!(timeline.delete_at, start + 74 * DAY);
    }

    #[test]
    fn deletion_switch_off_leaves_only_dunning_and_subscription_end() {
        let mut policy = super::super::tests::test_policy();
        policy.billing_data_delete_enabled = false;
        let end = 100 * DAY;
        let timeline = Timeline::new(&policy, None, Some(end)).unwrap();
        assert_eq!(timeline.jobs(&policy), vec![("end_subscription", end)]);
    }
}
