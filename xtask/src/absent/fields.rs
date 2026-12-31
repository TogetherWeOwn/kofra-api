use std::collections::HashMap;

use syn::{
    Attribute, Expr, Field, GenericArgument, Lit, Meta, PathArguments, Token, Type,
    punctuated::Punctuated,
};

use super::Names;

pub(super) enum Reading {
    Other,
    Bare,
    Explicit,
    DefaultNullable,
    Unknown,
}

#[derive(Clone, Copy, PartialEq)]
pub(super) enum DefaultValue {
    Absent,
    None,
    Some,
    Unknown,
}

fn args(meta: &Meta) -> impl Iterator<Item = Meta> {
    let list = meta
        .require_list()
        .and_then(|list| list.parse_args_with(Punctuated::<Meta, Token![,]>::parse_terminated));
    list.into_iter().flatten()
}

// Evaluate with test=false. Features and target predicates can go either way.
fn production(meta: &Meta) -> Option<bool> {
    let path = meta.path();
    if path.is_ident("test") {
        return Some(false);
    }
    if path.is_ident("not") {
        return production(&args(meta).next()?).map(|v| !v);
    }
    let all = path.is_ident("all");
    if !all && !path.is_ident("any") {
        return None;
    }
    let mut result = Some(all);
    for child in args(meta) {
        match production(&child) {
            Some(value) if value != all => return Some(value),
            None => result = None,
            _ => {}
        }
    }
    result
}

pub(super) fn test_only(attrs: &[Attribute]) -> bool {
    attrs.iter().any(|a| {
        a.path().is_ident("test")
            || (a.path().is_ident("cfg")
                && a.parse_args::<Meta>()
                    .is_ok_and(|m| production(&m) == Some(false)))
    })
}

fn possible<T>(meta: &Meta, inspect: &impl Fn(&Meta) -> Option<T>) -> Option<T> {
    if !meta.path().is_ident("cfg_attr") {
        return inspect(meta);
    }
    let mut parts = args(meta);
    if production(&parts.next()?) == Some(false) {
        return None;
    }
    parts.find_map(|m| possible(&m, inspect))
}

pub(super) fn reads(attrs: &[Attribute], names: &Names) -> Result<bool, String> {
    let mut reads = false;
    for attr in attrs {
        if let Some(name) = possible(&attr.meta, &|m| {
            if !m.path().is_ident("derive") {
                return None;
            }
            for derive in args(m) {
                let path = derive.path();
                let name = names.path(path);
                if Names::renamed_to(path, &name, "Deserialize")
                    && !matches!(
                        name.as_str(),
                        "serde::Serialize"
                            | "serde_derive::Serialize"
                            | "std::fmt::Debug"
                            | "core::fmt::Debug"
                    )
                {
                    return Some(name);
                }
            }
            None
        }) {
            return Err(name);
        }
        reads |= possible(&attr.meta, &|m| {
            (m.path().is_ident("derive")
                && args(m).any(|a| names.path(a.path()).ends_with("Deserialize")))
            .then_some(())
        })
        .is_some();
    }
    Ok(reads)
}

fn serde(attrs: &[Attribute]) -> impl Iterator<Item = Meta> {
    attrs
        .iter()
        .filter(|a| a.path().is_ident("serde"))
        .flat_map(|a| args(&a.meta))
}

fn string_path(value: &Expr) -> Option<syn::Path> {
    let Expr::Lit(expr) = value else { return None };
    let Lit::Str(value) = &expr.lit else {
        return None;
    };
    value.parse().ok()
}

impl Names<'_> {
    fn custom_default(&self, value: &Expr) -> DefaultValue {
        let Some(path) = string_path(value) else {
            return DefaultValue::Unknown;
        };
        let Some(f) = self.functions.get(&self.path(&path)) else {
            return DefaultValue::Unknown;
        };
        match f.block.stmts.as_slice() {
            [syn::Stmt::Expr(Expr::Call(c), None)] if matches!(&*c.func, Expr::Path(p) if p.path.is_ident("Some")) => {
                DefaultValue::Some
            }
            [syn::Stmt::Expr(Expr::Path(p), None)] if p.path.is_ident("None") => DefaultValue::None,
            _ => DefaultValue::Unknown,
        }
    }

    pub(super) fn defaults(&self, attrs: &[Attribute]) -> DefaultValue {
        let inspect = |m: &Meta| {
            if !m.path().is_ident("serde") {
                return None;
            }
            args(m).find_map(|arg| match arg {
                Meta::Path(p) if p.is_ident("default") => Some(DefaultValue::None),
                Meta::NameValue(pair) if pair.path.is_ident("default") => {
                    Some(self.custom_default(&pair.value))
                }
                _ => None,
            })
        };
        let mut result = DefaultValue::Absent;
        for attr in attrs {
            if let Some(value) = possible(&attr.meta, &inspect) {
                if value != DefaultValue::Some {
                    return value;
                }
                result = value;
            }
        }
        result
    }

    fn optional(
        &self,
        ty: &Type,
        module: &str,
        depth: usize,
        params: &HashMap<String, Option<bool>>,
    ) -> Option<bool> {
        if depth > self.types.len() {
            return None;
        }
        let path = match ty {
            Type::Paren(p) => return self.optional(&p.elem, module, depth, params),
            Type::Group(g) => return self.optional(&g.elem, module, depth, params),
            Type::Macro(_) => return None,
            Type::Path(p) => &p.path,
            _ => return Some(false),
        };
        if let Some(id) = path.get_ident()
            && let Some(result) = params.get(&id.to_string())
        {
            return *result;
        }
        let mut arguments = match &path.segments.last()?.arguments {
            PathArguments::AngleBracketed(args) => Some(args.args.iter()),
            _ => None,
        }
        .into_iter()
        .flatten()
        .filter_map(|arg| match arg {
            GenericArgument::Type(t) => Some(t),
            _ => None,
        });
        // An absolute path starts in the extern prelude, even if a local module has the same name.
        if path.leading_colon.is_some() {
            let absolute = self.path_in("", path);
            match absolute.as_str() {
                "std::option::Option" | "core::option::Option" => return Some(true),
                "std::boxed::Box" | "alloc::boxed::Box" | "std::sync::Arc" | "alloc::sync::Arc" => {
                    return self.optional(arguments.next()?, module, depth, params);
                }
                _ => {}
            }
        }
        let name = self.path_in(module, path);
        // A fallback name in a parent alias cannot refer to a type in the caller's module.
        let in_defining_scope = (!module.starts_with("crate::") && !module.starts_with("super::"))
            || name.starts_with("crate::")
            || name.starts_with("super::");
        if in_defining_scope && let Some(alias) = self.types.get(&name) {
            let mut bindings = HashMap::new();
            for param in alias.generics.type_params() {
                let actual = arguments.next().or(param.default.as_ref())?;
                bindings.insert(
                    param.ident.to_string(),
                    self.optional(actual, module, depth + 1, params),
                );
            }
            let owner = name
                .strip_suffix(&alias.ident.to_string())
                .unwrap_or_default();
            return self.optional(
                &alias.ty,
                &self.defining_module(owner),
                depth + 1,
                &bindings,
            );
        }
        if in_defining_scope && self.nominal_types.contains(&name) {
            return Some(false);
        }
        match name.as_str() {
            "std::sync::Arc" | "alloc::sync::Arc" => {
                self.optional(arguments.next()?, module, depth, params)
            }
            _ => match name.rsplit("::").next()? {
                "Option" => Some(true),
                "Box" => self.optional(arguments.next()?, module, depth, params),
                _ if Names::renamed_to(path, &name, "Option") => None,
                _ => Some(false),
            },
        }
    }

    pub(super) fn reading(&self, field: &Field, container_default: DefaultValue) -> Reading {
        match self.optional(&field.ty, "", 0, &HashMap::new()) {
            Some(false) => return Reading::Other,
            None => return Reading::Unknown,
            Some(true) => {}
        }
        for attr in serde(&field.attrs) {
            let Meta::NameValue(pair) = attr else {
                continue;
            };
            let module = pair.path.is_ident("with");
            if !module && !pair.path.is_ident("deserialize_with") {
                continue;
            }
            let Some(mut path) = string_path(&pair.value) else {
                return Reading::Unknown;
            };
            if module {
                path.segments.push(syn::parse_quote!(deserialize));
            }
            let reader = self.path(&path);
            if let Some(owner) = reader.strip_suffix("::deserialize")
                && (matches!(owner.rsplit("::").next(), Some("Option" | "Deserialize"))
                    || self.types.contains_key(owner))
            {
                let mut default = self.defaults(&field.attrs);
                if default == DefaultValue::Absent {
                    default = container_default;
                }
                return match default {
                    DefaultValue::None => Reading::DefaultNullable,
                    DefaultValue::Unknown => Reading::Unknown,
                    _ => Reading::Explicit,
                };
            }
            return Reading::Explicit;
        }
        Reading::Bare
    }
}
