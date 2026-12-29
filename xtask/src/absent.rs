//! Refuses code that reads a missing, a null and a repeated field alike.
//!
//! serde turns a missing field and an explicit null into the same `None`
//! unless an `Option` field says how it is read, and a parsed `Value` keeps
//! only the last of two equal fields.
//!
//! This is a source check. It follows local names within a file. It cannot
//! resolve re-exports across files, expand macros or verify custom readers.

use std::{
    fs,
    path::{Path, PathBuf},
};

use syn::{
    Attribute, ExprCall, Field, Item,
    visit::{self, Visit},
};

mod fields;
mod names;

use fields::Reading;
use names::Names;

/// The code that reads request bodies and answers of the management plane.
/// `mgmt-types` is a pinned copy; `kofra-storage-mgmt::answer` reads its types.
const SCANNED: [&str; 6] = [
    "crates/kofra-account/src",
    "crates/kofra-api-core/src",
    "crates/kofra-api-types/src",
    "crates/kofra-storage-mgmt/src",
    "crates/kofra-store/src",
    "workers/kofra-api/src",
];

const SAY_WHICH: &str = "say how a field is read: `#[serde(deserialize_with = \"Option::deserialize\")]` for a field that is always sent and may be null, \
     `#[serde(default, deserialize_with = \"kofra_api_types::bounded::deserialize_present\")]` for one that may be left out and is never null";

const FROM_BYTES: &str = "reads a parsed `Value`, which has already dropped a repeated field: read the type from the bytes, as `validate::json_body` does";

const PLANE_ANSWER: &str =
    "reads a field the management plane left out as `None`: use `answer::read`";

/// Fields from before this check that do not say which. Only ever shorter.
const BARE: &[&str] = &[
    "kofra-account/src/handler.rs Change.current",
    "kofra-account/src/handler.rs PasskeyRegister.password",
    "kofra-account/src/handler.rs Reauth.code",
    "kofra-account/src/handler.rs Reset.code",
    "kofra-account/src/handler.rs Signup.invite",
    "kofra-account/src/handler.rs Signup.legal_version",
    "kofra-account/src/handler.rs Signup.turnstile",
    "kofra-account/src/handler.rs TotpConfirm.password",
    "kofra-account/src/handler.rs Verify.password",
    "kofra-account/src/passkeys.rs AssertionResponse.user_handle",
    "kofra-account/src/passkeys.rs AttestationResponse.authenticator_data",
    "kofra-account/src/passkeys.rs AttestationResponse.public_key",
    "kofra-account/src/passkeys.rs AttestationResponse.public_key_algorithm",
    "kofra-account/src/passkeys.rs AttestationResponse.transports",
    "kofra-account/src/passkeys.rs AuthenticationCredential.authenticator_attachment",
    "kofra-account/src/passkeys.rs AuthenticationCredential.client_extension_results",
    "kofra-account/src/passkeys.rs RegistrationCredential.authenticator_attachment",
    "kofra-account/src/passkeys.rs RegistrationCredential.client_extension_results",
    // #330
    "workers/kofra-api/src/operator.rs MintBody.email",
    "workers/kofra-api/src/operator.rs MintBody.ttl_minutes",
    // #331
    "workers/kofra-api/src/turnstile.rs Answer.action",
    "workers/kofra-api/src/turnstile.rs Answer.hostname",
    // #332
    "workers/kofra-api/src/billing/catalog.rs Plan.capacity_tb",
    "workers/kofra-api/src/billing/catalog.rs Plan.first_term",
    "workers/kofra-api/src/billing/catalog.rs Plan.founders_cap",
    "workers/kofra-api/src/billing/catalog.rs Plan.minimum_monthly_cents",
    "workers/kofra-api/src/billing/catalog.rs Product.capacity_tb",
    "workers/kofra-api/src/billing/catalog.rs Product.founders_cap",
    "workers/kofra-api/src/billing/catalog.rs Product.founders_discount_pct",
    "workers/kofra-api/src/billing/catalog.rs Product.minimum_monthly_cents",
    "workers/kofra-api/src/billing/catalog.rs Term.first_term",
    // #333
    "workers/kofra-api/src/billing/actions.rs RemoteSubscription.cancel_at",
    "workers/kofra-api/src/billing/funding.rs Invoice.lines",
    "workers/kofra-api/src/billing/funding.rs Invoice.payments",
    "workers/kofra-api/src/billing/funding.rs Invoice.total_taxes",
    "workers/kofra-api/src/billing/funding.rs Line.pricing",
    "workers/kofra-api/src/billing/funding.rs Payment.amount_paid",
    "workers/kofra-api/src/billing/sessions.rs Checkout.client_reference_id",
    "workers/kofra-api/src/billing/sessions.rs Checkout.subscription",
    "workers/kofra-api/src/billing/sessions.rs Checkout.url",
    "workers/kofra-api/src/billing/sessions.rs CheckoutMetadata.kofra_attempt",
    "workers/kofra-api/src/billing/sessions.rs Coupon.amount_off",
    "workers/kofra-api/src/billing/sessions.rs Coupon.applies_to",
    "workers/kofra-api/src/billing/sessions.rs Coupon.currency",
    "workers/kofra-api/src/billing/sessions.rs Coupon.percent_off",
    "workers/kofra-api/src/billing/sessions.rs InvoiceSettings.footer",
    "workers/kofra-api/src/billing/sessions.rs Price.transform_quantity",
    "workers/kofra-api/src/billing/sessions.rs Price.unit_amount",
    "workers/kofra-api/src/billing/sessions.rs Price.unit_amount_decimal",
    "workers/kofra-api/src/billing/sessions.rs Recurring.meter",
    "workers/kofra-api/src/billing/webhook.rs Item.quantity",
    "workers/kofra-api/src/billing/webhook.rs ItemPrice.unit_amount",
    "workers/kofra-api/src/billing/webhook.rs ItemRecurrence.meter",
    "workers/kofra-api/src/billing/webhook.rs MeterSubscription.cancel_at",
    "workers/kofra-api/src/billing/webhook.rs PaymentMethod.customer",
    "workers/kofra-api/src/billing/webhook.rs Subscription.cancel_at",
    "workers/kofra-api/src/billing/webhook.rs Subscription.default_payment_method",
    "workers/kofra-api/src/billing/webhook.rs Subscription.ended_at",
    "workers/kofra-api/src/billing/webhook.rs Subscription.latest_invoice",
];

/// An `Option` field that does not say how a missing value and a null are read.
pub fn is_bare(field: &Field) -> bool {
    matches!(Names::default().reading(field, false), Reading::Bare)
}

fn test_only(attrs: &[Attribute]) -> bool {
    attrs.iter().any(|a| {
        a.path().is_ident("test")
            || (a.path().is_ident("cfg")
                && a.parse_args::<syn::Path>()
                    .is_ok_and(|p| p.is_ident("test")))
    })
}

#[derive(Default)]
struct Found {
    bare: Vec<String>,
    errors: Vec<String>,
}

struct Scan<'a, 'ast> {
    file: &'a str,
    found: &'a mut Found,
    names: Names<'ast>,
    streams: Vec<String>,
}

impl<'ast> Scan<'_, 'ast> {
    fn is_stream(&self, expr: &syn::Expr) -> bool {
        match expr {
            syn::Expr::Path(p) => self.streams.iter().any(|name| p.path.is_ident(name)),
            syn::Expr::Reference(r) => self.is_stream(&r.expr),
            syn::Expr::Call(c) => {
                let syn::Expr::Path(p) = &*c.func else {
                    return false;
                };
                match self.names.path(&p.path).as_str() {
                    "serde_json::Deserializer::from_slice"
                    | "serde_json::Deserializer::from_str"
                    | "serde_json::Deserializer::from_reader" => true,
                    "serde_path_to_error::Deserializer::new" => {
                        c.args.first().is_some_and(|a| self.is_stream(a))
                    }
                    _ => false,
                }
            }
            _ => false,
        }
    }

    fn function(&mut self, sig: &'ast syn::Signature, block: &'ast syn::Block) {
        let outer = std::mem::take(&mut self.streams);
        let deserializer = |b: &syn::TypeParamBound| matches!(b, syn::TypeParamBound::Trait(t) if t.path.segments.last().is_some_and(|s| s.ident == "Deserializer"));
        let mut types = Vec::new();
        for param in sig.generics.type_params() {
            if param.bounds.iter().any(deserializer) {
                types.push(&param.ident);
            }
        }
        if let Some(clause) = &sig.generics.where_clause {
            for pred in &clause.predicates {
                if let syn::WherePredicate::Type(t) = pred
                    && let syn::Type::Path(ty) = &t.bounded_ty
                    && let Some(id) = ty.path.get_ident()
                    && sig.generics.type_params().any(|p| p.ident == *id)
                    && t.bounds.iter().any(deserializer)
                {
                    types.push(id);
                }
            }
        }
        for arg in &sig.inputs {
            if let syn::FnArg::Typed(arg) = arg
                && let syn::Pat::Ident(pat) = &*arg.pat
                && let syn::Type::Path(ty) = &*arg.ty
                && types.iter().any(|t| ty.path.is_ident(*t))
            {
                self.streams.push(pat.ident.to_string());
            }
        }
        self.visit_signature(sig);
        self.visit_block(block);
        self.streams = outer;
    }

    fn fields(&mut self, owner: &str, fields: &syn::Fields, default: bool) {
        for (index, field) in fields.iter().enumerate() {
            let name = field
                .ident
                .as_ref()
                .map_or_else(|| index.to_string(), ToString::to_string);
            let key = format!("{} {owner}.{name}", self.file);
            match self.names.reading(field, default) {
                Reading::Other | Reading::Explicit => {}
                Reading::Bare => self.found.bare.push(key),
                Reading::DefaultNullable => self.found.errors.push(format!(
                    "{key}: default and Option::deserialize both give None. {SAY_WHICH}"
                )),
                Reading::Unknown => self.found.errors.push(format!(
                    "{key}: cannot check this field's type or reader. Spell it out directly"
                )),
            }
        }
    }
}

impl<'ast> Visit<'ast> for Scan<'_, 'ast> {
    fn visit_item(&mut self, item: &'ast Item) {
        let attrs = match item {
            Item::Fn(i) => &i.attrs,
            Item::Impl(i) => &i.attrs,
            Item::Mod(i) => &i.attrs,
            Item::Struct(i) => &i.attrs,
            Item::Enum(i) => &i.attrs,
            Item::Macro(i) => &i.attrs,
            _ => return visit::visit_item(self, item),
        };
        if !test_only(attrs) {
            visit::visit_item(self, item);
        }
    }

    fn visit_item_mod(&mut self, item: &'ast syn::ItemMod) {
        if let Some((_, items)) = &item.content {
            let outer = self.names.clone();
            self.names.collect(items.iter());
            visit::visit_item_mod(self, item);
            self.names = outer;
        }
    }

    fn visit_item_fn(&mut self, item: &'ast syn::ItemFn) {
        self.function(&item.sig, &item.block);
    }

    fn visit_impl_item_fn(&mut self, item: &'ast syn::ImplItemFn) {
        if !test_only(&item.attrs) {
            self.function(&item.sig, &item.block);
        }
    }

    fn visit_local(&mut self, local: &'ast syn::Local) {
        visit::visit_local(self, local);
        if let syn::Pat::Ident(pat) = &local.pat {
            let stream = local.init.as_ref().is_some_and(|i| self.is_stream(&i.expr));
            self.streams.retain(|n| pat.ident != n);
            if stream {
                self.streams.push(pat.ident.to_string());
            }
        }
    }

    fn visit_block(&mut self, block: &'ast syn::Block) {
        let streams = self.streams.clone();
        let items = block.stmts.iter().filter_map(|s| match s {
            syn::Stmt::Item(i @ (Item::Use(_) | Item::Type(_))) => Some(i),
            _ => None,
        });
        let outer = items.clone().next().map(|_| self.names.clone());
        self.names.collect(items);
        visit::visit_block(self, block);
        if let Some(names) = outer {
            self.names = names;
        }
        self.streams = streams;
    }

    fn visit_item_struct(&mut self, item: &'ast syn::ItemStruct) {
        if fields::reads(&item.attrs, &self.names) {
            self.fields(
                &item.ident.to_string(),
                &item.fields,
                fields::defaults(&item.attrs),
            );
        }
    }

    fn visit_item_enum(&mut self, item: &'ast syn::ItemEnum) {
        if fields::reads(&item.attrs, &self.names) {
            for variant in &item.variants {
                self.fields(
                    &format!("{}::{}", item.ident, variant.ident),
                    &variant.fields,
                    false,
                );
            }
        }
        visit::visit_item_enum(self, item);
    }

    fn visit_item_macro(&mut self, item: &'ast syn::ItemMacro) {
        let name = self.names.path(&item.mac.path);
        if let Some(ident) = &item.ident {
            let tokens = item.mac.tokens.to_string();
            if !tokens.contains("struct") && !tokens.contains("enum") {
                return;
            }
            if self.file == "kofra-api-types/src/bounded.rs"
                && ident == "distinct_list"
                && !tokens.contains("Option")
            {
                return;
            }
        } else if name == "thread_local"
            || (self.file == "kofra-api-types/src/bounded.rs" && name == "distinct_list")
        {
            return;
        }
        self.found.errors.push(format!(
            "{}: cannot check fields generated by `{name}!`. Define deserialized types directly",
            self.file
        ));
    }

    fn visit_expr_call(&mut self, call: &'ast ExprCall) {
        if let syn::Expr::Path(p) = &*call.func
            && p.path
                .segments
                .last()
                .is_some_and(|s| s.ident == "deserialize")
            && !self
                .names
                .path(&p.path)
                .ends_with("serde_path_to_error::deserialize")
            && let Some(arg) = call.args.first()
            && self.is_stream(arg)
        {
            for arg in &call.args {
                self.visit_expr(arg);
            }
            return;
        }
        visit::visit_expr_call(self, call);
    }

    fn visit_expr_path(&mut self, expr: &'ast syn::ExprPath) {
        let name = self.names.path(&expr.path);
        let last = name.rsplit("::").next().unwrap_or_default();
        let why = match last {
            "from_value" => Some(FROM_BYTES),
            "deserialize" if name.ends_with("serde_path_to_error::deserialize") => Some(FROM_BYTES),
            "deserialize" => Some(
                "cannot check whether this deserializer wraps a parsed Value. Read from bytes as validate::json_body does",
            ),
            "from_slice" | "from_str" | "from_reader"
                if self.file.starts_with("kofra-storage-mgmt/")
                    && self.file != "kofra-storage-mgmt/src/answer.rs"
                    && (name.starts_with("serde_json::")
                        || name == last
                        || name.starts_with("Deserializer::")) =>
            {
                Some(PLANE_ANSWER)
            }
            _ => None,
        };
        if let Some(why) = why {
            self.found
                .errors
                .push(format!("{}: `{name}` {why}", self.file));
        }
        visit::visit_expr_path(self, expr);
    }
}

fn scan(file: &str, source: &str, found: &mut Found) -> Result<(), String> {
    let parsed = syn::parse_file(source).map_err(|e| format!("{file}: {e}"))?;
    let mut names = Names::default();
    names.collect(parsed.items.iter());
    Scan {
        file,
        found,
        names,
        streams: Vec::new(),
    }
    .visit_file(&parsed);
    Ok(())
}

fn judge(found: Found, listed: &[&str]) -> Vec<String> {
    let mut out = found.errors;
    let before = out.len();
    for field in &found.bare {
        if !listed.contains(&field.as_str()) {
            out.push(format!(
                "{field}: a bare `Option` reads null as if it were left out"
            ));
        }
    }
    if out.len() > before {
        out.push(SAY_WHICH.to_owned());
    }
    for old in listed {
        if !found.bare.iter().any(|f| f == old) {
            out.push(format!(
                "{old}: no longer a bare `Option`; delete it from BARE in xtask/src/absent.rs"
            ));
        }
    }
    out
}

fn sources(dir: &Path, out: &mut Vec<PathBuf>) -> Result<(), String> {
    let entries = fs::read_dir(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    for entry in entries {
        let path = entry.map_err(|e| format!("{}: {e}", dir.display()))?.path();
        if path.is_dir() {
            sources(&path, out)?;
        } else if path.extension().is_some_and(|e| e == "rs") {
            out.push(path);
        }
    }
    Ok(())
}

pub fn problems(root: &Path) -> Result<Vec<String>, String> {
    let mut files = Vec::new();
    for dir in SCANNED {
        sources(&root.join(dir), &mut files)?;
    }
    files.sort();
    let mut found = Found::default();
    for path in files {
        let source = fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        let relative = path.strip_prefix(root).map_err(|e| e.to_string())?;
        let name = relative.strip_prefix("crates").unwrap_or(relative);
        scan(&name.to_string_lossy(), &source, &mut found)?;
    }
    Ok(judge(found, BARE))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn judged(file: &str, source: &str, listed: &[&str]) -> Vec<String> {
        let mut found = Found::default();
        scan(file, source, &mut found).expect("parses");
        judge(found, listed)
    }

    #[test]
    fn a_new_bare_option_is_refused_and_a_repaired_one_leaves_the_list() {
        let bare = "#[derive(Deserialize)] struct A { #[serde(default)] x: Option<u8> }";
        let got = judged("a.rs", bare, &[]);
        assert_eq!(got.len(), 2, "{got:?}");
        assert!(got[0].starts_with("a.rs A.x: a bare `Option`"), "{got:?}");
        assert!(got[1].contains("deserialize_present"), "{got:?}");
        assert!(judged("a.rs", bare, &["a.rs A.x"]).is_empty());

        let said = "#[derive(Deserialize)] struct A {
            #[serde(deserialize_with = \"Option::deserialize\")] x: Option<u8>,
            #[serde(default, deserialize_with = \"deserialize_present\")] y: Option<u8> }
            struct NotRead { z: Option<u8> }";
        assert!(judged("a.rs", said, &[]).is_empty());
        let got = judged("a.rs", said, &["a.rs A.x"]);
        assert_eq!(got.len(), 1);
        assert!(got[0].contains("delete it from BARE"), "{got:?}");
    }

    #[test]
    fn reading_a_parsed_value_is_refused_outside_tests() {
        let source = "fn f(v: Value) { serde_json::from_value::<A>(v); }
            fn g(v: Value) { serde_path_to_error::deserialize::<_, A>(v); }
            #[cfg(test)] mod tests { fn h(v: Value) { serde_json::from_value::<A>(v); } }";
        let got = judged("kofra-api-core/src/a.rs", source, &[]);
        assert_eq!(got.len(), 2, "{got:?}");
        assert!(got.iter().all(|m| m.contains("validate::json_body")));
    }

    #[test]
    fn only_the_answer_reader_parses_what_the_plane_sent() {
        let source = "fn f(b: &[u8]) { serde_json::from_slice::<A>(b); }";
        let got = judged("kofra-storage-mgmt/src/storage.rs", source, &[]);
        assert_eq!(got.len(), 1);
        assert!(got[0].contains("use `answer::read`"), "{got:?}");
        assert!(judged("kofra-storage-mgmt/src/answer.rs", source, &[]).is_empty());
        assert!(judged("kofra-api-core/src/problem.rs", source, &[]).is_empty());
    }
}

#[cfg(test)]
mod regressions;
