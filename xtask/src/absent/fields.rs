use std::collections::HashMap;

use syn::ext::IdentExt;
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

fn attr_name(path: &syn::Path, name: &str) -> bool {
    path.get_ident().is_some_and(|id| id.unraw() == name)
}

// Evaluate with test=false. Features and target predicates can go either way.
fn production(meta: &Meta) -> Option<bool> {
    let path = meta.path();
    if attr_name(path, "test") {
        return Some(false);
    }
    if attr_name(path, "not") {
        return production(&args(meta).next()?).map(|v| !v);
    }
    let all = attr_name(path, "all");
    if !all && !attr_name(path, "any") {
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
        attr_name(a.path(), "test")
            || (attr_name(a.path(), "cfg")
                && a.parse_args::<Meta>()
                    .is_ok_and(|m| production(&m) == Some(false)))
    })
}

fn possible<T>(meta: &Meta, inspect: &impl Fn(&Meta) -> Option<T>) -> Option<T> {
    if !attr_name(meta.path(), "cfg_attr") {
        return inspect(meta);
    }
    let mut parts = args(meta);
    if production(&parts.next()?) == Some(false) {
        return None;
    }
    parts.find_map(|m| possible(&m, inspect))
}

pub(super) fn reads(attrs: &[Attribute], names: &Names) -> Result<bool, String> {
    attrs
        .iter()
        .find_map(|attr| {
            possible(&attr.meta, &|m| {
                if !m.path().is_ident("derive") {
                    return None;
                }
                args(m).find_map(|derive| {
                    let path = derive.path();
                    if let Some(reads) = names.derive(path) {
                        return reads.then_some(Ok(true));
                    }
                    let name = names.path(path);
                    let spelled = path
                        .segments
                        .last()
                        .is_some_and(|s| s.ident.unraw() == "Deserialize");
                    if names.unresolved(&name) && spelled {
                        Some(Err(name))
                    } else {
                        (name.rsplit("::").next() == Some("Deserialize")).then_some(Ok(true))
                    }
                })
            })
        })
        .unwrap_or(Ok(false))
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

pub(super) fn option(name: &str) -> bool {
    matches!(
        name,
        "Option" | "std::option::Option" | "core::option::Option"
    ) || prelude_item(name, "::Option")
}

fn prelude_item(name: &str, suffix: &str) -> bool {
    name.strip_prefix("std::prelude::")
        .or_else(|| name.strip_prefix("core::prelude::"))
        .and_then(|path| path.strip_suffix(suffix))
        .is_some_and(|edition| {
            matches!(
                edition,
                "v1" | "rust_2015" | "rust_2018" | "rust_2021" | "rust_2024"
            )
        })
}

pub(super) fn transparent_wrapper(name: &str) -> bool {
    matches!(
        name,
        "Box"
            | "std::boxed::Box"
            | "alloc::boxed::Box"
            | "Arc"
            | "std::sync::Arc"
            | "alloc::sync::Arc"
    ) || prelude_item(name, "::Box")
}

impl Names<'_> {
    fn custom_default(&self, value: &Expr) -> DefaultValue {
        let Some(path) = string_path(value) else {
            return DefaultValue::Unknown;
        };
        let Some(f) = self.function(&self.path(&path)) else {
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
        if depth > self.type_alias_count() {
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
            && let Some(result) = params.get(&id.unraw().to_string())
        {
            return *result;
        }
        let name = self.path_in(module, path);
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
        if let Some(alias) = self.type_alias(&name) {
            let definition = self.definition(&name, alias);
            let owner = name
                .strip_suffix(&alias.ident.unraw().to_string())
                .unwrap_or_default();
            let mut bindings = HashMap::new();
            for param in alias.generics.type_params() {
                let result = if let Some(actual) = arguments.next() {
                    self.optional(actual, module, depth + 1, params)
                } else {
                    definition.optional(param.default.as_ref()?, owner, depth + 1, &bindings)
                };
                bindings.insert(param.ident.unraw().to_string(), result);
            }
            return definition.optional(&alias.ty, owner, depth + 1, &bindings);
        }
        if self.declared(&name) {
            return Some(false);
        }
        match name.as_str() {
            _ if option(&name) => Some(true),
            _ if transparent_wrapper(&name) => {
                self.optional(arguments.next()?, module, depth, params)
            }
            _ if self.unresolved(&name)
                && (name.ends_with("::Option")
                    || path
                        .segments
                        .last()
                        .is_some_and(|s| s.ident.unraw() == "Option")) =>
            {
                None
            }
            _ => Some(false),
        }
    }

    pub(super) fn reading(
        &self,
        types: &Self,
        field: &Field,
        container_default: DefaultValue,
    ) -> Reading {
        match types.optional(&field.ty, "", 0, &HashMap::new()) {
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
            let reader = types.path(&path);
            if let Some(owner) = reader.strip_suffix("::deserialize")
                && (types.type_alias(owner).is_some()
                    || (!types.declared(owner)
                        && (option(owner)
                            || transparent_wrapper(owner)
                            || matches!(
                                owner,
                                "Deserialize" | "serde::Deserialize" | "serde::de::Deserialize"
                            ))))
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
