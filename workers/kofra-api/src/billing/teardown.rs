//! Journey fixture teardown, before its erase (`crate::journey_teardown`).
//! A journey fixture pays in Stripe test mode, which leaves a test
//! subscription and billing records; the fixture erase refuses a workspace
//! with billing records. This ends each workspace's test subscription and
//! deletes its billing records, so the normal erase can run.
//!
//! Test mode only: with a live key it refuses before reading anything else.
//! The caller has checked that every member of these workspaces is a journey
//! fixture; each delete repeats that check, so a workspace that gained
//! another member keeps its records.

use kofra_store::{Db, Stmt, Value};
use serde::Deserialize;
use serde_json::json;
use worker::Env;

use super::{BillingResult, Fault, db, stripe_config};

/// The deletes, children first (`journey-teardown.sql`).
const DELETES: &str = include_str!("journey-teardown.sql");

/// The statements of [`DELETES`]: each ends with `;` at a line end; comment
/// lines are dropped.
fn deletes() -> impl Iterator<Item = String> {
    DELETES
        .split(";\n")
        .map(|part| {
            part.lines()
                .filter(|line| !line.starts_with("--"))
                .collect::<Vec<_>>()
                .join("\n")
        })
        .filter(|sql| !sql.trim().is_empty())
}

#[derive(Deserialize)]
struct Subscription {
    status: String,
}

/// Ends the test subscriptions of `workspaces` and deletes their billing
/// records. Answers the counts.
pub(crate) async fn journey(
    env: &Env,
    database: &impl Db,
    workspaces: &[String],
) -> BillingResult<serde_json::Value> {
    let stripe = stripe_config(env)?;
    if stripe.live {
        return Err(Fault::Conflict);
    }
    let journey = format!(
        "{}_%@{}",
        kofra_account::email::JOURNEY_PREFIX,
        kofra_account::email::FIXTURE_DOMAIN
    );
    let mut ended = 0_u64;
    let mut deleted = 0_u64;
    for workspace in workspaces {
        let Some(row) = db::account(database, workspace).await? else {
            continue;
        };
        if let Some(sub) = row.opt_text("subscription_id")? {
            if !super::stripe::object_id(&sub, "sub_") {
                return Err(Fault::Unavailable);
            }
            let path = format!("/subscriptions/{sub}");
            let current: Subscription = stripe.get(&path).await?;
            if current.status != "canceled" && current.status != "incomplete_expired" {
                let _: Subscription = stripe.delete(&path).await?;
                ended += 1;
            }
        }
        let statements: Vec<Stmt> = deletes()
            .map(|sql| {
                Stmt::new(
                    sql,
                    vec![
                        Value::from(workspace.as_str()),
                        Value::from(journey.as_str()),
                    ],
                )
            })
            .collect();
        for done in database.batch(&statements).await? {
            deleted += done.changes;
        }
    }
    Ok(json!({ "subscriptions_ended": ended, "billing_rows_deleted": deleted }))
}

#[cfg(test)]
mod tests {
    #[test]
    fn eight_deletes_children_first() {
        let tables: Vec<String> = super::deletes()
            .map(|sql| sql.split_whitespace().nth(2).unwrap_or_default().to_owned())
            .collect();
        assert_eq!(
            tables,
            [
                "billing_meter_delivery",
                "billing_meter_reports",
                "billing_usage_periods",
                "billing_storage_daily",
                "billing_lifecycle_jobs",
                "billing_customer_actions",
                "billing_checkout_consent",
                "billing_accounts"
            ]
        );
    }
}
