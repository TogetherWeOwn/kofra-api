use worker::{AnalyticsEngineDataPointBuilder, Env};

pub const BINDING: &str = "FUNNEL";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    CheckoutStart,
    Paid,
    FirstPut,
}

impl Step {
    pub const fn name(self) -> &'static str {
        match self {
            Self::CheckoutStart => "checkout_start",
            Self::Paid => "paid",
            Self::FirstPut => "first_put",
        }
    }
}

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

pub fn count(env: &Env, step: Step, plan: Option<&str>) {
    if !crate::billing::self_serve(env) {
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
