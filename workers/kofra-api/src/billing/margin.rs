use serde::Deserialize;

use super::catalog::Product;

/// Costs use USD. PAYG covers one ingest at the modeled monthly volume.
/// A prepaid first term includes one initial ingest. Each payment incurs a Stripe fee.
#[derive(Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub(super) struct UnitCosts {
    pub margin_floor_pct: f64,
    pub cost_var_per_tb_month_usd: f64,
    pub cost_ingest_per_tb_usd: f64,
    pub cost_download_per_gb_usd: f64,
    pub cost_worker_get_per_gb_usd: f64,
    pub cost_stripe_fee_pct: f64,
    pub cost_stripe_fee_per_payment_usd: f64,
}

impl UnitCosts {
    pub fn permits(&self, products: &[Product], download_multiple: u64, overage_usd: f64) -> bool {
        (50.0..100.0).contains(&self.margin_floor_pct)
            && [
                self.cost_var_per_tb_month_usd,
                self.cost_ingest_per_tb_usd,
                self.cost_download_per_gb_usd,
                self.cost_worker_get_per_gb_usd,
                self.cost_stripe_fee_per_payment_usd,
            ]
            .into_iter()
            .all(|value| (0.0..=1_000_000_000.0).contains(&value))
            && (0.0..=100.0).contains(&self.cost_stripe_fee_pct)
            && self.download_per_gb() * 100.0 <= overage_usd * (100.0 - self.margin_floor_pct)
            && products
                .iter()
                .all(|product| product.meets_margin(self, download_multiple))
    }

    fn download_per_gb(&self) -> f64 {
        self.cost_download_per_gb_usd + self.cost_worker_get_per_gb_usd
    }

    pub fn running_per_tb(&self, download_multiple: u64) -> f64 {
        self.cost_var_per_tb_month_usd + 1000.0 * download_multiple as f64 * self.download_per_gb()
    }

    pub fn meets(&self, price_cents: u64, cost_usd: f64, per_payment_fee: bool) -> bool {
        let price = price_cents as f64;
        let fee = if per_payment_fee {
            self.cost_stripe_fee_per_payment_usd
        } else {
            0.0
        };
        let variable_cost = cost_usd + price * self.cost_stripe_fee_pct / 10_000.0 + fee;
        variable_cost * 10_000.0 <= price * (100.0 - self.margin_floor_pct)
    }
}

#[cfg(test)]
mod tests {
    use super::{super::catalog::Product, UnitCosts};

    /// Synthetic costs: running cost is $1 + 3 x 1000 x download per TB-month.
    fn costs(worker_get_per_gb: f64) -> UnitCosts {
        UnitCosts {
            margin_floor_pct: 50.0,
            cost_var_per_tb_month_usd: 1.0,
            cost_ingest_per_tb_usd: 1.0,
            cost_download_per_gb_usd: 0.0002,
            cost_worker_get_per_gb_usd: worker_get_per_gb,
            cost_stripe_fee_pct: 0.0,
            cost_stripe_fee_per_payment_usd: 0.0,
        }
    }

    /// A PAYG plan whose minimum equals 1 TB, and a 10 TB annual plan.
    fn plans(payg_cents: u64, ten_tb_cents: u64) -> Vec<Product> {
        serde_json::from_value(serde_json::json!([
            {"id":"storage","label":"Synthetic metered plan","monthly_cents":payg_cents,
             "minimum_monthly_cents":payg_cents,"terms":[{"months":1}]},
            {"id":"vault","label":"Synthetic 10 TB plan","monthly_cents":ten_tb_cents,
             "capacity_tb":10,"terms":[{"months":12}]}
        ]))
        .unwrap()
    }

    #[test]
    fn ignores_legacy_finance_fields_when_loading_policy_costs() {
        let parsed: UnitCosts = serde_json::from_value(serde_json::json!({
            "MARGIN_FLOOR_PCT":50, "COST_FIXED_MONTHLY_USD":500, "COST_PORTFOLIO_TB":0,
            "COST_VAR_PER_TB_MONTH_USD":1, "COST_INGEST_PER_TB_USD":1,
            "COST_DOWNLOAD_PER_GB_USD":0.0002, "COST_WORKER_GET_PER_GB_USD":0.0002,
            "COST_STRIPE_FEE_PCT":3, "COST_STRIPE_FEE_PER_PAYMENT_USD":0.3
        }))
        .unwrap();
        assert!(parsed.permits(&plans(1000, 7000), 3, 0.01));
    }

    #[test]
    fn plan_below_the_variable_floor_fails_without_any_fixed_cost() {
        // Running cost is $22 a month for 10 TB, over half of a $40 price.
        let below = costs(0.0002);
        assert!(!below.permits(&plans(1000, 4000)[1..], 3, 0.01));
        // PAYG pays $3.20 a TB for running cost and ingest, over half of $6.
        assert!(!below.permits(&plans(600, 7000)[..1], 3, 0.01));
        assert!(below.permits(&plans(1000, 7000), 3, 0.01));
    }

    #[test]
    fn overage_gate_keeps_its_floor_on_the_full_download_cost() {
        let plans = plans(1000, 7000);
        // R2 downloads cost $0.0002/GB, so a 50% floor needs at least $0.0004/GB.
        let without_worker = costs(0.0);
        assert!(without_worker.permits(&plans, 3, 0.00041));
        assert!(!without_worker.permits(&plans, 3, 0.00039));
        // The Worker GET cost raises the bound to $0.0008/GB.
        let with_worker = costs(0.0002);
        assert!(with_worker.permits(&plans, 3, 0.00081));
        assert!(!with_worker.permits(&plans, 3, 0.00079));
    }

    #[test]
    fn payg_crossover_at_the_exact_floor_matches_the_release_validator() {
        // Shared with test/pricing-calc.test.mjs: the crossover cost is exactly half of $1.
        let mut floor = costs(0.0);
        floor.cost_var_per_tb_month_usd = 2.25;
        floor.cost_ingest_per_tb_usd = 0.75;
        floor.cost_download_per_gb_usd = 0.0;
        let payg = |minimum: u64| -> Vec<Product> {
            serde_json::from_value(serde_json::json!([
                {"id":"storage","label":"Synthetic metered plan","monthly_cents":600,
                 "minimum_monthly_cents":minimum,"terms":[{"months":1}]}
            ]))
            .unwrap()
        };
        assert!(floor.permits(&payg(100), 3, 0.01));
        floor.cost_stripe_fee_pct = 0.01;
        assert!(!floor.permits(&payg(100), 3, 0.01));
    }

    #[test]
    fn parses_release_json_costs_exactly_at_the_overage_floor() {
        // The release validator accepts these rates: they meet a 50% floor on $0.0007/GB.
        let parsed: UnitCosts = serde_json::from_str(
            r#"{"MARGIN_FLOOR_PCT":50,"COST_STRIPE_FEE_PCT":5,"COST_STRIPE_FEE_PER_PAYMENT_USD":1,
                "COST_VAR_PER_TB_MONTH_USD":0,"COST_INGEST_PER_TB_USD":0,
                "COST_DOWNLOAD_PER_GB_USD":0.00012273670913144386,
                "COST_WORKER_GET_PER_GB_USD":0.00022726329086855614}"#,
        )
        .unwrap();
        assert_eq!(
            parsed.cost_worker_get_per_gb_usd,
            0.000_227_263_290_868_556_14
        );
        assert!(parsed.permits(&[], 3, 0.0007));
    }

    #[test]
    fn worker_get_cost_counts_toward_included_downloads() {
        // $36 a month for 10 TB with 30 TB of included downloads each month.
        let plans = plans(1000, 3600);
        assert_eq!(costs(0.0002).running_per_tb(3), 2.2);
        assert!(costs(0.0).permits(&plans[1..], 3, 0.01));
        assert!(!costs(0.0002).permits(&plans[1..], 3, 0.01));
    }

    #[test]
    fn rejects_underpriced_fixed_block_overage_even_when_the_block_meets_margin() {
        let policy = super::super::tests::test_policy();
        let vault = &policy.plans[1..];
        assert!(
            policy
                .costs
                .permits(vault, policy.download_multiple, policy.price_extra_per_gb)
        );
        let underpriced = policy.costs.cost_download_per_gb_usd * 1.5;
        assert!(
            !policy
                .costs
                .permits(vault, policy.download_multiple, underpriced)
        );
    }

    #[test]
    fn rejects_below_floor_first_term_founders_and_payg_quotes() {
        let mut policy = super::super::tests::test_policy();
        assert!(policy.costs.permits(
            &policy.plans,
            policy.download_multiple,
            policy.price_extra_per_gb
        ));
        // $0.12/TB-month applies to all 36 months. It exceeds half of the first
        // Founders payment, but the same cost fits half of the renewal price.
        policy.costs.cost_var_per_tb_month_usd = 0.12;
        let vault = &policy.plans[1..];
        assert!(
            !policy
                .costs
                .permits(vault, policy.download_multiple, policy.price_extra_per_gb)
        );
        policy.costs.cost_stripe_fee_per_payment_usd = 0.50;
        assert!(!policy.costs.permits(
            &policy.plans[..1],
            policy.download_multiple,
            policy.price_extra_per_gb
        ));
        policy.costs.margin_floor_pct = 49.0;
        assert!(!policy.costs.permits(
            &policy.plans,
            policy.download_multiple,
            policy.price_extra_per_gb
        ));
    }
}
