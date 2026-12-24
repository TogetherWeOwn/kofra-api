use kofra_store::{Db, DbError, Row, Stmt, Value};
use serde::Deserialize;
use serde_json::json;
use worker::Env;

use super::{BillingResult, Fault, db, stripe_config};

const GUARD: &str = include_str!("journey-teardown-guard.sql");

const DELETES: &str = include_str!("journey-teardown.sql");

fn deletes() -> impl Iterator<Item = String> {
    statements(DELETES)
}

fn statements(sql: &str) -> impl Iterator<Item = String> {
    sql.split(";\n")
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

#[derive(Deserialize)]
struct SubscriptionItem {
    id: String,
}

#[derive(Deserialize)]
struct SubscriptionList {
    data: Vec<SubscriptionItem>,
    has_more: bool,
}

const ONLY_JOURNEY: &str = "EXISTS (SELECT 1 FROM api_members WHERE workspace_id = ?1) \
     AND NOT EXISTS (SELECT 1 FROM api_members AS m WHERE m.workspace_id = ?1 \
       AND NOT EXISTS (SELECT 1 FROM account_users AS u \
         WHERE u.id = m.user_id AND u.email_key LIKE ?2))";

fn ended(status: &str) -> bool {
    matches!(status, "canceled" | "incomplete_expired")
}

async fn end_subscription(stripe: &super::stripe::TestMode<'_>, sub: &str) -> BillingResult<bool> {
    if !super::stripe::object_id(sub, "sub_") {
        return Err(Fault::Unavailable);
    }
    let path = format!("/subscriptions/{sub}");
    let Some(current) = stripe.get_existing::<Subscription>(&path).await? else {
        return Ok(false);
    };
    if ended(&current.status) {
        return Ok(false);
    }
    let after: Subscription = stripe.delete(&path).await?;
    if !ended(&after.status) {
        return Err(Fault::Unavailable);
    }
    Ok(true)
}

async fn clear_stripe(
    stripe: &super::stripe::TestMode<'_>,
    workspace: &str,
    row: &Row,
) -> BillingResult<u64> {
    let Some(customer) = row.opt_text("customer_id")? else {
        return if row.opt_text("subscription_id")?.is_some()
            || row.opt_text("checkout_id")?.is_some()
        {
            Err(Fault::Unavailable)
        } else {
            Ok(0)
        };
    };
    if !super::stripe::object_id(&customer, "cus_") {
        return Err(Fault::Unavailable);
    }
    let sessions: super::sessions::SessionList = stripe
        .get(&format!("/checkout/sessions?customer={customer}&limit=100"))
        .await?;
    if sessions.has_more {
        return Err(Fault::Unavailable);
    }
    for session in sessions.data {
        if session.client_reference_id.as_deref() != Some(workspace) {
            return Err(Fault::Unavailable);
        }
        if session.status == "open" {
            let expired: super::sessions::Checkout = stripe
                .post(
                    &format!("/checkout/sessions/{}/expire", session.id),
                    &[],
                    None,
                )
                .await?;
            if expired.status != "expired" {
                return Err(Fault::Unavailable);
            }
        }
    }

    let subscriptions: SubscriptionList = stripe
        .get(&format!(
            "/subscriptions?customer={customer}&status=all&limit=100"
        ))
        .await?;
    if subscriptions.has_more {
        return Err(Fault::Unavailable);
    }
    let mut ended = 0;
    for sub in subscriptions.data {
        if end_subscription(stripe, &sub.id).await? {
            ended += 1;
        }
    }
    Ok(ended)
}

pub(crate) async fn journey(
    env: &Env,
    database: &impl Db,
    workspaces: &[String],
) -> BillingResult<serde_json::Value> {
    let pattern = format!(
        "{}_%@{}",
        kofra_account::email::JOURNEY_PREFIX,
        kofra_account::email::FIXTURE_DOMAIN
    );
    let mut leases = Vec::new();
    let mut guards = Vec::new();
    let mut close = Vec::new();
    let mut cleanup = Vec::new();

    let mut result = async {
        let config = stripe_config(env)?;
        let stripe = config.test_mode()?;
        let mut billed = Vec::new();
        for workspace in workspaces {
            let mut token = Value::Null;
            if db::account(database, workspace).await?.is_some() {
                let lease = db::Lease::acquire(database, workspace).await?;
                token = lease.token().into();
                leases.push(lease);
                let row = db::one(
                    database,
                    &format!(
                        "SELECT * FROM billing_accounts WHERE workspace_id = ?1 AND {ONLY_JOURNEY}
                         AND lease_token = ?3 AND lease_until > ?4"
                    ),
                    vec![
                        workspace.into(),
                        (&pattern).into(),
                        token.clone(),
                        super::now().into(),
                    ],
                )
                .await?
                .ok_or(Fault::Conflict)?;
                billed.push((workspace, row));
                cleanup.extend(deletes().map(|sql| Stmt::new(sql, vec![workspace.into()])));
            } else {
                db::one(
                    database,
                    &format!("SELECT 1 AS ok FROM api_workspaces WHERE id = ?1 AND {ONLY_JOURNEY}"),
                    vec![workspace.into(), (&pattern).into()],
                )
                .await?
                .ok_or(Fault::Conflict)?;
            }
            guards.push((workspace, token));
            close.push(Stmt::new(
                "UPDATE api_workspaces SET state = 'closed' WHERE id = ?1",
                vec![workspace.into()],
            ));
        }

        let mut ended = 0;
        for (workspace, row) in billed {
            ended += clear_stripe(&stripe, workspace, &row).await?;
        }

        let now = super::now();
        let statements: Vec<_> = guards
            .into_iter()
            .map(|(workspace, token)| {
                Stmt::new(
                    GUARD,
                    vec![workspace.into(), (&pattern).into(), token, now.into()],
                )
            })
            .chain(close)
            .chain(cleanup)
            .collect();
        let results = match database.batch(&statements).await {
            Err(DbError::Constraint(message)) if message.contains("id GLOB 'aud_?*'") => {
                return Err(Fault::Conflict);
            }
            other => other?,
        };
        let deleted: u64 = results
            .iter()
            .skip(2 * workspaces.len())
            .map(|done| done.changes)
            .sum();
        Ok(json!({ "subscriptions_ended": ended, "billing_rows_deleted": deleted }))
    }
    .await;

    if result.is_err() {
        for lease in leases {
            result = lease.finish(result).await;
        }
    }
    result
}

#[cfg(test)]
mod tests {
    #[test]
    fn statements_end_at_a_semicolon_line_end_and_lose_comment_lines() {
        let sql = "-- note\nDELETE FROM a\nWHERE x = ?1;\n-- note\nDELETE FROM b\nWHERE x = ?1;\n";
        assert_eq!(
            super::statements(sql).collect::<Vec<_>>(),
            ["DELETE FROM a\nWHERE x = ?1", "DELETE FROM b\nWHERE x = ?1"]
        );
    }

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
