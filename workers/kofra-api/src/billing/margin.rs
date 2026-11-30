use serde::Deserialize;

use super::catalog::Product;

/// Costs use USD. PAYG covers one ingest at the modeled monthly volume.
/// A prepaid first term includes one initial ingest. Renewals include running costs.
#[derive(Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub(super) struct UnitCosts {
    pub margin_floor_pct: f64,
    pub cost_fixed_monthly_usd: f64,
    pub cost_var_per_tb_month_usd: f64,
    pub cost_ingest_per_tb_usd: f64,
    pub cost_download_per_gb_usd: f64,
}

impl UnitCosts {
    pub fn permits(&self, products: &[Product], download_multiple: u64, overage_usd: f64) -> bool {
        (50.0..100.0).contains(&self.margin_floor_pct)
            && [
                self.cost_fixed_monthly_usd,
                self.cost_var_per_tb_month_usd,
                self.cost_ingest_per_tb_usd,
                self.cost_download_per_gb_usd,
            ]
            .into_iter()
            .all(|value| (0.0..=1_000_000_000.0).contains(&value))
            && self.cost_download_per_gb_usd * 100.0
                <= overage_usd * (100.0 - self.margin_floor_pct)
            && products
                .iter()
                .all(|product| product.meets_margin(self, download_multiple))
    }

    pub fn running_per_tb(&self, download_multiple: u64) -> f64 {
        self.cost_var_per_tb_month_usd
            + 1000.0 * download_multiple as f64 * self.cost_download_per_gb_usd
    }

    pub fn meets(&self, price_cents: u64, cost_usd: f64) -> bool {
        cost_usd * 10_000.0 <= price_cents as f64 * (100.0 - self.margin_floor_pct)
    }
}

#[cfg(test)]
mod tests {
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
        policy.costs.cost_fixed_monthly_usd = 0.20;
        assert!(policy.costs.permits(
            &policy.plans,
            policy.download_multiple,
            policy.price_extra_per_gb
        ));
        // $3.00/month applies to all 36 months. It exceeds half of the first
        // Founders payment, but the same cost fits half of the renewal price.
        policy.costs.cost_fixed_monthly_usd = 3.00;
        let vault = &policy.plans[1..];
        assert!(
            !policy
                .costs
                .permits(vault, policy.download_multiple, policy.price_extra_per_gb)
        );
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
