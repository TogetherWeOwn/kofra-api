use kofra_store::{Db, Done, Row, Stmt, Value};

use super::{BillingResult, Fault};

pub(super) async fn run(db: &impl Db, sql: &str, args: Vec<Value>) -> BillingResult<Done> {
    Ok(db.run(&Stmt::new(sql, args)).await?)
}

pub(super) async fn one(db: &impl Db, sql: &str, args: Vec<Value>) -> BillingResult<Option<Row>> {
    Ok(run(db, sql, args).await?.rows.into_iter().next())
}

pub(super) async fn founders_active(db: &impl Db, group: &str) -> BillingResult<u64> {
    one(db, include_str!("founders-count.sql"), vec![group.into()])
        .await?
        .ok_or(Fault::Unavailable)?
        .u64("active")
        .map_err(Into::into)
}

/// Persisted count of customer-creation requests that Stripe ended with a replayed error.
/// Constructed only from D1 or by recording a `stripe::PermanentFailure` under a held lease.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct CustomerFailures(i64);

impl CustomerFailures {
    pub(super) fn get(self) -> i64 {
        self.0
    }

    #[cfg(test)]
    pub(super) fn for_test(count: i64) -> Self {
        Self(count)
    }
}

/// Persisted count of annual-overage attachment requests that Stripe ended with a replayed error.
/// Constructed only from D1 or by recording a `stripe::PermanentFailure` under a held lease.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct OverageFailures(i64);

impl OverageFailures {
    pub(super) fn get(self) -> i64 {
        self.0
    }

    #[cfg(test)]
    pub(super) fn for_test(count: i64) -> Self {
        Self(count)
    }
}

pub(super) fn customer_failures(row: &Row) -> BillingResult<CustomerFailures> {
    let count = row.i64("customer_failures")?;
    if count < 0 {
        return Err(Fault::Unavailable);
    }
    Ok(CustomerFailures(count))
}

pub(super) fn overage_failures(row: &Row) -> BillingResult<OverageFailures> {
    let count = row.i64("overage_failures")?;
    if count < 0 {
        return Err(Fault::Unavailable);
    }
    Ok(OverageFailures(count))
}

pub(super) async fn account(db: &impl Db, workspace: &str) -> BillingResult<Option<Row>> {
    one(
        db,
        "SELECT * FROM billing_accounts WHERE workspace_id = ?1",
        vec![workspace.into()],
    )
    .await
}

pub(super) struct Lease<'a, D> {
    pub db: &'a D,
    pub workspace: &'a str,
    token: String,
}

impl<'a, D: Db> Lease<'a, D> {
    pub async fn acquire(db: &'a D, workspace: &'a str) -> BillingResult<Self> {
        let token = super::nonce();
        let now = super::now();
        let claim = run(
            db,
            "UPDATE billing_accounts SET lease_token = ?1, lease_until = ?2
             WHERE workspace_id = ?3 AND lease_until <= ?4",
            vec![
                (&token).into(),
                (now + 60).into(),
                workspace.into(),
                now.into(),
            ],
        )
        .await?;
        if claim.changes != 1 {
            return Err(Fault::Unavailable);
        }
        Ok(Self {
            db,
            workspace,
            token,
        })
    }

    pub async fn acquire_active(db: &'a D, workspace: &'a str) -> BillingResult<Self> {
        let token = super::nonce();
        let now = super::now();
        let claim = run(
            db,
            "UPDATE billing_accounts SET lease_token = ?1, lease_until = ?2
             WHERE workspace_id = ?3 AND lease_until <= ?4
               AND EXISTS (SELECT 1 FROM api_workspaces WHERE id = ?3 AND state = 'active')",
            vec![
                (&token).into(),
                (now + 60).into(),
                workspace.into(),
                now.into(),
            ],
        )
        .await?;
        if claim.changes != 1 {
            return Err(Fault::Unavailable);
        }
        Ok(Self {
            db,
            workspace,
            token,
        })
    }

    pub async fn update(&self, set: &str, args: Vec<Value>) -> BillingResult<()> {
        let sql = format!(
            "UPDATE billing_accounts SET {set}
            WHERE workspace_id = ?1 AND lease_token = ?2 AND lease_until > ?3"
        );
        if self.fenced(&sql, args).await? {
            Ok(())
        } else {
            Err(Fault::Unavailable)
        }
    }

    pub async fn mark_checkout_counted(&self, session: &str) -> BillingResult<bool> {
        self.fenced(include_str!("mark-checkout.sql"), vec![session.into()])
            .await
    }

    pub async fn mark_paid_counted(&self) -> BillingResult<Option<Option<String>>> {
        let done = run(
            self.db,
            include_str!("mark-paid.sql"),
            vec![
                self.workspace.into(),
                (&self.token).into(),
                super::now().into(),
            ],
        )
        .await?;
        match done.rows.first() {
            Some(row) => Ok(Some(row.opt_text("plan")?)),
            None => self.ensure_held().await.map(|()| None),
        }
    }

    pub async fn reserve_checkout_with_consent(
        &self,
        reserve_args: Vec<Value>,
        consent_args: Vec<Value>,
    ) -> BillingResult<bool> {
        let now = super::now();
        let reserve = vec![self.workspace.into(), (&self.token).into(), now.into()]
            .into_iter()
            .chain(reserve_args)
            .collect();
        let consent = vec![self.workspace.into()]
            .into_iter()
            .chain(consent_args)
            .chain([now.into(), (&self.token).into()])
            .collect();
        let done = self
            .db
            .batch(&[
                Stmt::new(include_str!("reserve-checkout.sql"), reserve),
                Stmt::new(
                    "INSERT INTO billing_checkout_consent
                     (attempt_id, workspace_id, owner_id, plan, terms_revision, start_now, tax_region, consented_at, terms_snapshot)
                     SELECT attempt_id, workspace_id, ?3, ?4, ?5, ?6, ?7, ?9, ?8 FROM billing_accounts
                     WHERE workspace_id = ?1 AND attempt_id = ?2 AND lease_token = ?10 AND lease_until > ?9
                     ON CONFLICT(attempt_id) DO NOTHING",
                    consent,
                ),
            ])
            .await?;
        Ok(done.first().is_some_and(|d| d.changes == 1))
    }

    pub async fn ensure_held(&self) -> BillingResult<()> {
        self.update("lease_until = lease_until", vec![]).await
    }

    /// Advances the persisted customer-creation failure generation only when Stripe proved the
    /// earlier key failed permanently and this lease still holds the expected generation.
    pub async fn record_customer_failure(
        &self,
        current: CustomerFailures,
        _proof: &super::stripe::PermanentFailure,
    ) -> BillingResult<CustomerFailures> {
        let next = current.0.checked_add(1).ok_or(Fault::Unavailable)?;
        let updated = self
            .fenced(
                "UPDATE billing_accounts SET customer_failures = ?4
                 WHERE workspace_id = ?1 AND lease_token = ?2 AND lease_until > ?3
                   AND customer_id IS NULL AND customer_failures = ?5",
                vec![next.into(), current.0.into()],
            )
            .await?;
        if updated {
            Ok(CustomerFailures(next))
        } else {
            Err(Fault::Unavailable)
        }
    }

    /// Advances the persisted overage-attachment failure generation only when Stripe proved the
    /// earlier key failed permanently and this lease still holds the expected generation.
    pub async fn record_overage_failure(
        &self,
        current: OverageFailures,
        _proof: &super::stripe::PermanentFailure,
    ) -> BillingResult<OverageFailures> {
        let next = current.0.checked_add(1).ok_or(Fault::Unavailable)?;
        let updated = self
            .fenced(
                "UPDATE billing_accounts SET overage_failures = ?4
                 WHERE workspace_id = ?1 AND lease_token = ?2 AND lease_until > ?3
                   AND overage_failures = ?5",
                vec![next.into(), current.0.into()],
            )
            .await?;
        if updated {
            Ok(OverageFailures(next))
        } else {
            Err(Fault::Unavailable)
        }
    }

    async fn fenced(&self, sql: &str, args: Vec<Value>) -> BillingResult<bool> {
        let args = vec![
            self.workspace.into(),
            (&self.token).into(),
            super::now().into(),
        ]
        .into_iter()
        .chain(args)
        .collect();
        Ok(run(self.db, sql, args).await?.changes == 1)
    }

    pub async fn record_period(&self, period: Period<'_>) -> BillingResult<()> {
        let done = run(
            self.db,
            "INSERT INTO billing_usage_periods
               (workspace_id, start_at, end_at, customer_id, subscription_id, plan, download_meter_id, storage_meter_id, plan_snapshot)
             SELECT workspace_id, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11 FROM billing_accounts
             WHERE workspace_id = ?1 AND lease_token = ?2 AND lease_until > ?3
             ON CONFLICT(workspace_id, start_at) DO UPDATE SET start_at = excluded.start_at
             WHERE end_at = excluded.end_at AND customer_id = excluded.customer_id
               AND subscription_id = excluded.subscription_id AND plan = excluded.plan
               AND download_meter_id = excluded.download_meter_id AND storage_meter_id IS excluded.storage_meter_id",
            vec![
                self.workspace.into(),
                (&self.token).into(),
                super::now().into(),
                period.start.into(),
                period.end.into(),
                period.customer.into(),
                period.subscription.into(),
                period.plan.into(),
                period.download_meter.into(),
                period.storage_meter.map_or(Value::Null, Value::from),
                period.plan_snapshot.into(),
            ],
        )
        .await?;
        if done.changes != 1 {
            return Err(Fault::Unavailable);
        }
        Ok(())
    }

    #[cfg(test)]
    pub(super) fn held(db: &'a D, workspace: &'a str) -> Self {
        Self {
            db,
            workspace,
            token: "lease_1".into(),
        }
    }

    pub(super) fn token(&self) -> &str {
        &self.token
    }

    #[cfg(test)]
    pub(super) fn for_test(db: &'a D, workspace: &'a str) -> Self {
        Self {
            db,
            workspace,
            token: "lease_fixture".into(),
        }
    }

    pub async fn record_customer_action(
        &self,
        subscription: &str,
        owner: &str,
        kind: &str,
        manual_review: bool,
    ) -> BillingResult<()> {
        let result = run(self.db,
            "INSERT INTO billing_customer_actions (workspace_id, subscription_id, owner_id, kind, requested_at, manual_review)
             SELECT workspace_id, ?4, ?5, ?6, ?3, ?7 FROM billing_accounts
             WHERE workspace_id = ?1 AND lease_token = ?2 AND lease_until > ?3 AND subscription_id = ?4
             ON CONFLICT(workspace_id, subscription_id, kind) DO UPDATE SET
               manual_review = CASE WHEN excluded.manual_review = 1 THEN 1 ELSE manual_review END",
            vec![self.workspace.into(), (&self.token).into(), super::now().into(),
                 subscription.into(), owner.into(), kind.into(), i64::from(manual_review).into()],
        ).await?;
        if result.changes != 1 {
            return Err(Fault::Unavailable);
        }
        Ok(())
    }

    pub async fn queue_job(
        &self,
        subscription: &str,
        kind: &str,
        due_at: i64,
    ) -> BillingResult<()> {
        let done = run(
            self.db,
            "INSERT OR IGNORE INTO billing_lifecycle_jobs (workspace_id, subscription_id, kind, due_at)
             SELECT workspace_id, ?4, ?5, ?6 FROM billing_accounts
             WHERE workspace_id = ?1 AND lease_token = ?2 AND lease_until > ?3 AND subscription_id = ?4",
            vec![self.workspace.into(), (&self.token).into(), super::now().into(),
                 subscription.into(), kind.into(), due_at.into()],
        ).await?;
        if done.changes == 0 {
            self.ensure_held().await?;
        }
        Ok(())
    }

    pub async fn queue_notice(
        &self,
        subscription: &str,
        kind: &str,
        due_at: i64,
        message: &str,
    ) -> BillingResult<()> {
        let done = run(self.db,
            "INSERT OR IGNORE INTO billing_lifecycle_jobs (workspace_id, subscription_id, kind, due_at, message)
             SELECT workspace_id, ?4, ?5, ?6, ?7 FROM billing_accounts
             WHERE workspace_id = ?1 AND lease_token = ?2 AND lease_until > ?3 AND subscription_id = ?4",
            vec![self.workspace.into(), (&self.token).into(), super::now().into(),
                 subscription.into(), kind.into(), due_at.into(), message.into()],
        ).await?;
        if done.changes == 0 {
            self.ensure_held().await?;
        }
        Ok(())
    }

    pub async fn queue_payment_failure_notice(
        &self,
        subscription: &str,
        failed_at: i64,
    ) -> BillingResult<()> {
        let queued = self
            .fenced(
                include_str!("queue-payment-failure.sql"),
                vec![subscription.into(), failed_at.into(),
                    "A payment for your Kofra subscription failed. Open Billing in the Kofra console to manage your payment method and review the unpaid invoice.".into()],
            )
            .await?;
        if !queued {
            self.ensure_held().await?;
        }
        Ok(())
    }

    pub async fn finish<T>(self, outcome: BillingResult<T>) -> BillingResult<T> {
        run(
            self.db,
            "UPDATE billing_accounts SET lease_token = NULL, lease_until = 0
             WHERE workspace_id = ?1 AND lease_token = ?2",
            vec![self.workspace.into(), self.token.into()],
        )
        .await?;
        outcome
    }
}

pub(super) struct Period<'a> {
    pub start: i64,
    pub end: i64,
    pub customer: &'a str,
    pub subscription: &'a str,
    pub plan: &'a str,
    pub plan_snapshot: &'a str,
    pub download_meter: &'a str,
    pub storage_meter: Option<&'a str>,
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use kofra_store::DbError;
    use pollster::block_on;

    use super::*;

    struct Changes(RefCell<Vec<u64>>);

    impl Db for Changes {
        async fn run(&self, _: &Stmt) -> Result<Done, DbError> {
            Ok(Done {
                rows: Vec::new(),
                changes: self.0.borrow_mut().remove(0),
            })
        }

        async fn batch(&self, _: &[Stmt]) -> Result<Vec<Done>, DbError> {
            Err(DbError::Other)
        }
    }

    fn lease(db: &Changes) -> Lease<'_, Changes> {
        Lease::held(db, "ws_1")
    }

    #[test]
    fn a_checkout_and_its_consent_are_saved_in_one_batch() {
        struct Batches(RefCell<Vec<Vec<String>>>);

        impl Db for Batches {
            async fn run(&self, stmt: &Stmt) -> Result<Done, DbError> {
                panic!("written outside the batch: {}", stmt.sql);
            }

            async fn batch(&self, stmts: &[Stmt]) -> Result<Vec<Done>, DbError> {
                let sql = stmts.iter().map(|stmt| stmt.sql.clone()).collect();
                self.0.borrow_mut().push(sql);
                Err(DbError::Other)
            }
        }

        let db = Batches(RefCell::default());
        let lease = Lease::held(&db, "ws_1");
        assert!(block_on(lease.reserve_checkout_with_consent(vec![], vec![])).is_err());
        let batches = db.0.borrow();
        let [batch] = &batches[..] else {
            panic!("{} batches", batches.len());
        };
        assert!(batch[0].contains("attempt_id"), "{}", batch[0]);
        assert!(
            batch[1].contains("INSERT INTO billing_checkout_consent"),
            "{}",
            batch[1]
        );
    }

    #[test]
    fn a_write_with_nothing_to_do_fails_once_the_lease_is_lost_so_stripe_retries() {
        for held in [1, 0] {
            let db = Changes(RefCell::new(vec![0, held]));
            let paid = block_on(lease(&db).mark_paid_counted());
            let db = Changes(RefCell::new(vec![0, held]));
            let notice = block_on(lease(&db).queue_payment_failure_notice("sub_1", 1));
            let db = Changes(RefCell::new(vec![0, held]));
            let job = block_on(lease(&db).queue_job("sub_1", "read_only", 1));
            let db = Changes(RefCell::new(vec![0, held]));
            let queued = block_on(lease(&db).queue_notice("sub_1", "renewal_reminder", 1, "msg"));
            if held == 1 {
                assert!(matches!(paid, Ok(None)), "{paid:?}");
                assert!(notice.is_ok(), "{notice:?}");
                assert!(job.is_ok(), "{job:?}");
                assert!(queued.is_ok(), "{queued:?}");
            } else {
                assert!(matches!(paid, Err(Fault::Unavailable)), "{paid:?}");
                assert!(matches!(notice, Err(Fault::Unavailable)), "{notice:?}");
                assert!(matches!(job, Err(Fault::Unavailable)), "{job:?}");
                assert!(matches!(queued, Err(Fault::Unavailable)), "{queued:?}");
            }
        }
    }

    #[test]
    fn failure_counts_advance_only_when_fenced_cas_succeeds() {
        struct RecordingDb {
            changes: RefCell<Vec<u64>>,
            seen: RefCell<Vec<(String, Vec<Value>)>>,
        }
        impl Db for RecordingDb {
            async fn run(&self, stmt: &Stmt) -> Result<Done, DbError> {
                self.seen
                    .borrow_mut()
                    .push((stmt.sql.clone(), stmt.params.clone()));
                Ok(Done {
                    rows: Vec::new(),
                    changes: self.changes.borrow_mut().remove(0),
                })
            }
            async fn batch(&self, _: &[Stmt]) -> Result<Vec<Done>, DbError> {
                Err(DbError::Other)
            }
        }

        let proof = super::super::stripe::PermanentFailure::for_test();
        let db = RecordingDb {
            changes: RefCell::new(vec![1, 1]),
            seen: RefCell::default(),
        };
        assert_eq!(
            block_on(Lease::held(&db, "ws_1").record_customer_failure(CustomerFailures(0), &proof))
                .unwrap(),
            CustomerFailures(1)
        );
        assert_eq!(
            block_on(Lease::held(&db, "ws_1").record_overage_failure(OverageFailures(2), &proof))
                .unwrap(),
            OverageFailures(3)
        );
        let seen = db.seen.borrow();
        assert!(seen[0].0.contains("lease_token = ?2 AND lease_until > ?3"));
        assert!(
            seen[0]
                .0
                .contains("customer_id IS NULL AND customer_failures = ?5")
        );
        assert_eq!(seen[0].1[3], Value::Int(1));
        assert_eq!(seen[0].1[4], Value::Int(0));
        assert!(seen[1].0.contains("lease_token = ?2 AND lease_until > ?3"));
        assert!(seen[1].0.contains("overage_failures = ?5"));
        assert_eq!(seen[1].1[3], Value::Int(3));
        assert_eq!(seen[1].1[4], Value::Int(2));

        let lost = Changes(RefCell::new(vec![0, 0]));
        assert!(matches!(
            block_on(lease(&lost).record_customer_failure(CustomerFailures(0), &proof)),
            Err(Fault::Unavailable)
        ));
        assert!(matches!(
            block_on(lease(&lost).record_overage_failure(OverageFailures(0), &proof)),
            Err(Fault::Unavailable)
        ));
    }
}
