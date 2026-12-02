use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use worker::Env;

use super::{BillingResult, Fault, catalog::Product, margin::UnitCosts, secret, variable};

#[derive(Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub(super) struct Policy {
    pub price_extra_per_gb: f64,
    pub plans: Vec<Product>,
    #[serde(flatten)]
    pub costs: UnitCosts,
    pub download_multiple: u64,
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
            || !(1..=100).contains(&policy.download_multiple)
            || !(0.0 < policy.price_extra_per_gb && policy.price_extra_per_gb <= 1_000_000.0)
            || !Product::validate_all(&policy.plans)
            || policy.deletion_warning_days.is_empty()
            || policy
                .deletion_warning_days
                .iter()
                .any(|&days| !(1..policy.data_retention_after_end_days).contains(&days))
        {
            return Err(Fault::BadConfig("KOFRA_BILLING_POLICY"));
        }
        if !policy.costs.permits(
            &policy.plans,
            policy.download_multiple,
            policy.price_extra_per_gb,
        ) {
            return Err(Fault::BadConfig("MARGIN_FLOOR_PCT or unit costs"));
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

fn valid_support_email(value: &str) -> bool {
    let Some((local, domain)) = value.split_once('@') else {
        return false;
    };
    let Some((_, top)) = domain.rsplit_once('.') else {
        return false;
    };
    local.len() <= 64
        && local.split('.').all(|part| {
            !part.is_empty()
                && part
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'+' | b'-'))
        })
        && (2..=63).contains(&top.len())
        && top.bytes().all(|byte| byte.is_ascii_alphabetic())
        && domain.split('.').all(|label| {
            label.len() <= 63
                && label
                    .as_bytes()
                    .first()
                    .is_some_and(u8::is_ascii_alphanumeric)
                && label
                    .as_bytes()
                    .last()
                    .is_some_and(u8::is_ascii_alphanumeric)
                && label
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
        })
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
        nonempty(env, "SELLER_JURISDICTION", 200)?;
        let support_email = nonempty(env, "SUPPORT_EMAIL", 254)?;
        if !valid_support_email(&support_email) {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seller_support_email_requires_valid_ascii_labels() {
        assert!(valid_support_email("ops+sales@example.com"));
        for invalid in [
            "ops..desk@example.com",
            concat!("ops", "@", "-example.com"),
            "ops@example..com",
            "ops@example",
        ] {
            assert!(!valid_support_email(invalid));
        }
    }
}
