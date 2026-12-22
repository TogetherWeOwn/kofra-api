use std::rc::Rc;

use hmac::{Hmac, Mac};
use kofra_account::ports::{Mail, Mailer, Store as _};
use kofra_store::{Db, Stmt, account::SqlStore, params};
use sha2::Sha256;
use worker::{Context, Env, ScheduleContext};

use crate::config::{MailMode, MailSettings};
use crate::d1::D1Db;

pub fn address_tag(key: &[u8; 32], to: &str) -> String {
    let mut mac = <Hmac<Sha256> as Mac>::new_from_slice(key).expect("HMAC takes any key length");
    mac.update(to.trim().to_ascii_lowercase().as_bytes());
    mac.finalize()
        .into_bytes()
        .iter()
        .take(4)
        .map(|b| format!("{b:02x}"))
        .collect()
}

pub fn kind(mail: &Mail) -> &'static str {
    mail.subject
}

pub fn capture_body(mail: &Mail) -> String {
    serde_json::json!({
        "to": mail.to,
        "subject": mail.subject,
        "text": mail.text,
    })
    .to_string()
}

fn add_footer(mail: &mut Mail, footer: &str) {
    mail.text.push_str("\n\n");
    mail.text.push_str(footer);
    let escaped = footer
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;");
    let end = mail.html.rfind("</body>").unwrap_or(mail.html.len());
    mail.html.insert_str(end, &format!("<p>{escaped}</p>"));
}

pub enum WaitUntil {
    Fetch(Rc<Context>),
    Scheduled(Rc<ScheduleContext>),
}

impl WaitUntil {
    fn hand_off(&self, work: impl Future<Output = ()> + 'static) {
        match self {
            Self::Fetch(ctx) => ctx.wait_until(work),
            Self::Scheduled(ctx) => ctx.wait_until(work),
        }
    }
}

pub struct WorkerMailer {
    settings: MailSettings,
    tag_key: [u8; 32],
    env: Env,
    ctx: WaitUntil,
    db: Rc<D1Db>,
}

impl WorkerMailer {
    pub fn new(
        settings: MailSettings,
        tag_key: [u8; 32],
        env: Env,
        ctx: WaitUntil,
        db: Rc<D1Db>,
    ) -> Self {
        Self {
            settings,
            tag_key,
            env,
            ctx,
            db,
        }
    }

    fn hand_off(&self, mail: &Mail, notice: Option<&str>) {
        let mode = self.settings.mode_for(&mail.to).clone();
        let mail = mail.clone();
        let tag = address_tag(&self.tag_key, &mail.to);
        let settings = self.settings.clone();
        let env = self.env.clone();
        let db = Rc::clone(&self.db);
        let notice = notice.map(str::to_owned);
        let work = async move {
            let outcome = deliver(&mode, &settings, &env, &db, &mail).await;
            let label = match &mode {
                _ if kofra_account::email::is_fixture(&mail.to) => "suppressed",
                MailMode::Send => "send",
                MailMode::Log => "log",
                MailMode::Outbox => "outbox",
                MailMode::Capture(_) => "capture",
            };
            match outcome {
                Ok(()) => worker::console_log!("mail: {label} ok kind={:?} to={tag}", kind(&mail)),
                Err(class) => worker::console_error!(
                    "mail: {label} failed ({class}) kind={:?} to={tag}",
                    kind(&mail)
                ),
            }
            if outcome.is_ok()
                && let Some(event_id) = notice
                && SqlStore::new(db).finish_notice(&event_id).await.is_err()
            {
                worker::console_error!("mail: notice not cleared, it will be sent again");
            }
        };
        self.ctx.hand_off(work);
    }
}

impl Mailer for WorkerMailer {
    fn send(&self, mail: &Mail) {
        self.hand_off(mail, None);
    }

    fn send_notice(&self, mail: &Mail, event_id: &str) {
        self.hand_off(mail, Some(event_id));
    }
}

pub(crate) async fn send_billing(
    settings: &MailSettings,
    env: &Env,
    db: &D1Db,
    mail: &Mail,
) -> Result<(), &'static str> {
    deliver(settings.mode_for(&mail.to), settings, env, db, mail).await
}

async fn deliver(
    mode: &MailMode,
    settings: &MailSettings,
    env: &Env,
    db: &D1Db,
    mail: &Mail,
) -> Result<(), &'static str> {
    if kofra_account::email::is_fixture(&mail.to) {
        return Ok(());
    }
    let formatted = settings.operator_footer.as_deref().map(|footer| {
        let mut mail = mail.clone();
        add_footer(&mut mail, footer);
        mail
    });
    let mail = formatted.as_ref().unwrap_or(mail);
    match mode {
        MailMode::Log => Ok(()),
        MailMode::Send => {
            use worker::{EmailAddress, SendEmail, SendEmailBuilder};
            let binding: SendEmail = env.get_binding("EMAIL").map_err(|_| "no EMAIL binding")?;
            let from = EmailAddress::new(&settings.from_name, &settings.from);
            let msg =
                SendEmailBuilder::new_with_email_address_and_str(&from, &mail.to, mail.subject);
            msg.set_text(&mail.text);
            msg.set_html(&mail.html);
            if let Some(r) = &settings.reply_to {
                msg.set_reply_to(r);
            }
            binding
                .send_with_builder(&msg)
                .await
                .map(drop)
                .map_err(|_| "binding refused")
        }
        MailMode::Outbox => db
            .run(&Stmt::new(
                "INSERT INTO account_mail_outbox (to_addr, subject, text_body, created_at) \
                 VALUES (?1, ?2, ?3, ?4)",
                params![
                    mail.to.trim().to_ascii_lowercase(),
                    mail.subject,
                    &mail.text,
                    worker::Date::now().as_millis()
                ],
            ))
            .await
            .map(drop)
            .map_err(|_| "outbox write failed"),
        MailMode::Capture(url) => {
            let mut init = worker::RequestInit::new();
            init.with_method(worker::Method::Post);
            let headers = worker::Headers::new();
            headers
                .set("Content-Type", "application/json")
                .map_err(|_| "headers")?;
            init.with_headers(headers);
            init.with_body(Some(capture_body(mail).into()));
            let req = worker::Request::new_with_init(url, &init).map_err(|_| "request")?;
            let resp = worker::Fetch::Request(req)
                .send()
                .await
                .map_err(|_| "capture unreachable")?;
            if resp.status_code() / 100 == 2 {
                Ok(())
            } else {
                Err("capture refused")
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn logs_name_addresses_by_a_short_hash_only() {
        let k = [9; 32];
        let tag = address_tag(&k, "Owner@Example.com ");
        assert_eq!(tag, address_tag(&k, "owner@example.com"));
        assert_eq!(tag.len(), 8);
        assert!(!tag.contains('@'));
        assert_ne!(tag, address_tag(&k, "other@example.com"));
        assert_ne!(tag, address_tag(&[8; 32], "owner@example.com"));
    }

    #[test]
    fn the_capture_body_has_no_html() {
        let m = Mail {
            to: "a@example.com".into(),
            subject: "Confirm your email address",
            text: "link".into(),
            html: "<p>link</p>".into(),
        };
        let v: serde_json::Value = serde_json::from_str(&capture_body(&m)).unwrap();
        assert_eq!(v["to"], "a@example.com");
        assert!(v.get("html").is_none());
    }

    #[test]
    fn operator_footer_is_present_in_plain_text_and_escaped_in_html() {
        let mut mail = Mail {
            to: "a@example.com".into(),
            subject: "Confirm your email address",
            text: "link".into(),
            html: "<p>link</p>".into(),
        };
        add_footer(
            &mut mail,
            "Kofra is operated by Fiction & Co · help@example.com",
        );
        assert_eq!(
            mail.text,
            "link\n\nKofra is operated by Fiction & Co · help@example.com"
        );
        assert_eq!(
            mail.html,
            "<p>link</p><p>Kofra is operated by Fiction &amp; Co · help@example.com</p>"
        );
    }

    #[test]
    fn operator_footer_stays_inside_the_verification_email_body() {
        let mut mail = kofra_account::mail::verify(
            "a@example.com",
            "Fixture Member",
            "https://console.example.com/verify?token=sample",
        );
        add_footer(
            &mut mail,
            "Kofra is operated by Fiction & Co · help@example.com",
        );
        assert!(mail.html.ends_with(
            "<p>Kofra is operated by Fiction &amp; Co · help@example.com</p></body></html>"
        ));
    }
}
