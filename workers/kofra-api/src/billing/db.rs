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

    /// [`Self::acquire`], only while the workspace is active (checkout).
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

    /// Every workspace write is fenced, including a write from a stalled Worker.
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

    /// Marks `session` as counted for the funnel's `checkout_start`: true only
    /// the first time, so a retried or recovered session counts once.
    pub async fn mark_checkout_counted(&self, session: &str) -> BillingResult<bool> {
        self.fenced(include_str!("mark-checkout.sql"), vec![session.into()])
            .await
    }

    /// Marks the current subscription as counted for the funnel's `paid`:
    /// `Some(plan)` only the first time it is active with a verified payment.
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
            // Nothing to count, or the lease was lost: a lost lease fails the
            // delivery, so Stripe retries it instead of the count being lost.
            None => self
                .update("lease_until = lease_until", vec![])
                .await
                .map(|()| None),
        }
    }

    pub async fn reserve_checkout(&self, args: Vec<Value>) -> BillingResult<bool> {
        self.fenced(include_str!("reserve-checkout.sql"), args)
            .await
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

    pub(super) fn token(&self) -> &str {
        &self.token
    }

    pub async fn record_customer_action(
        &self,
        subscription: &str,
        owner: &str,
        kind: &str,
    ) -> BillingResult<()> {
        let result = run(self.db,
            "INSERT INTO billing_customer_actions (workspace_id, subscription_id, owner_id, kind, requested_at)
             SELECT workspace_id, ?4, ?5, ?6, ?3 FROM billing_accounts
             WHERE workspace_id = ?1 AND lease_token = ?2 AND lease_until > ?3 AND subscription_id = ?4
             ON CONFLICT(workspace_id, subscription_id, kind) DO UPDATE SET kind = excluded.kind",
            vec![self.workspace.into(), (&self.token).into(), super::now().into(),
                 subscription.into(), owner.into(), kind.into()],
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
        run(
            self.db,
            "INSERT OR IGNORE INTO billing_lifecycle_jobs (workspace_id, subscription_id, kind, due_at)
             SELECT workspace_id, ?4, ?5, ?6 FROM billing_accounts
             WHERE workspace_id = ?1 AND lease_token = ?2 AND lease_until > ?3 AND subscription_id = ?4",
            vec![self.workspace.into(), (&self.token).into(), super::now().into(),
                 subscription.into(), kind.into(), due_at.into()],
        ).await?;
        Ok(())
    }

    pub async fn queue_notice(
        &self,
        subscription: &str,
        kind: &str,
        due_at: i64,
        message: &str,
    ) -> BillingResult<()> {
        run(self.db,
            "INSERT OR IGNORE INTO billing_lifecycle_jobs (workspace_id, subscription_id, kind, due_at, message)
             SELECT workspace_id, ?4, ?5, ?6, ?7 FROM billing_accounts
             WHERE workspace_id = ?1 AND lease_token = ?2 AND lease_until > ?3 AND subscription_id = ?4",
            vec![self.workspace.into(), (&self.token).into(), super::now().into(),
                 subscription.into(), kind.into(), due_at.into(), message.into()],
        ).await?;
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
            // An existing notice is success. A lost lease must fail the webhook so Stripe retries.
            self.update("lease_until = lease_until", vec![]).await?;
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
