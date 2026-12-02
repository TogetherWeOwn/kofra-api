//! Self-serve funnel counts: one Analytics Engine data point per step in the
//! `FUNNEL` dataset (`kofra_funnel_<target>`). The marketing site counts the
//! first step (`pricing_view`); this Worker counts the rest.
//!
//! A point holds the step name, and the catalogue's plan ID where one
//! applies, and nothing else: no workspace, user, address, IP, session or
//! amount. The dataset holds no personal data, so a daily count is all it
//! can answer. Without the binding a count is a no-op, and a failed write is
//! dropped: a count is never worth failing the request it describes. Nothing
//! is counted while `SELF_SERVE_ENABLED` is off.

use worker::{AnalyticsEngineDataPointBuilder, Env};

/// The binding of the funnel dataset.
pub const BINDING: &str = "FUNNEL";

/// A funnel step counted here.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    /// A new Stripe Checkout session was created for a plan.
    CheckoutStart,
    /// A checkout's subscription was paid and activated, once per checkout.
    Paid,
    /// A paid workspace's first object was found stored, once per workspace.
    FirstPut,
}

impl Step {
    /// The name the dataset stores (`blob1` and the index).
    pub const fn name(self) -> &'static str {
        match self {
            Self::CheckoutStart => "checkout_start",
            Self::Paid => "paid",
            Self::FirstPut => "first_put",
        }
    }
}

/// The plan ID a point may carry: a catalogue ID's shape, otherwise none.
fn plan_blob(plan: Option<&str>) -> &str {
    match plan {
        Some(id)
            if (1..=40).contains(&id.len())
                && id.bytes().all(|b| {
                    b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_'
                }) =>
        {
            id
        }
        _ => "",
    }
}

/// Counts one `step` (for `plan`, when it has one).
pub fn count(env: &Env, step: Step, plan: Option<&str>) {
    // Counted only while the self-serve path is on.
    if crate::billing_variable(env, "SELF_SERVE_ENABLED").as_deref() != Some("true") {
        return;
    }
    let Ok(dataset) = env.analytics_engine(BINDING) else {
        return;
    };
    let point = AnalyticsEngineDataPointBuilder::new()
        .indexes([step.name()])
        .add_blob(step.name())
        .add_blob(plan_blob(plan))
        .add_double(1)
        .build();
    if dataset.write_data_point(&point).is_err() {
        worker::console_error!("funnel: count dropped");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn steps_have_fixed_names() {
        assert_eq!(Step::CheckoutStart.name(), "checkout_start");
        assert_eq!(Step::Paid.name(), "paid");
        assert_eq!(Step::FirstPut.name(), "first_put");
    }

    #[test]
    fn only_a_catalogue_shaped_plan_id_is_stored() {
        assert_eq!(plan_blob(Some("storage")), "storage");
        assert_eq!(plan_blob(Some("vault_36m-x")), "vault_36m-x");
        assert_eq!(plan_blob(None), "");
        assert_eq!(plan_blob(Some("")), "");
        assert_eq!(plan_blob(Some("Has Upper")), "");
        assert_eq!(plan_blob(Some("a@example.com")), "");
        assert_eq!(plan_blob(Some(&"x".repeat(41))), "");
    }
}
