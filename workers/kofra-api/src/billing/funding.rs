use kofra_store::Row;
use serde::Deserialize;

use super::{BillingResult, Plan, policy::Policy};

pub(super) fn licensed_receipt(
    invoice: Option<&Invoice>,
    base_price: &str,
    period_start: i64,
    period_end: i64,
) -> bool {
    invoice.is_some_and(|invoice| {
        if invoice.status != "paid"
            || invoice.amount_paid <= 0
            || invoice.collection_method != "charge_automatically"
        {
            return false;
        }
        invoice.has_collected_payment()
            && !invoice.lines.has_more
            && invoice.lines.data.iter().any(|line| {
                line.pricing
                    .as_ref()
                    .is_some_and(|pricing| pricing.price_details.price == base_price)
                    && line.period.start == period_start
                    && line.period.end == period_end
                    && line.amount > 0
            })
    })
}

#[derive(Deserialize)]
pub(super) struct Invoice {
    pub id: String,
    pub status: String,
    pub amount_paid: i64,
    collection_method: String,
    lines: Lines,
    #[serde(
        default,
        deserialize_with = "kofra_api_types::bounded::deserialize_present"
    )]
    payments: Option<Payments>,
    #[serde(deserialize_with = "Option::deserialize")]
    total_taxes: Option<Vec<Tax>>,
}

impl Invoice {
    pub fn has_collected_payment(&self) -> bool {
        self.status == "paid" && self.amount_paid > 0 && self.cash_excluding_tax().is_some()
    }

    fn cash_excluding_tax(&self) -> Option<u64> {
        let payments = self
            .payments
            .as_ref()
            .filter(|payments| !payments.has_more)?;
        let cash = payments
            .data
            .iter()
            .filter(|payment| payment.status == "paid" && payment.payment.kind == "payment_intent")
            .try_fold(0_u64, |sum, payment| sum.checked_add(payment.amount_paid?))?;
        let tax = self
            .total_taxes
            .as_ref()?
            .iter()
            .try_fold(0_u64, |sum, tax| sum.checked_add(tax.amount))?;
        cash.checked_sub(tax).filter(|&net| net > 0)
    }
}

#[derive(Deserialize)]
struct Payments {
    data: Vec<Payment>,
    has_more: bool,
}
#[derive(Deserialize)]
struct Payment {
    status: String,
    #[serde(deserialize_with = "Option::deserialize")]
    amount_paid: Option<u64>,
    payment: PaymentSource,
}
#[derive(Deserialize)]
struct PaymentSource {
    #[serde(rename = "type")]
    kind: String,
}
#[derive(Deserialize)]
struct Tax {
    amount: u64,
}

#[derive(Deserialize)]
struct Lines {
    data: Vec<Line>,
    #[serde(default)]
    has_more: bool,
}
#[derive(Deserialize)]
struct Line {
    amount: i64,
    period: Period,
    #[serde(deserialize_with = "Option::deserialize")]
    pricing: Option<Pricing>,
}
#[derive(Deserialize)]
struct Period {
    start: i64,
    end: i64,
}
#[derive(Deserialize)]
struct Pricing {
    price_details: PriceDetails,
}
#[derive(Deserialize)]
struct PriceDetails {
    price: String,
}

pub(super) fn capacity_status(
    account: Option<&Row>,
    plan: Option<&Plan>,
    policy: &Policy,
    clock: i64,
) -> BillingResult<&'static str> {
    let Some((account, plan)) = account.zip(plan) else {
        return Ok("awaiting_payment");
    };
    let status = account.text("status")?;
    let failed = account
        .opt_u64("payment_failed_at")?
        .and_then(|value| i64::try_from(value).ok());
    let retrying = within_retry(&status, failed, policy.dunning_retry_days, clock);
    if status != "active" && !retrying {
        return Ok("paused");
    }
    if plan.capacity_tb.is_some() {
        let paid = account
            .opt_u64("funded_through")?
            .and_then(|value| i64::try_from(value).ok());
        let renewing = paid.is_some_and(|end| renewal_open(end, policy.dunning_retry_days, clock))
            && account.opt_u64("cancellation_scheduled_at")?.is_none();
        let covered = renewing || paid.is_some_and(|end| end > clock || retrying);
        return Ok(if covered { "paid" } else { "awaiting_payment" });
    }
    Ok(if account.i64("payment_verified")? == 1 {
        "paid"
    } else {
        "awaiting_payment"
    })
}

pub(super) fn write_allowed(
    account: Option<&Row>,
    policy: &Policy,
    clock: i64,
) -> BillingResult<bool> {
    let Some(account) = account else {
        return Ok(false);
    };
    if account.opt_text("plan_snapshot")?.is_none()
        || account.opt_text("subscription_id")?.is_none()
    {
        return Ok(false);
    }
    Ok(capacity_status(
        Some(account),
        Some(&Plan::from_row(account)?),
        policy,
        clock,
    )? == "paid")
}

/// Stripe starts the next term before collecting its invoice. Bound that gap by the
/// same retry period as a refused payment, without extending the paid term.
pub(super) fn renewal_open(paid_until: i64, days: i64, clock: i64) -> bool {
    paid_until > 0 && paid_until <= clock && clock - paid_until < days * 86_400
}

fn within_retry(status: &str, failed: Option<i64>, days: i64, clock: i64) -> bool {
    status == "past_due"
        && failed.is_some_and(|failed| failed <= clock && clock - failed < days * 86_400)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn invoice(price: &str, paid: i64, line: i64, end: i64, source: &str) -> Invoice {
        serde_json::from_value(invoice_json(price, paid, line, end, source)).unwrap()
    }

    fn invoice_json(
        price: &str,
        paid: i64,
        line: i64,
        end: i64,
        source: &str,
    ) -> serde_json::Value {
        serde_json::json!({
            "id": "in_fixture", "status": "paid", "amount_paid": paid,
            "collection_method": "charge_automatically", "total_taxes": [],
            "payments": { "has_more": false, "data": [{
                "status": "paid", "amount_paid": paid, "payment": {"type": source}
            }] },
            "lines": { "data": [{
                "amount": line, "period": {"start": 100, "end": end},
                "pricing": {"price_details": {"price": price}}
            }]}
        })
    }

    #[test]
    fn an_invoice_counts_as_paid_only_with_cash_beyond_its_tax() {
        let collected = |edit: fn(&mut serde_json::Value)| {
            let mut value = invoice_json("price_base", 60_000, 60_000, 200, "payment_intent");
            edit(&mut value);
            serde_json::from_value::<Invoice>(value)
                .unwrap()
                .has_collected_payment()
        };
        assert!(collected(|_| {}));
        assert!(!collected(|v| v["status"] = "open".into()));
        assert!(!collected(|v| v["amount_paid"] = 0.into()));
        assert!(!collected(|v| v["payments"]["has_more"] = true.into()));
        assert!(!collected(
            |v| v["payments"]["data"][0]["payment"]["type"] = "credit_balance".into()
        ));
        assert!(!collected(
            |v| v["total_taxes"] = serde_json::json!([{"amount": 60_000}])
        ));
        assert!(!collected(|v| v["total_taxes"] = serde_json::Value::Null));
    }

    #[test]
    fn fixed_capacity_requires_cash_for_the_licensed_period() {
        let fixture =
            |price: &str, amount: i64| invoice(price, amount, amount, 200, "payment_intent");
        assert!(!licensed_receipt(
            Some(&fixture("price_download", 60_000)),
            "price_base",
            100,
            200,
        ));
        assert!(!licensed_receipt(
            Some(&fixture("price_base", 0)),
            "price_base",
            100,
            200,
        ));
        assert!(licensed_receipt(
            Some(&fixture("price_base", 60_000)),
            "price_base",
            100,
            200,
        ));
        assert!(!licensed_receipt(
            Some(&fixture("price_base", 60_000)),
            "price_base",
            200,
            300,
        ));
        assert!(!licensed_receipt(
            Some(&fixture("price_base", 60_000)),
            "price_base",
            50,
            200,
        ));
        let partial = invoice("price_base", 60_000, 60_000, 150, "payment_intent");
        assert!(!licensed_receipt(Some(&partial), "price_base", 100, 200));
        let discounted = invoice("price_base", 0, 60_000, 200, "payment_intent");
        assert!(!licensed_receipt(Some(&discounted), "price_base", 100, 200));
        let credit = invoice("price_base", 60_000, 60_000, 200, "credit_balance");
        assert!(!licensed_receipt(Some(&credit), "price_base", 100, 200));
        assert!(!licensed_receipt(None, "price_base", 100, 200));
        let mut truncated = invoice_json("price_base", 60_000, 60_000, 200, "payment_intent");
        truncated["lines"]["has_more"] = true.into();
        let truncated: Invoice = serde_json::from_value(truncated).unwrap();
        assert!(!licensed_receipt(Some(&truncated), "price_base", 100, 200));
    }

    #[test]
    fn retry_window_stops_paid_capacity_without_a_deletion_decision() {
        assert!(within_retry("past_due", Some(10), 14, 10 + 14 * 86_400 - 1));
        assert!(!within_retry("past_due", Some(10), 14, 10 + 14 * 86_400));
        assert!(!within_retry("unpaid", Some(10), 14, 11));
    }

    #[test]
    fn a_renewing_plan_runs_until_its_retry_days_are_over() {
        let policy = super::super::tests::test_policy();
        let plan = Plan::find(&policy, "vault-12m").unwrap();
        let end = 100 * 86_400;
        let last = end + policy.dunning_retry_days * 86_400;
        let at = |funded: Option<i64>, cancellation: Option<i64>, clock| {
            let account = Row(vec![
                ("status".into(), "active".into()),
                ("payment_failed_at".into(), kofra_store::Value::Null),
                ("funded_through".into(), funded.into()),
                ("cancellation_scheduled_at".into(), cancellation.into()),
            ]);
            capacity_status(Some(&account), Some(&plan), &policy, clock).unwrap()
        };
        assert_eq!(at(Some(end), None, end - 1), "paid");
        assert_eq!(at(Some(end), None, end), "paid");
        assert_eq!(at(Some(end), None, last - 1), "paid");
        assert_eq!(at(Some(end), None, last), "awaiting_payment");
        assert_eq!(at(Some(end), Some(end), end - 1), "paid");
        assert_eq!(at(Some(end), Some(end), end), "awaiting_payment");
        assert_eq!(at(None, None, end), "awaiting_payment");
        assert_eq!(at(Some(0), None, 1), "awaiting_payment");
    }

    #[test]
    fn refuses_upload_keys_until_the_subscription_has_a_verified_payment() {
        let policy = super::super::tests::test_policy();
        let plan = Plan::find(&policy, "storage-1m").unwrap();
        let account = |paid| {
            Row(vec![
                ("status".into(), "active".into()),
                ("plan_snapshot".into(), plan.snapshot().unwrap().into()),
                ("subscription_id".into(), "sub_fixture".into()),
                ("payment_failed_at".into(), kofra_store::Value::Null),
                ("payment_verified".into(), kofra_store::Value::Int(paid)),
            ])
        };
        assert!(!write_allowed(None, &policy, 10).unwrap());
        assert!(!write_allowed(Some(&account(0)), &policy, 10).unwrap());
        assert!(write_allowed(Some(&account(1)), &policy, 10).unwrap());
    }

    #[test]
    fn metered_capacity_waits_for_a_collected_first_payment() {
        let policy = super::super::tests::test_policy();
        let plan = Plan::find(&policy, "storage-1m").unwrap();
        let account = |paid: i64| {
            Row(vec![
                ("status".into(), "active".into()),
                ("payment_failed_at".into(), kofra_store::Value::Null),
                ("payment_verified".into(), paid.into()),
            ])
        };
        assert_eq!(
            capacity_status(Some(&account(0)), Some(&plan), &policy, 10).unwrap(),
            "awaiting_payment"
        );
        assert_eq!(
            capacity_status(Some(&account(1)), Some(&plan), &policy, 10).unwrap(),
            "paid"
        );
    }

    #[test]
    fn a_missing_card_is_never_reported_with_paid_capacity() {
        let policy = super::super::tests::test_policy();
        let clock = 100 * 86_400;
        let reports_paid = |status: &str| {
            Plan::choices(&policy).iter().any(|plan| {
                let account = Row(vec![
                    ("status".into(), status.into()),
                    ("payment_failed_at".into(), (clock - 1).into()),
                    ("funded_through".into(), (clock + 1).into()),
                    ("payment_verified".into(), 1_i64.into()),
                ]);
                capacity_status(Some(&account), Some(plan), &policy, clock).unwrap() == "paid"
            })
        };
        assert!(reports_paid("active") && reports_paid("past_due"));
        assert!(!reports_paid("card_missing"));
    }

    #[test]
    fn invoice_reader_distinguishes_valid_omissions_nulls_invalid_shapes_and_repeated_keys() {
        // Valid omission: unexpanded `payments` is absent (never null) and fails closed.
        let mut unexpanded = invoice_json("price_base", 60_000, 60_000, 200, "payment_intent");
        unexpanded.as_object_mut().unwrap().remove("payments");
        let parsed: Invoice = serde_json::from_value(unexpanded).unwrap();
        assert!(!parsed.has_collected_payment());
        assert!(!licensed_receipt(Some(&parsed), "price_base", 100, 200));

        // Valid nulls: `total_taxes`, `line.pricing`, `payment.amount_paid` may be null.
        let mut null_pricing = invoice_json("price_base", 60_000, 60_000, 200, "payment_intent");
        null_pricing["lines"]["data"][0]["pricing"] = serde_json::Value::Null;
        let parsed: Invoice = serde_json::from_value(null_pricing).unwrap();
        assert!(parsed.has_collected_payment());
        assert!(!licensed_receipt(Some(&parsed), "price_base", 100, 200));

        let mut null_paid = invoice_json("price_base", 60_000, 60_000, 200, "payment_intent");
        null_paid["payments"]["data"][0]["amount_paid"] = serde_json::Value::Null;
        let parsed: Invoice = serde_json::from_value(null_paid).unwrap();
        assert!(!parsed.has_collected_payment());

        // Invalid null for `payments` and `lines`.
        let mut null_payments = invoice_json("price_base", 60_000, 60_000, 200, "payment_intent");
        null_payments["payments"] = serde_json::Value::Null;
        assert!(serde_json::from_value::<Invoice>(null_payments).is_err());

        let mut null_lines = invoice_json("price_base", 60_000, 60_000, 200, "payment_intent");
        null_lines["lines"] = serde_json::Value::Null;
        assert!(serde_json::from_value::<Invoice>(null_lines).is_err());

        // Invalid omissions for required fields (`lines`, `total_taxes`, `pricing`, `amount_paid`).
        let mut missing_lines = invoice_json("price_base", 60_000, 60_000, 200, "payment_intent");
        missing_lines.as_object_mut().unwrap().remove("lines");
        assert!(serde_json::from_value::<Invoice>(missing_lines).is_err());

        let mut missing_taxes = invoice_json("price_base", 60_000, 60_000, 200, "payment_intent");
        missing_taxes.as_object_mut().unwrap().remove("total_taxes");
        assert!(serde_json::from_value::<Invoice>(missing_taxes).is_err());

        let mut missing_pricing = invoice_json("price_base", 60_000, 60_000, 200, "payment_intent");
        missing_pricing["lines"]["data"][0]
            .as_object_mut()
            .unwrap()
            .remove("pricing");
        assert!(serde_json::from_value::<Invoice>(missing_pricing).is_err());

        let mut missing_amount_paid =
            invoice_json("price_base", 60_000, 60_000, 200, "payment_intent");
        missing_amount_paid["payments"]["data"][0]
            .as_object_mut()
            .unwrap()
            .remove("amount_paid");
        assert!(serde_json::from_value::<Invoice>(missing_amount_paid).is_err());

        // Repeated keys in raw bytes are rejected.
        let dup_taxes = r#"{
            "id": "in_fixture", "status": "paid", "amount_paid": 60000,
            "collection_method": "charge_automatically",
            "total_taxes": [{"amount": 60000}], "total_taxes": [],
            "payments": {"has_more": false, "data": [{"status": "paid", "amount_paid": 60000, "payment": {"type": "payment_intent"}}]},
            "lines": {"data": [{"amount": 60000, "period": {"start": 100, "end": 200}, "pricing": {"price_details": {"price": "price_base"}}}]}
        }"#;
        assert!(serde_json::from_str::<Invoice>(dup_taxes).is_err());

        let dup_amount_paid = r#"{
            "id": "in_fixture", "status": "paid", "amount_paid": 60000,
            "collection_method": "charge_automatically",
            "total_taxes": [],
            "payments": {"has_more": false, "data": [{"status": "paid", "amount_paid": null, "amount_paid": 60000, "payment": {"type": "payment_intent"}}]},
            "lines": {"data": [{"amount": 60000, "period": {"start": 100, "end": 200}, "pricing": {"price_details": {"price": "price_base"}}}]}
        }"#;
        assert!(serde_json::from_str::<Invoice>(dup_amount_paid).is_err());
    }
}
