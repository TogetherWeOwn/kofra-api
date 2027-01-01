//! Refuses code that reads a missing, a null and a repeated field alike.
//!
//! serde turns a missing field and an explicit null into the same `None`
//! unless an `Option` field says how it is read, and a parsed `Value` keeps
//! only the last of two equal fields.
//!
//! This source check follows same-crate imports and type aliases in conventional
//! module files. Macro definitions and statement arguments can expose item syntax
//! to the check. Items visible only after expansion, paths from `#[path]`, and
//! type-dependent lookup such as associated types and inferred method receivers
//! need information from the compiler. The index approximates module visibility
//! and leaves external re-exports and arbitrary custom reader behavior to review.

use std::{
    collections::{HashMap, HashSet},
    fs,
    path::{Path, PathBuf},
};

use syn::ext::IdentExt;
use syn::{
    ExprCall, Field, Item,
    visit::{self, Visit},
};

mod fields;
mod names;

use fields::{Reading, test_only};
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

const UNVERIFIED: &str = "cannot check whether this deserializer wraps a parsed Value. Read from bytes as validate::json_body does";

const UNRESOLVED_READER: &str =
    "cannot resolve imported reader. Read from bytes as validate::json_body does";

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

pub fn needs_present_reader(field: &Field) -> Result<bool, String> {
    if !matches!(
        Names::default().reading(&Names::field_types(), field, fields::DefaultValue::Absent),
        Reading::Bare
    ) {
        return Ok(false);
    }
    if matches!(&field.ty, syn::Type::Path(p) if p.path.segments.last().is_some_and(|s| s.ident.unraw() == "Option"))
    {
        return Ok(true);
    }
    Err("deserialize_present requires Option as the outer field type".into())
}

#[derive(Default)]
struct Found {
    bare: Vec<String>,
    errors: Vec<String>,
}

#[derive(Clone, Copy, PartialEq)]
enum Input {
    Bytes,
    Parameter,
}

struct Scan<'a, 'ast> {
    file: &'a str,
    found: &'a mut Found,
    names: Names<'ast>,
    types: Names<'ast>,
    shadowed_macros: HashSet<String>,
    locals: HashSet<String>,
    streams: HashMap<String, Input>,
}

impl<'ast> Scan<'_, 'ast> {
    fn input(&self, expr: &syn::Expr) -> Option<Input> {
        match expr {
            syn::Expr::Path(p) => self
                .streams
                .get(&p.path.get_ident()?.unraw().to_string())
                .copied(),
            syn::Expr::Reference(r) => self.input(&r.expr),
            syn::Expr::Call(c) => {
                let syn::Expr::Path(p) = &*c.func else {
                    return None;
                };
                match self.names.path(&p.path).as_str() {
                    "serde_json::Deserializer::from_slice"
                    | "serde_json::Deserializer::from_str"
                    | "serde_json::Deserializer::from_reader" => Some(Input::Bytes),
                    "serde_path_to_error::Deserializer::new" => self.input(c.args.first()?),
                    _ => None,
                }
            }
            _ => None,
        }
    }

    fn function(&mut self, sig: &'ast syn::Signature, block: &'ast syn::Block) {
        let outer = std::mem::take(&mut self.streams);
        let locals = std::mem::take(&mut self.locals);
        self.visit_signature(sig);
        for arg in &sig.inputs {
            if let syn::FnArg::Typed(arg) = arg {
                self.bind_local(&arg.pat);
            }
        }
        for (_, name) in names::deserializer_inputs(sig) {
            self.streams.insert(name, Input::Parameter);
        }
        self.visit_block(block);
        self.streams = outer;
        self.locals = locals;
    }

    fn bind_local(&mut self, pat: &syn::Pat) {
        struct Bindings<'a>(&'a mut HashSet<String>);
        impl<'ast> Visit<'ast> for Bindings<'_> {
            fn visit_pat_ident(&mut self, pat: &'ast syn::PatIdent) {
                self.0.insert(pat.ident.unraw().to_string());
                visit::visit_pat_ident(self, pat);
            }
        }
        Bindings(&mut self.locals).visit_pat(pat);
    }

    fn scoped(&mut self, visit: impl FnOnce(&mut Self)) {
        let locals = self.locals.clone();
        let streams = self.streams.clone();
        visit(self);
        self.locals = locals;
        self.streams = streams;
    }

    fn is_local(&self, path: &syn::Path) -> bool {
        path.get_ident()
            .is_some_and(|id| self.locals.contains(&id.unraw().to_string()))
    }

    fn fields(&mut self, owner: &str, fields: &syn::Fields, default: fields::DefaultValue) {
        for (index, field) in fields.iter().enumerate() {
            let name = field
                .ident
                .as_ref()
                .map_or_else(|| index.to_string(), |id| id.unraw().to_string());
            let key = format!("{} {owner}.{name}", self.file);
            match self.names.reading(&self.types, field, default) {
                Reading::Other | Reading::Explicit => {}
                Reading::Bare => self.found.bare.push(key),
                Reading::DefaultNullable => self.found.errors.push(format!(
                    "{key}: default and Option::deserialize both give None. {SAY_WHICH}"
                )),
                Reading::Unknown => self.found.errors.push(format!(
                    "{key}: cannot check this field's type, default or reader. Spell it out directly"
                )),
            }
        }
    }

    fn reads(&mut self, attrs: &[syn::Attribute]) -> bool {
        match fields::reads(attrs, &self.types) {
            Ok(reads) => reads,
            Err(name) => {
                self.found.errors.push(format!(
                    "{}: cannot resolve imported `Deserialize` derive `{name}`",
                    self.file
                ));
                false
            }
        }
    }

    fn macro_fields(&mut self, name: &str) {
        self.found.errors.push(format!(
            "{}: cannot check fields generated by `{name}!`. Define deserialized types directly",
            self.file
        ));
    }

    fn reader_path(&self, path: &syn::Path) -> String {
        let name = self.names.path(path);
        if path.segments.len() < 2 {
            return name;
        }
        let mut ty = path.clone();
        let Some(last) = ty.segments.pop() else {
            return name;
        };
        let method = last.into_value().ident.unraw();
        ty.segments.pop_punct();
        let mut owner = self.types.path(&ty);
        for _ in 0..=self.types.type_alias_count() {
            let candidate = format!("{owner}::{method}");
            if self.names.reader_inputs(&candidate).is_some() {
                return candidate;
            }
            let Some(alias) = self.types.type_alias(&owner) else {
                break;
            };
            let syn::Type::Path(target) = &*alias.ty else {
                break;
            };
            let scope = owner
                .strip_suffix(&alias.ident.unraw().to_string())
                .unwrap_or_default();
            owner = self
                .types
                .definition(&owner, alias)
                .path_in(scope, &target.path);
        }
        name
    }

    fn unresolved_reader(&self, name: &str, path: &syn::Path) -> bool {
        self.names.unresolved(name)
            && (name.ends_with("::from_value")
                || path.segments.last().is_some_and(|s| {
                    s.ident.unraw() == "from_value" || s.ident.unraw() == "deserialize"
                }))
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
            let nested = self.names.nested(&item.ident);
            let outer = std::mem::replace(&mut self.names, nested);
            let nested_types = self.types.nested(&item.ident);
            let outer_types = std::mem::replace(&mut self.types, nested_types);
            self.types.collect(items.iter());
            self.names.collect(items.iter());
            let shadowed = self.shadowed_macros.clone();
            visit::visit_item_mod(self, item);
            self.shadowed_macros = shadowed;
            self.names = outer;
            self.types = outer_types;
        }
    }

    fn visit_item_fn(&mut self, item: &'ast syn::ItemFn) {
        self.function(&item.sig, &item.block);
    }

    fn visit_item_impl(&mut self, item: &'ast syn::ItemImpl) {
        let outer = self.names.self_ty.take();
        if let syn::Type::Path(ty) = &*item.self_ty {
            self.names.self_ty = Some(self.names.path(&ty.path));
        }
        visit::visit_item_impl(self, item);
        self.names.self_ty = outer;
    }

    fn visit_impl_item_fn(&mut self, item: &'ast syn::ImplItemFn) {
        if !test_only(&item.attrs) {
            self.function(&item.sig, &item.block);
        }
    }

    fn visit_pat_ident(&mut self, pat: &'ast syn::PatIdent) {
        self.streams.remove(&pat.ident.unraw().to_string());
        visit::visit_pat_ident(self, pat);
    }

    fn visit_local(&mut self, local: &'ast syn::Local) {
        let stream = local.init.as_ref().and_then(|i| self.input(&i.expr));
        visit::visit_local(self, local);
        self.bind_local(&local.pat);
        let binding = match &local.pat {
            syn::Pat::Type(typed) => &*typed.pat,
            pat => pat,
        };
        if let Some(source) = stream
            && let syn::Pat::Ident(pat) = binding
        {
            self.streams.insert(pat.ident.unraw().to_string(), source);
        }
    }

    fn visit_expr_closure(&mut self, closure: &'ast syn::ExprClosure) {
        self.scoped(|scan| {
            for pat in &closure.inputs {
                scan.bind_local(pat);
            }
            visit::visit_expr_closure(scan, closure);
        });
    }

    fn visit_arm(&mut self, arm: &'ast syn::Arm) {
        self.scoped(|scan| {
            scan.bind_local(&arm.pat);
            visit::visit_arm(scan, arm);
        });
    }

    fn visit_expr_let(&mut self, expr: &'ast syn::ExprLet) {
        self.visit_expr(&expr.expr);
        self.visit_pat(&expr.pat);
        self.bind_local(&expr.pat);
    }

    fn visit_expr_if(&mut self, expr: &'ast syn::ExprIf) {
        self.scoped(|scan| {
            scan.visit_expr(&expr.cond);
            scan.visit_block(&expr.then_branch);
        });
        if let Some((_, otherwise)) = &expr.else_branch {
            self.visit_expr(otherwise);
        }
    }

    fn visit_expr_while(&mut self, expr: &'ast syn::ExprWhile) {
        self.scoped(|scan| visit::visit_expr_while(scan, expr));
    }

    fn visit_expr_for_loop(&mut self, expr: &'ast syn::ExprForLoop) {
        self.visit_expr(&expr.expr);
        self.scoped(|scan| {
            scan.visit_pat(&expr.pat);
            scan.bind_local(&expr.pat);
            scan.visit_block(&expr.body);
        });
    }

    fn visit_block(&mut self, block: &'ast syn::Block) {
        let streams = self.streams.clone();
        let locals = self.locals.clone();
        let items = block.stmts.iter().filter_map(|s| match s {
            syn::Stmt::Item(
                i @ (Item::Use(_)
                | Item::Static(_)
                | Item::Const(_)
                | Item::Type(_)
                | Item::Fn(_)
                | Item::Mod(_)
                | Item::Impl(_)
                | Item::Trait(_)
                | Item::Struct(_)
                | Item::Enum(_)
                | Item::Union(_)),
            ) => Some(i),
            _ => None,
        });
        let outer = items
            .clone()
            .next()
            .map(|_| (self.names.clone(), self.types.clone()));
        if outer.is_some() {
            self.types.enter_block();
            self.types.collect_block(items.clone(), None);
            self.names.collect_block(items, Some(&mut self.locals));
        }
        let shadowed = self.shadowed_macros.clone();
        visit::visit_block(self, block);
        self.shadowed_macros = shadowed;
        if let Some((names, types)) = outer {
            self.names = names;
            self.types = types;
        }
        self.locals = locals;
        self.streams = streams;
    }

    fn visit_item_struct(&mut self, item: &'ast syn::ItemStruct) {
        if self.reads(&item.attrs) {
            self.fields(
                &item.ident.unraw().to_string(),
                &item.fields,
                self.names.defaults(&item.attrs),
            );
        }
    }

    fn visit_item_enum(&mut self, item: &'ast syn::ItemEnum) {
        if self.reads(&item.attrs) {
            for variant in &item.variants {
                self.fields(
                    &format!("{}::{}", item.ident.unraw(), variant.ident.unraw()),
                    &variant.fields,
                    fields::DefaultValue::Absent,
                );
            }
        }
        visit::visit_item_enum(self, item);
    }

    fn visit_item_macro(&mut self, item: &'ast syn::ItemMacro) {
        let name = self.names.path(&item.mac.path);
        if let Some(ident) = &item.ident {
            self.shadowed_macros.insert(ident.unraw().to_string());
            let tokens = item.mac.tokens.to_string();
            if !tokens.contains("struct") && !tokens.contains("enum") {
                return;
            }
            if self.file == "kofra-api-types/src/bounded.rs"
                && ident.unraw() == "distinct_list"
                && !tokens.contains("Option")
            {
                return;
            }
        } else if name == "thread_local"
            || (self.file == "kofra-api-types/src/bounded.rs" && name == "distinct_list")
        {
            return;
        }
        self.macro_fields(&name);
    }

    fn visit_stmt_macro(&mut self, item: &'ast syn::StmtMacro) {
        let builtin = !item
            .mac
            .path
            .get_ident()
            .is_some_and(|id| self.shadowed_macros.contains(&id.unraw().to_string()))
            && self.types.builtin_stringify(&item.mac.path);
        if !test_only(&item.attrs)
            && !builtin
            && syn::parse2::<syn::File>(item.mac.tokens.clone()).is_ok_and(|file| {
                file.items.iter().any(|item| {
                    let attrs = match item {
                        Item::Struct(item) => &item.attrs,
                        Item::Enum(item) => &item.attrs,
                        _ => return false,
                    };
                    !test_only(attrs) && !matches!(fields::reads(attrs, &self.types), Ok(false))
                })
            })
        {
            let spelling = item
                .mac
                .path
                .segments
                .iter()
                .map(|s| s.ident.unraw().to_string())
                .collect::<Vec<_>>()
                .join("::");
            self.macro_fields(&spelling);
        }
    }

    fn visit_expr_method_call(&mut self, call: &'ast syn::ExprMethodCall) {
        if call.method == "deserialize"
            && call.args.first().and_then(|arg| self.input(arg)).is_none()
        {
            self.found
                .errors
                .push(format!("{}: `deserialize` {UNVERIFIED}", self.file));
        }
        visit::visit_expr_method_call(self, call);
    }

    fn visit_expr_call(&mut self, call: &'ast ExprCall) {
        if let syn::Expr::Path(p) = &*call.func
            && !self.is_local(&p.path)
        {
            let name = self.reader_path(&p.path);
            if !self.unresolved_reader(&name, &p.path)
                && let Some(inputs) = self.names.reader_inputs(&name)
                && inputs.iter().all(|&index| {
                    match call.args.get(index).and_then(|arg| self.input(arg)) {
                        Some(Input::Bytes) => true,
                        Some(Input::Parameter) => {
                            !name.ends_with("serde_path_to_error::deserialize")
                        }
                        None => false,
                    }
                })
            {
                for arg in &call.args {
                    self.visit_expr(arg);
                }
                return;
            }
        }
        visit::visit_expr_call(self, call);
    }

    fn visit_expr_path(&mut self, expr: &'ast syn::ExprPath) {
        if self.is_local(&expr.path) {
            return;
        }
        let name = self.reader_path(&expr.path);
        let last = name.rsplit("::").next().unwrap_or_default();
        let why = match last {
            _ if self.unresolved_reader(&name, &expr.path) => Some(UNRESOLVED_READER),
            "from_value" if !self.names.known_value(&name) => Some(FROM_BYTES),
            _ if self.names.reader_inputs(&name).is_some() => Some(UNVERIFIED),
            "from_slice" | "from_str" | "from_reader"
                if self.file.starts_with("kofra-storage-mgmt/")
                    && self.file != "kofra-storage-mgmt/src/answer.rs"
                    && (expr
                        .path
                        .segments
                        .first()
                        .is_some_and(|s| s.ident.unraw() == "serde_json")
                        || name.split("::").any(|segment| segment == "serde_json")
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

fn scan_parsed<'ast>(
    file: &str,
    parsed: &'ast syn::File,
    mut names: Names<'ast>,
    mut types: Names<'ast>,
    found: &mut Found,
) {
    names.collect(parsed.items.iter());
    types.collect(parsed.items.iter());
    let inherited = names.inherited_stringify();
    Scan {
        file,
        found,
        names,
        types,
        shadowed_macros: inherited
            .then(|| "stringify".to_owned())
            .into_iter()
            .collect(),
        locals: HashSet::new(),
        streams: HashMap::new(),
    }
    .visit_file(parsed);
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

fn scan_crate(root: &Path, dir: &Path, found: &mut Found) -> Result<(), String> {
    let mut files = Vec::new();
    sources(dir, &mut files)?;
    files.sort();
    let mut parsed = Vec::new();
    for path in files {
        let source = fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        let file = syn::parse_file(&source).map_err(|e| format!("{}: {e}", path.display()))?;
        let relative = path.strip_prefix(dir).map_err(|e| e.to_string())?;
        let parent = relative.parent().unwrap_or(Path::new(""));
        let mut module = String::from("crate::");
        for component in parent.components() {
            module.push_str(&component.as_os_str().to_string_lossy());
            module.push_str("::");
        }
        let stem = relative.file_stem().unwrap_or_default().to_string_lossy();
        if stem != "mod"
            && !(parent.as_os_str().is_empty() && matches!(stem.as_ref(), "lib" | "main"))
        {
            module.push_str(&stem);
            module.push_str("::");
        }
        let relative = path.strip_prefix(root).map_err(|e| e.to_string())?;
        let name = relative.strip_prefix("crates").unwrap_or(relative);
        parsed.push((module, name.to_string_lossy().into_owned(), file));
    }
    // An inline production module can share a name with an external test
    // file. Its children are live even though that file must not supply names.
    #[derive(Default)]
    struct Module {
        production: bool,
        external: bool,
    }
    fn declarations(module: &str, items: &[Item], children: &mut HashMap<String, Module>) {
        for item in items {
            if let Item::Mod(child) = item {
                let key = format!("{module}{}::", child.ident.unraw());
                let state = children.entry(key.clone()).or_default();
                if test_only(&child.attrs) {
                    continue;
                }
                state.production = true;
                if let Some((_, items)) = &child.content {
                    declarations(&key, items, children);
                } else {
                    state.external = true;
                }
            }
        }
    }
    // Visit parents before either child.rs or child/mod.rs. Keep undeclared
    // files in scope because module declarations can be generated by macros.
    parsed.sort_by_key(|(module, _, _)| module.len());
    let mut children = HashMap::<String, Module>::new();
    parsed.retain(|(module, _, file)| {
        if children.iter().any(|(prefix, state)| {
            if prefix == module {
                !state.external
            } else {
                !state.production && module.starts_with(prefix)
            }
        }) {
            return false;
        }
        declarations(module, &file.items, &mut children);
        true
    });
    let mut index = Names::default();
    let mut types = Names::field_types();
    let modules = parsed
        .iter()
        .map(|(module, _, file)| (module.as_str(), file.items.iter()));
    index.collect_modules(modules.clone());
    types.collect_modules(modules);
    for (module, name, file) in &parsed {
        scan_parsed(
            name,
            file,
            Names::with_index(&index, module),
            Names::with_index(&types, module),
            found,
        );
    }
    Ok(())
}

pub fn problems(root: &Path) -> Result<Vec<String>, String> {
    let mut found = Found::default();
    for dir in SCANNED {
        scan_crate(root, &root.join(dir), &mut found)?;
    }
    Ok(judge(found, BARE))
}

#[cfg(test)]
mod tests {
    use super::*;

    mod regressions {
        include!("absent/regressions.rs");
    }

    pub(super) fn scan(file: &str, source: &str, found: &mut Found) -> Result<(), String> {
        let parsed = syn::parse_file(source).map_err(|e| format!("{file}: {e}"))?;
        scan_parsed(file, &parsed, Names::default(), Names::field_types(), found);
        Ok(())
    }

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
