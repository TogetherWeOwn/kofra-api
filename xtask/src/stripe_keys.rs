//! Refuses Stripe creation idempotency keys built outside `billing/stripe.rs`.
//!
//! Only `workers/kofra-api/src/billing/stripe.rs` may set `Idempotency-Key`,
//! call Stripe creation endpoints, or format creation idempotency keys. Callers
//! advance a creation key only by recording a `stripe::PermanentFailure` proof
//! from Stripe (`Idempotent-Replayed: true`).

use std::{
    fs,
    path::{Path, PathBuf},
};

use syn::{
    Expr, ExprLit, Item, Lit,
    visit::{self, Visit},
};

const WORKER_DIR: &str = "workers/kofra-api/src";
const BILLING_DIR: &str = "workers/kofra-api/src/billing";
const STRIPE_FILE: &str = "workers/kofra-api/src/billing/stripe.rs";

const CREATE_PATHS: &[&str] = &[
    "/customers",
    "/checkout/sessions",
    "/subscription_items",
    "/billing/meter_events",
];

fn is_test_attr(attrs: &[syn::Attribute]) -> bool {
    attrs.iter().any(|attr| {
        attr.path().is_ident("test")
            || (attr.path().is_ident("cfg")
                && attr.parse_args::<syn::Ident>().is_ok_and(|id| id == "test"))
    })
}

struct Scan<'a> {
    file: &'a str,
    in_billing: bool,
    errors: &'a mut Vec<String>,
}

impl<'ast> Visit<'ast> for Scan<'_> {
    fn visit_item(&mut self, item: &'ast Item) {
        let attrs = match item {
            Item::Fn(i) => &i.attrs,
            Item::Impl(i) => &i.attrs,
            Item::Mod(i) => &i.attrs,
            Item::Struct(i) => &i.attrs,
            Item::Enum(i) => &i.attrs,
            _ => return visit::visit_item(self, item),
        };
        if !is_test_attr(attrs) {
            visit::visit_item(self, item);
        }
    }

    fn visit_impl_item_fn(&mut self, item: &'ast syn::ImplItemFn) {
        if !is_test_attr(&item.attrs) {
            visit::visit_impl_item_fn(self, item);
        }
    }

    fn visit_expr_lit(&mut self, lit: &'ast ExprLit) {
        if let Lit::Str(s) = &lit.lit {
            let value = s.value();
            if value.eq_ignore_ascii_case("idempotency-key") && self.in_billing {
                self.errors.push(format!(
                    "{}: sets `Idempotency-Key` outside `{STRIPE_FILE}`; use `stripe::CreateKey`",
                    self.file
                ));
            }
            if CREATE_PATHS.contains(&value.as_str()) {
                self.errors.push(format!(
                    "{}: names Stripe create path `{value}` outside `{STRIPE_FILE}`; use `stripe::CreateKey`",
                    self.file
                ));
            }
        }
        visit::visit_expr_lit(self, lit);
    }

    fn visit_expr_method_call(&mut self, call: &'ast syn::ExprMethodCall) {
        let method = call.method.to_string();
        if self.in_billing && matches!(method.as_str(), "post" | "post_keyed") {
            self.errors.push(format!(
                "{}: calls `{method}` on Stripe client; use `stripe.create`, `stripe.create_once`, or `stripe.update`",
                self.file
            ));
        }
        visit::visit_expr_method_call(self, call);
    }

    fn visit_expr_call(&mut self, call: &'ast syn::ExprCall) {
        if self.in_billing
            && let Expr::Path(path) = &*call.func
        {
            let joined = path
                .path
                .segments
                .iter()
                .map(|s| s.ident.to_string())
                .collect::<Vec<_>>()
                .join("::");
            if joined.ends_with("private_fetch::send") {
                self.errors.push(format!(
                    "{}: bypasses `{STRIPE_FILE}` via `private_fetch::send`",
                    self.file
                ));
            }
        }
        visit::visit_expr_call(self, call);
    }
}

fn scan_source(file: &str, source: &str, errors: &mut Vec<String>) -> Result<(), String> {
    let parsed = syn::parse_file(source).map_err(|e| format!("{file}: {e}"))?;
    let in_billing = file.starts_with(BILLING_DIR);
    Scan {
        file,
        in_billing,
        errors,
    }
    .visit_file(&parsed);
    Ok(())
}

fn rust_files(dir: &Path, out: &mut Vec<PathBuf>) -> Result<(), String> {
    let entries = fs::read_dir(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    for entry in entries {
        let path = entry.map_err(|e| format!("{}: {e}", dir.display()))?.path();
        if path.is_dir() {
            rust_files(&path, out)?;
        } else if path.extension().is_some_and(|e| e == "rs") {
            out.push(path);
        }
    }
    Ok(())
}

pub fn problems(root: &Path) -> Result<Vec<String>, String> {
    let mut files = Vec::new();
    rust_files(&root.join(WORKER_DIR), &mut files)?;
    files.sort();
    let mut errors = Vec::new();
    for path in files {
        let relative = path
            .strip_prefix(root)
            .map_err(|e| e.to_string())?
            .to_string_lossy()
            .into_owned();
        if relative == STRIPE_FILE || relative.contains("/tests/") {
            continue;
        }
        let source = fs::read_to_string(&path).map_err(|e| format!("{relative}: {e}"))?;
        scan_source(&relative, &source, &mut errors)?;
    }
    Ok(errors)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejected_pr_280_customer_time_bucket_key_fails_check() {
        let rejected = r#"
            async fn customer(stripe: &Stripe, workspace: &str, attempt: &str, age: i64) {
                let window = age / 600;
                let key = format!("customer-{attempt}-{window}");
                let _ = stripe.post("/customers", &[("metadata[kofra_workspace]", workspace)], Some(&key)).await;
            }
        "#;
        let mut errors = Vec::new();
        scan_source(
            "workers/kofra-api/src/billing/sessions.rs",
            rejected,
            &mut errors,
        )
        .unwrap();
        assert!(!errors.is_empty(), "expected #280 pattern to be rejected");
        assert!(errors.iter().any(|e| e.contains("`/customers`")));
        assert!(errors.iter().any(|e| e.contains("calls `post`")));
    }

    #[test]
    fn rejected_pr_272_overage_time_bucket_key_fails_check() {
        let rejected = r#"
            async fn attach_overage(stripe: &Stripe, subscription: &str, now: i64) {
                let key = format!("annual-overage-{subscription}-{}", now / 600);
                let _ = stripe.post("/subscription_items", &[("subscription", subscription)], Some(&key)).await;
            }
        "#;
        let mut errors = Vec::new();
        scan_source(
            "workers/kofra-api/src/billing/webhook.rs",
            rejected,
            &mut errors,
        )
        .unwrap();
        assert!(!errors.is_empty(), "expected #272 pattern to be rejected");
        assert!(errors.iter().any(|e| e.contains("`/subscription_items`")));
        assert!(errors.iter().any(|e| e.contains("calls `post`")));
    }

    #[test]
    fn bypassing_stripe_module_with_raw_idempotency_header_fails_check() {
        let bypass = r#"
            async fn raw(env: &Env, req: &Request, headers: &Headers) {
                let _ = headers.set("Idempotency-Key", "manual-key");
                let _ = crate::private_fetch::send(env, req).await;
            }
        "#;
        let mut errors = Vec::new();
        scan_source(
            "workers/kofra-api/src/billing/sessions.rs",
            bypass,
            &mut errors,
        )
        .unwrap();
        assert_eq!(errors.len(), 2, "{errors:?}");
    }

    #[test]
    fn centralized_create_key_and_updates_pass_check() {
        let clean = r#"
            async fn ok(stripe: &Stripe, key: &stripe::CreateKey, customer: &str) {
                let _ = stripe.create::<Value>(key, &[]).await;
                let _ = stripe.update::<Value>(&format!("/customers/{customer}"), &[]).await;
            }
        "#;
        let mut errors = Vec::new();
        scan_source(
            "workers/kofra-api/src/billing/sessions.rs",
            clean,
            &mut errors,
        )
        .unwrap();
        assert!(errors.is_empty(), "{errors:?}");
    }
}
