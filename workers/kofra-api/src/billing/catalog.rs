//! Catalog entries are supplied separately from the approved legal terms.
//! A Checkout attempt keeps an immutable quote for reconciliation and renewals.
use std::collections::BTreeSet;

use kofra_store::Row;
use serde::{Deserialize, Serialize};

use super::{BillingResult, Fault, policy::Policy, stripe};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Product {
    id: String,
    label: String,
    monthly_cents: u64,
    capacity_tb: Option<u64>,
    minimum_monthly_cents: Option<u64>,
    founders_cap: Option<u32>,
    terms: Vec<Term>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Term {
    months: u8,
    #[serde(default)]
    discount_bps: u16,
    first_term: Option<FirstDiscount>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FirstDiscount {
    discount_bps: u16,
    coupon_id: String,
}

#[derive(Clone, Deserialize, Serialize)]
pub(super) struct Plan {
    pub id: String,
    pub label: String,
    pub setting: String,
    product: String,
    months: u8,
    pub capacity_tb: Option<u64>,
    pub cents: u64,
    pub minimum_monthly_cents: Option<u64>,
    pub first_term: Option<FirstTerm>,
    pub founders_cap: Option<u32>,
}

#[derive(Clone, Deserialize, Serialize)]
pub(super) struct FirstTerm {
    pub cents: u64,
    pub coupon_id: String,
}

fn discounted(cents: u64, bps: u16) -> u64 {
    (cents * u64::from(10_000 - bps) + 5000) / 10_000
}

impl Product {
    pub fn validate_all(products: &[Self]) -> bool {
        let mut ids = BTreeSet::new();
        !products.is_empty()
            && products.iter().all(|product| {
                let mut terms = BTreeSet::new();
                let metered = product.capacity_tb.is_none();
                stripe::object_id(&product.id, "")
                    && product.id.len() <= 24
                    && product.id.bytes().all(|byte| {
                        byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_'
                    })
                    && ids.insert(&product.id)
                    && !product.label.trim().is_empty()
                    && product.label.len() <= 100
                    && (1..=100_000_000).contains(&product.monthly_cents)
                    && !product.terms.is_empty()
                    && product
                        .capacity_tb
                        .is_none_or(|tb| (1..=10_000).contains(&tb))
                    && product
                        .founders_cap
                        .is_none_or(|cap| !metered && (1..=10_000).contains(&cap))
                    && if metered {
                        product
                            .minimum_monthly_cents
                            .is_some_and(|cents| (1..=100_000_000).contains(&cents))
                            && product.terms.len() == 1
                            && product.terms[0].months == 1
                            && product.terms[0].discount_bps == 0
                            && product.terms[0].first_term.is_none()
                    } else {
                        product.minimum_monthly_cents.is_none()
                            && product.terms.iter().all(|term| {
                                matches!(term.months, 1 | 12 | 24 | 36)
                                    && terms.insert(term.months)
                                    && term.discount_bps < 10_000
                                    && discounted(
                                        product.monthly_cents * u64::from(term.months),
                                        term.discount_bps,
                                    ) > 0
                                    && term.first_term.as_ref().is_none_or(|first| {
                                        (1..10_000).contains(&first.discount_bps)
                                            && stripe::object_id(&first.coupon_id, "")
                                            && {
                                                let renewal = discounted(
                                                    product.monthly_cents * u64::from(term.months),
                                                    term.discount_bps,
                                                );
                                                let initial =
                                                    discounted(renewal, first.discount_bps);
                                                initial > 0 && initial < renewal
                                            }
                                    })
                            })
                    }
            })
    }

    fn quote(&self, term: &Term) -> Plan {
        let cents = discounted(
            self.monthly_cents * u64::from(term.months),
            term.discount_bps,
        );
        Plan {
            id: format!("{}-{}m", self.id, term.months),
            label: self.label.clone(),
            setting: format!(
                "STRIPE_PRICE_{}_{}M",
                self.id.to_ascii_uppercase(),
                term.months
            ),
            product: self.id.clone(),
            months: term.months,
            capacity_tb: self.capacity_tb,
            cents,
            minimum_monthly_cents: self.minimum_monthly_cents,
            first_term: term.first_term.as_ref().map(|first| FirstTerm {
                cents: discounted(cents, first.discount_bps),
                coupon_id: first.coupon_id.clone(),
            }),
            founders_cap: self.founders_cap,
        }
    }
}

impl Plan {
    pub fn choices(policy: &Policy) -> Vec<Self> {
        let mut choices = policy
            .plans
            .iter()
            .flat_map(|product| product.terms.iter().map(|term| product.quote(term)))
            .collect::<Vec<_>>();
        let preferred = 12 * policy.founding_default_years;
        choices.sort_by_key(|plan| {
            (
                plan.months != preferred,
                plan.capacity_tb.is_none(),
                plan.months,
            )
        });
        choices
    }

    pub fn find(policy: &Policy, key: &str) -> BillingResult<Self> {
        Self::choices(policy)
            .into_iter()
            .find(|plan| plan.id == key)
            .ok_or(Fault::Invalid)
    }

    pub fn from_row(row: &Row) -> BillingResult<Self> {
        serde_json::from_str(&row.text("plan_snapshot")?).map_err(|_| Fault::Unavailable)
    }

    pub fn snapshot(&self) -> BillingResult<String> {
        serde_json::to_string(self).map_err(|_| Fault::Unavailable)
    }

    pub fn interval(&self) -> &'static str {
        if self.months == 1 { "month" } else { "year" }
    }

    pub fn interval_count(&self) -> u8 {
        if self.months == 1 {
            1
        } else {
            self.months / 12
        }
    }

    pub fn meter_setting(&self) -> String {
        format!("STRIPE_METER_PLAN_{}", self.product.to_ascii_uppercase())
    }

    pub fn founder_group(&self) -> Option<&str> {
        self.founders_cap.map(|_| self.product.as_str())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn three_year_discount_compounds_and_renews_at_the_term_price() {
        let policy = super::super::tests::test_policy();
        let plan = Plan::find(&policy, "vault-36m").unwrap();
        assert_eq!(plan.interval_count(), 3);
        // Fixture: $10/month, 20% off the commitment, another 25% off the first term.
        assert_eq!(plan.cents, 28_800);
        assert_eq!(plan.first_term.as_ref().unwrap().cents, 21_600);
        let raw = plan.snapshot().unwrap();
        let stored: Plan = serde_json::from_str(&raw).unwrap();
        assert_eq!(stored.cents, 28_800);
    }
}
