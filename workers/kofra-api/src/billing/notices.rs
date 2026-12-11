use kofra_account::ports::Mail;
use kofra_store::Row;
use worker::Env;

use super::{BillingResult, Fault, db, now};
use crate::{Settings, d1::D1Db};

pub(super) async fn deliver(db: &D1Db, env: &Env, settings: &Settings) -> BillingResult<()> {
    let clock = now();
    let rows = db::run(
        db,
        "SELECT workspace_id, subscription_id, kind, due_at, message
         FROM billing_lifecycle_jobs
         WHERE message IS NOT NULL AND notified_at IS NULL AND last_try_at <= ?1 AND due_at <= ?2
         ORDER BY last_try_at, due_at LIMIT 8",
        vec![(clock - 3600).into(), clock.into()],
    )
    .await?
    .rows;
    for row in rows {
        if deliver_one(db, env, settings, &row, clock).await.is_err() {
            worker::console_error!("cron: billing notice delivery failed");
        }
    }
    Ok(())
}

async fn deliver_one(
    db: &D1Db,
    env: &Env,
    settings: &Settings,
    job: &Row,
    clock: i64,
) -> BillingResult<()> {
    let workspace = job.text("workspace_id")?;
    let subscription = job.text("subscription_id")?;
    let kind = job.text("kind")?;
    let due_at = job.i64("due_at")?;
    let ids = vec![
        (&workspace).into(),
        (&subscription).into(),
        (&kind).into(),
        due_at.into(),
        clock.into(),
    ];
    let claim = db::run(
        db,
        "UPDATE billing_lifecycle_jobs SET last_try_at = ?5
         WHERE workspace_id = ?1 AND subscription_id = ?2 AND kind = ?3 AND due_at = ?4
           AND message IS NOT NULL AND notified_at IS NULL AND last_try_at <= ?5 - 3600",
        ids.clone(),
    )
    .await?;
    if claim.changes == 0 {
        return Ok(());
    }
    if kind == "payment_failed"
        && db::one(
            db,
            include_str!("payment-failure-notice-current.sql"),
            vec![(&workspace).into(), (&subscription).into(), due_at.into()],
        )
        .await?
        .is_none()
    {
        db::run(
            db,
            "UPDATE billing_lifecycle_jobs SET message = NULL
             WHERE workspace_id = ?1 AND subscription_id = ?2 AND kind = ?3 AND due_at = ?4
               AND notified_at IS NULL AND last_try_at = ?5",
            ids,
        )
        .await?;
        return Ok(());
    }
    let account = db::account(db, &workspace)
        .await?
        .ok_or(Fault::Unavailable)?;
    let status = account.text("status")?;
    if account.opt_text("subscription_id")?.as_deref() != Some(&subscription) {
        return Ok(());
    }
    let subject = match kind.as_str() {
        "subscription_confirmation" if status == "active" => "Your Kofra subscription",
        "renewal_reminder"
            if status == "active"
                && account.opt_u64("cancellation_scheduled_at")?.is_none()
                && clock < due_at + 86_400 =>
        {
            "Your Kofra subscription renews soon"
        }
        "payment_failed" if matches!(status.as_str(), "past_due" | "unpaid") => {
            "Kofra payment failed"
        }
        _ => return Ok(()),
    };
    let owner = db::one(
        db,
        "SELECT u.email FROM api_members AS m JOIN account_users AS u ON u.id = m.user_id
         WHERE m.workspace_id = ?1 AND m.status = 'active' AND m.role = 'owner'
           AND u.email_verified_at IS NOT NULL
         ORDER BY m.created_at, m.user_id LIMIT 1",
        vec![(&workspace).into()],
    )
    .await?
    .ok_or(Fault::Unavailable)?;
    let text = job.text("message")?;
    let mail = Mail {
        to: owner.text("email")?,
        subject,
        html: html_body(&text),
        text,
    };
    crate::mail::send_billing(&settings.mail, env, db, &mail)
        .await
        .map_err(|_| Fault::Unavailable)?;
    db::run(
        db,
        "UPDATE billing_lifecycle_jobs SET notified_at = ?5
         WHERE workspace_id = ?1 AND subscription_id = ?2 AND kind = ?3 AND due_at = ?4
           AND notified_at IS NULL AND last_try_at = ?5",
        ids,
    )
    .await?;
    Ok(())
}

fn html_body(text: &str) -> String {
    format!(
        "<pre>{}</pre>",
        text.replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;")
    )
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_html_mail_escapes_the_templates_legal_details() {
        assert_eq!(
            super::html_body("Seller <Fixture> & Sons"),
            "<pre>Seller &lt;Fixture&gt; &amp; Sons</pre>"
        );
        assert_eq!(super::html_body("&lt;"), "<pre>&amp;lt;</pre>");
    }
}
