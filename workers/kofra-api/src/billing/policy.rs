use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use worker::Env;

use super::{BillingResult, Fault, secret, variable};

#[derive(Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub(super) struct Policy {
    pub price_storage_per_tb: f64,
    pub price_team_per_tb: f64,
    pub price_extra_per_gb: f64,
    pub download_multiple: u64,
    pub minimum_monthly: f64,
    pub founding_offers: Vec<Offer>,
    pub founding_block_limit: i64,
    pub founding_default_years: u8,
    pub refund_window_days: i64,
    pub renewal_reminder_days: i64,
    pub annual_auto_renew: bool,
    pub dunning_retry_days: i64,
    pub read_only_before_end_days: i64,
    pub data_retention_after_end_days: i64,
    pub price_change_notice_days: i64,
    pub deletion_warning_days: Vec<i64>,
    pub tax_inclusive_display_regions: Vec<String>,
    pub billing_data_delete_enabled: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Offer {
    pub capacity_tb: u64,
    pub term_years: u8,
    pub amount_usd: f64,
    pub first_term: Option<FirstTerm>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct FirstTerm {
    pub amount_usd: f64,
    pub coupon_id: String,
}

impl Policy {
    pub fn read(env: &Env) -> BillingResult<Self> {
        let source = variable(env, "KOFRA_BILLING_POLICY")
            .ok_or(Fault::BadConfig("KOFRA_BILLING_POLICY"))?;
        let mut policy: Self =
            serde_json::from_str(&source).map_err(|_| Fault::BadConfig("KOFRA_BILLING_POLICY"))?;
        let positive_days = [
            policy.refund_window_days,
            policy.dunning_retry_days,
            policy.read_only_before_end_days,
            policy.data_retention_after_end_days,
            policy.renewal_reminder_days,
        ]
        .into_iter()
        .all(|days| (1..=3660).contains(&days));
        if !(1..=3).contains(&policy.founding_default_years)
            || !positive_days
            || !(7..=30).contains(&policy.price_change_notice_days)
            || !(1..=3660).contains(&policy.founding_block_limit)
            || !(1..=100).contains(&policy.download_multiple)
            || [
                policy.price_storage_per_tb,
                policy.price_team_per_tb,
                policy.price_extra_per_gb,
                policy.minimum_monthly,
            ]
            .into_iter()
            .any(|price| !(0.0 < price && price <= 1_000_000.0))
            || policy.founding_offers.iter().any(|offer| {
                !(1..=10_000).contains(&offer.capacity_tb)
                    || !(1..=3).contains(&offer.term_years)
                    || !(0.0 < offer.amount_usd && offer.amount_usd <= 1_000_000.0)
                    || offer.first_term.as_ref().is_some_and(|first| {
                        !(0.0 < first.amount_usd && first.amount_usd < offer.amount_usd)
                            || !super::stripe::object_id(&first.coupon_id, "")
                    })
            })
            || policy.deletion_warning_days.is_empty()
            || policy
                .deletion_warning_days
                .iter()
                .any(|&days| !(1..policy.data_retention_after_end_days).contains(&days))
        {
            return Err(Fault::BadConfig("KOFRA_BILLING_POLICY"));
        }
        match variable(env, "BILLING_DATA_DELETE_ENABLED").as_deref() {
            Some("true") => policy.billing_data_delete_enabled = true,
            Some("false") => policy.billing_data_delete_enabled = false,
            None => {}
            _ => return Err(Fault::BadConfig("BILLING_DATA_DELETE_ENABLED")),
        }
        Ok(policy)
    }
}

#[derive(Deserialize, Serialize)]
struct Clause {
    title: String,
    text: String,
}

#[derive(Deserialize, Serialize)]
pub(super) struct Terms {
    seller_legal_name: String,
    seller_address: String,
    support_email: String,
    clauses: Vec<Clause>,
    pub revision: String,
}

fn nonempty(env: &Env, name: &'static str, max: usize) -> BillingResult<String> {
    secret(env, name)
        .ok()
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty() && value.len() <= max)
        .filter(|value| {
            !value
                .chars()
                .any(|c| c.is_control() && (name != "SELLER_ADDRESS" || c != '\n'))
        })
        .ok_or(Fault::BadConfig(name))
}

impl Terms {
    pub fn plain_text(&self) -> String {
        use std::fmt::Write;
        let mut text = format!(
            "{}\n{}\n{}\n\n",
            self.seller_legal_name, self.seller_address, self.support_email
        );
        for (index, clause) in self.clauses.iter().enumerate() {
            let _ = writeln!(text, "{}. {} {}\n", index + 1, clause.title, clause.text);
        }
        text
    }

    pub fn read(env: &Env) -> BillingResult<Self> {
        let seller_legal_name = nonempty(env, "SELLER_LEGAL_NAME", 200)?;
        let seller_address = nonempty(env, "SELLER_ADDRESS", 500)?;
        let support_email = nonempty(env, "SUPPORT_EMAIL", 254)?;
        if !support_email.split_once('@').is_some_and(|(user, domain)| {
            !user.is_empty()
                && domain.contains('.')
                && support_email
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-' | '+' | '@'))
                && !domain.contains('@')
        }) {
            return Err(Fault::BadConfig("SUPPORT_EMAIL"));
        }
        let backup = nonempty(env, "BACKUP_PURGE_DAYS", 4)?;
        let backup = backup
            .parse::<u16>()
            .ok()
            .filter(|days| (1..=9999).contains(days))
            .ok_or(Fault::BadConfig("BACKUP_PURGE_DAYS"))?;
        let source = variable(env, "KOFRA_BILLING_TERMS")
            .filter(|value| value.len() < 5120)
            .ok_or(Fault::BadConfig("KOFRA_BILLING_TERMS"))?;
        let mut clauses: Vec<Clause> =
            serde_json::from_str(&source).map_err(|_| Fault::BadConfig("KOFRA_BILLING_TERMS"))?;
        let token = "{BACKUP_PURGE_DAYS}";
        if clauses.is_empty()
            || clauses
                .iter()
                .any(|clause| clause.title.trim().is_empty() || clause.text.trim().is_empty())
            || clauses
                .iter()
                .filter(|clause| clause.text.contains(token))
                .count()
                != 1
        {
            return Err(Fault::BadConfig("KOFRA_BILLING_TERMS"));
        }
        for clause in &mut clauses {
            clause.text = clause.text.replace(token, &backup.to_string());
        }
        let policy = variable(env, "KOFRA_BILLING_POLICY")
            .ok_or(Fault::BadConfig("KOFRA_BILLING_POLICY"))?;
        let version = serde_json::to_vec(&(
            &seller_legal_name,
            &seller_address,
            &support_email,
            backup,
            &source,
            policy,
        ))
        .map_err(|_| Fault::Unavailable)?;
        let revision = format!("{:x}", Sha256::digest(version));
        Ok(Self {
            seller_legal_name,
            seller_address,
            support_email,
            clauses,
            revision,
        })
    }
}
