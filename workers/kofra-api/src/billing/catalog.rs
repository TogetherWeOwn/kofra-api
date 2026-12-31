use std::collections::BTreeSet;

use kofra_store::Row;
use serde::{Deserialize, Serialize};

use super::{BillingResult, Fault, margin::UnitCosts, policy::Policy, stripe};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Product {
    id: String,
    label: String,
    monthly_cents: u64,
    #[serde(
        default,
        deserialize_with = "kofra_api_types::bounded::deserialize_present"
    )]
    capacity_tb: Option<u64>,
    #[serde(
        default,
        deserialize_with = "kofra_api_types::bounded::deserialize_present"
    )]
    minimum_monthly_cents: Option<u64>,
    #[serde(
        rename = "FOUNDERS_LIMIT",
        default,
        deserialize_with = "kofra_api_types::bounded::deserialize_present"
    )]
    founders_cap: Option<u32>,
    #[serde(
        rename = "FOUNDERS_DISCOUNT_PCT",
        default,
        deserialize_with = "kofra_api_types::bounded::deserialize_present"
    )]
    founders_discount_pct: Option<f64>,
    terms: Vec<Term>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Term {
    months: u8,
    #[serde(default, rename = "TERM_DISCOUNT_PCT")]
    discount_pct: f64,
    #[serde(
        default,
        deserialize_with = "kofra_api_types::bounded::deserialize_present"
    )]
    first_term: Option<FirstDiscount>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FirstDiscount {
    #[serde(rename = "FIRST_TERM_DISCOUNT_PCT")]
    discount_pct: f64,
    coupon_id: String,
}

// The persisted snapshot includes these nullable fields even when their values are None.
#[derive(Clone, Deserialize, Serialize)]
pub(super) struct Plan {
    pub id: String,
    pub label: String,
    pub setting: String,
    product: String,
    months: u8,
    #[serde(deserialize_with = "Option::deserialize")]
    pub capacity_tb: Option<u64>,
    pub cents: u64,
    #[serde(deserialize_with = "Option::deserialize")]
    pub minimum_monthly_cents: Option<u64>,
    #[serde(deserialize_with = "Option::deserialize")]
    pub first_term: Option<FirstTerm>,
    #[serde(deserialize_with = "Option::deserialize")]
    pub founders_cap: Option<u32>,
}

#[derive(Clone, Deserialize, Serialize)]
pub(super) struct FirstTerm {
    pub cents: u64,
    pub coupon_id: String,
}

pub(super) fn discounted(cents: u64, bps: u16) -> u64 {
    (cents * u64::from(10_000 - bps) + 5000) / 10_000
}

pub(super) fn basis_points(percent: f64) -> Option<u16> {
    let exact = percent * 100.0;
    let rounded = exact.round();
    if (0.0..100.0).contains(&percent) && rounded < 10_000.0 && (rounded - exact).abs() <= 1e-8 {
        Some(rounded as u16)
    } else {
        None
    }
}

impl Product {
    pub fn validate_all(products: &[Self]) -> bool {
        let mut ids = BTreeSet::new();
        !products.is_empty()
            && products
                .iter()
                .all(|product| ids.insert(&product.id) && product.valid())
    }

    fn valid(&self) -> bool {
        if !stripe::object_id(&self.id, "")
            || self.id.len() > 24
            || !self
                .id
                .bytes()
                .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_')
            || self.label.trim().is_empty()
            || self.label.len() > 100
            || !(1..=100_000_000).contains(&self.monthly_cents)
            || self.terms.is_empty()
        {
            return false;
        }

        let Some(tb) = self.capacity_tb else {
            return self
                .minimum_monthly_cents
                .is_some_and(|cents| (1..=100_000_000).contains(&cents))
                && self.founders_cap.is_none()
                && self.founders_discount_pct.is_none()
                && self.terms.len() == 1
                && self.terms[0].months == 1
                && self.terms[0].discount_pct == 0.0
                && self.terms[0].first_term.is_none();
        };
        if !(1..=(1 << 53) - 1).contains(&tb)
            || self.minimum_monthly_cents.is_some()
            || (self.founders_cap.is_none() && self.founders_discount_pct.is_some())
            || self.founders_cap == Some(0)
            || self
                .founders_discount_pct
                .is_some_and(|pct| basis_points(pct).is_none_or(|bps| bps == 0))
        {
            return false;
        }

        let mut ordered = self.terms.iter().collect::<Vec<_>>();
        ordered.sort_by_key(|term| term.months);
        ordered.windows(2).all(|pair| {
            pair[1].months > pair[0].months && pair[1].discount_pct > pair[0].discount_pct
        }) && ordered.into_iter().all(|term| self.valid_term(term))
    }

    fn valid_term(&self, term: &Term) -> bool {
        if !matches!(term.months, 12 | 24 | 36)
            || basis_points(term.discount_pct).is_none()
            || term.first_term.as_ref().is_some_and(|first| {
                basis_points(first.discount_pct).is_none_or(|bps| bps == 0)
                    || !stripe::object_id(&first.coupon_id, "")
            })
        {
            return false;
        }
        let list = discounted(
            self.monthly_cents * u64::from(term.months),
            basis_points(term.discount_pct).unwrap_or_default(),
        );
        let plan = self.quote(term);
        plan.cents > 0
            && (self.founders_discount_pct.is_none() || plan.cents < list)
            && plan
                .first_term
                .is_none_or(|first| first.cents > 0 && first.cents < plan.cents)
    }

    pub fn meets_margin(&self, costs: &UnitCosts, download_multiple: u64) -> bool {
        let unit = costs.running_per_tb(download_multiple);
        let ingest = costs.cost_ingest_per_tb_usd;
        if let Some(tb) = self.capacity_tb {
            let size = tb as f64;
            let monthly = size * unit;
            self.terms.iter().all(|term| {
                let plan = self.quote(term);
                let recurring = monthly * f64::from(term.months);
                let first = plan
                    .first_term
                    .as_ref()
                    .map_or(plan.cents, |first| first.cents);
                costs.meets(plan.cents, recurring, true)
                    && costs.meets(first, recurring + size * ingest, true)
            })
        } else {
            let minimum = self.minimum_monthly_cents.unwrap_or_default();
            let crossover = minimum as f64 / self.monthly_cents as f64;
            costs.meets(minimum, crossover * unit + crossover * ingest, true)
                && costs.meets(self.monthly_cents, unit + ingest, false)
        }
    }

    fn quote(&self, term: &Term) -> Plan {
        let term_price = discounted(
            self.monthly_cents * u64::from(term.months),
            basis_points(term.discount_pct).unwrap_or_default(),
        );
        let cents = discounted(
            term_price,
            self.founders_discount_pct
                .and_then(basis_points)
                .unwrap_or_default(),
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
                cents: discounted(cents, basis_points(first.discount_pct).unwrap_or_default()),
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
        let plan: Self =
            serde_json::from_str(&row.text("plan_snapshot")?).map_err(|_| Fault::Unavailable)?;
        let valid_kind = match (plan.capacity_tb, plan.minimum_monthly_cents) {
            (Some(tb), None) => tb > 0 && matches!(plan.months, 12 | 24 | 36),
            (None, Some(min)) => min > 0 && plan.months == 1,
            _ => false,
        };
        if plan.cents == 0 || !valid_kind {
            return Err(Fault::Unavailable);
        }
        Ok(plan)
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
    fn founders_cap_can_use_a_fixed_rate_without_a_discount() {
        let product: Product = serde_json::from_value(serde_json::json!({
            "id": "founders",
            "label": "Test Founders block",
            "monthly_cents": 5700,
            "capacity_tb": 10,
            "FOUNDERS_LIMIT": 4,
            "terms": [{"months": 12}]
        }))
        .unwrap();
        assert!(product.valid());
        let plan = product.quote(&product.terms[0]);
        assert_eq!(plan.cents, 68_400);
        assert_eq!(plan.founder_group(), Some("founders"));
        assert_eq!(plan.founders_cap, Some(4));
    }

    #[test]
    fn policy_fields_accept_omission_but_refuse_null_and_duplicates() {
        let metered = r#"{"id":"metered","label":"Metered","monthly_cents":500,
            "minimum_monthly_cents":1000,"terms":[{"months":1}]}"#;
        let annual = r#"{"id":"vault","label":"Vault","monthly_cents":5000,
            "capacity_tb":1,"terms":[{"months":12}]}"#;
        for valid in [metered, annual] {
            assert!(serde_json::from_str::<Product>(valid).unwrap().valid());
        }
        for (field, base) in [
            ("capacity_tb", metered),
            ("minimum_monthly_cents", annual),
            ("FOUNDERS_LIMIT", annual),
            ("FOUNDERS_DISCOUNT_PCT", annual),
        ] {
            let null = format!(r#"{{"{field}":null,{}"#, &base[1..]);
            assert!(serde_json::from_str::<Product>(&null).is_err(), "{field}");
            let repeat = format!(r#"{{"{field}":1,"{field}":2,{}"#, &base[1..]);
            assert!(serde_json::from_str::<Product>(&repeat).is_err(), "{field}");
        }
        for extra in [
            r#","first_term":null"#,
            r#","first_term":null,"first_term":null"#,
        ] {
            let invalid = annual.replace(r#""months":12"#, &format!(r#""months":12{extra}"#));
            assert!(serde_json::from_str::<Product>(&invalid).is_err());
        }
    }

    #[test]
    fn stored_snapshots_require_nullable_fields_emitted_by_the_writer() {
        let policy = super::super::tests::test_policy();
        let snapshot = Plan::find(&policy, "vault-36m")
            .unwrap()
            .snapshot()
            .unwrap();
        let read = |raw: &str| Plan::from_row(&Row(vec![("plan_snapshot".into(), raw.into())]));
        assert!(read(&snapshot).is_ok());
        let value: serde_json::Value = serde_json::from_str(&snapshot).unwrap();
        assert_eq!(value["minimum_monthly_cents"], serde_json::Value::Null);
        for field in [
            "capacity_tb",
            "minimum_monthly_cents",
            "first_term",
            "founders_cap",
        ] {
            let mut missing = value.clone();
            assert!(missing.as_object_mut().unwrap().remove(field).is_some());
            assert!(read(&missing.to_string()).is_err(), "omitted {field}");
            let repeat = format!(r#"{{"{field}":null,{}"#, &snapshot[1..]);
            assert!(read(&repeat).is_err(), "repeated {field}");
        }
    }

    #[test]
    fn three_year_discount_compounds_and_renews_at_the_term_price() {
        let policy = super::super::tests::test_policy();
        let plan = Plan::find(&policy, "vault-36m").unwrap();
        assert_eq!(plan.interval_count(), 3);
        assert_eq!(plan.cents, 25_920);
        assert_eq!(plan.first_term.as_ref().unwrap().cents, 19_440);
        let raw = plan.snapshot().unwrap();
        let stored: Plan = serde_json::from_str(&raw).unwrap();
        assert_eq!(stored.cents, 25_920);
    }
}
