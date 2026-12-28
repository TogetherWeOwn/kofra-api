use kofra_account::ports::Mail;
use kofra_store::Row;
use worker::Env;

use super::{BillingResult, Fault, db, ended, now};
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

#[derive(Debug, PartialEq, Eq)]
enum NoticeAction {
    Send(&'static str),
    Retire,
    Defer,
}

fn notice_action(
    kind: &str,
    account_subscription: Option<&str>,
    job_subscription: &str,
    status: &str,
    cancellation_scheduled_at: Option<u64>,
    due_at: i64,
    clock: i64,
) -> NoticeAction {
    if account_subscription != Some(job_subscription) || ended(status) {
        return NoticeAction::Retire;
    }
    match kind {
        "subscription_confirmation" if status == "active" => {
            NoticeAction::Send("Your Kofra subscription")
        }
        "renewal_reminder" if clock >= due_at + 86_400 => NoticeAction::Retire,
        "renewal_reminder" if status == "active" && cancellation_scheduled_at.is_none() => {
            NoticeAction::Send("Your Kofra subscription renews soon")
        }
        "payment_failed" if matches!(status, "past_due" | "unpaid") => {
            NoticeAction::Send("Kofra payment failed")
        }
        "payment_failed" if status == "active" => NoticeAction::Retire,
        _ => NoticeAction::Defer,
    }
}

async fn retire_notice(db: &D1Db, ids: Vec<kofra_store::Value>) -> BillingResult<()> {
    db::run(
        db,
        "UPDATE billing_lifecycle_jobs SET message = NULL
         WHERE workspace_id = ?1 AND subscription_id = ?2 AND kind = ?3 AND due_at = ?4
           AND notified_at IS NULL AND last_try_at = ?5",
        ids,
    )
    .await?;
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
        return retire_notice(db, ids).await;
    }
    let account = db::account(db, &workspace)
        .await?
        .ok_or(Fault::Unavailable)?;
    let status = account.text("status")?;
    let subject = match notice_action(
        &kind,
        account.opt_text("subscription_id")?.as_deref(),
        &subscription,
        &status,
        account.opt_u64("cancellation_scheduled_at")?,
        due_at,
        clock,
    ) {
        NoticeAction::Send(subject) => subject,
        NoticeAction::Retire => return retire_notice(db, ids).await,
        NoticeAction::Defer => return Ok(()),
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

    #[test]
    fn permanently_ineligible_notices_are_retired_from_the_queue() {
        use super::{NoticeAction, notice_action};
        assert_eq!(
            notice_action(
                "renewal_reminder",
                Some("sub_1"),
                "sub_1",
                "active",
                None,
                100,
                100 + 86_400
            ),
            NoticeAction::Retire
        );
        assert_eq!(
            notice_action(
                "renewal_reminder",
                Some("sub_1"),
                "sub_1",
                "active",
                None,
                100,
                100 + 86_399
            ),
            NoticeAction::Send("Your Kofra subscription renews soon")
        );
        assert_eq!(
            notice_action(
                "subscription_confirmation",
                Some("sub_2"),
                "sub_1",
                "active",
                None,
                100,
                110
            ),
            NoticeAction::Retire
        );
        for status in ["canceled", "incomplete_expired"] {
            assert_eq!(
                notice_action(
                    "subscription_confirmation",
                    Some("sub_1"),
                    "sub_1",
                    status,
                    None,
                    100,
                    110
                ),
                NoticeAction::Retire,
                "{status}"
            );
        }
        assert_eq!(
            notice_action(
                "subscription_confirmation",
                Some("sub_1"),
                "sub_1",
                "past_due",
                None,
                100,
                110
            ),
            NoticeAction::Defer
        );
    }

    #[test]
    fn reversible_cancellation_defers_renewal_reminder_until_expiry() {
        use super::{NoticeAction, notice_action};
        assert_eq!(
            notice_action(
                "renewal_reminder",
                Some("sub_1"),
                "sub_1",
                "active",
                Some(99),
                100,
                110
            ),
            NoticeAction::Defer
        );
        assert_eq!(
            notice_action(
                "renewal_reminder",
                Some("sub_1"),
                "sub_1",
                "active",
                Some(99),
                100,
                100 + 86_400
            ),
            NoticeAction::Retire
        );
        assert_eq!(
            notice_action(
                "renewal_reminder",
                Some("sub_1"),
                "sub_1",
                "active",
                None,
                100,
                100 + 86_399
            ),
            NoticeAction::Send("Your Kofra subscription renews soon")
        );
    }
}
