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

fn args(meta: &Meta) -> impl Iterator<Item = Meta> {
    let list = meta
        .require_list()
        .and_then(|list| list.parse_args_with(Punctuated::<Meta, Token![,]>::parse_terminated));
    list.into_iter().flatten()
}

fn derives(meta: &Meta, names: &Names) -> bool {
    if meta.path().is_ident("cfg_attr") {
        return args(meta).skip(1).any(|a| derives(&a, names));
    }
    meta.path().is_ident("derive")
        && args(meta).any(|a| names.path(a.path()).ends_with("Deserialize"))
}

pub(super) fn reads(attrs: &[Attribute], names: &Names) -> bool {
    attrs.iter().any(|a| derives(&a.meta, names))
}

fn serde(attrs: &[Attribute]) -> impl Iterator<Item = Meta> {
    attrs
        .iter()
        .filter(|a| a.path().is_ident("serde"))
        .flat_map(|a| args(&a.meta))
}

pub(super) fn defaults(attrs: &[Attribute]) -> bool {
    serde(attrs).any(|m| m.path().is_ident("default"))
}

impl Names<'_> {
    fn optional(&self, ty: &Type, depth: usize) -> Option<bool> {
        if depth > self.types.len() {
            return None;
        }
        let path = match ty {
            Type::Paren(p) => return self.optional(&p.elem, depth),
            Type::Group(g) => return self.optional(&g.elem, depth),
            Type::Macro(_) => return None,
            Type::Path(p) => &p.path,
            _ => return Some(false),
        };
        let name = self.path(path);
        let last = name.rsplit("::").next()?;
        match last {
            "Option" => Some(true),
            "Box" => {
                let PathArguments::AngleBracketed(args) = &path.segments.last()?.arguments else {
                    return None;
                };
                let GenericArgument::Type(inner) = args.args.first()? else {
                    return None;
                };
                self.optional(inner, depth)
            }
            _ => match self.types.get(last) {
                Some(target) => self.optional(target, depth + 1),
                None => Some(false),
            },
        }
    }

    pub(super) fn reading(&self, field: &Field, container_default: bool) -> Reading {
        match self.optional(&field.ty, 0) {
            Some(false) => return Reading::Other,
            None => return Reading::Unknown,
            Some(true) => {}
        }
        for attr in serde(&field.attrs) {
            let Meta::NameValue(pair) = attr else {
                continue;
            };
            if pair.path.is_ident("with") {
                return Reading::Explicit;
            }
            if !pair.path.is_ident("deserialize_with") {
                continue;
            }
            let Expr::Lit(expr) = pair.value else {
                return Reading::Unknown;
            };
            let Lit::Str(value) = expr.lit else {
                return Reading::Unknown;
            };
            let Ok(path) = value.parse::<syn::Path>() else {
                return Reading::Unknown;
            };
            if self.path(&path).ends_with("Option::deserialize")
                && (container_default || defaults(&field.attrs))
            {
                return Reading::DefaultNullable;
            }
            return Reading::Explicit;
        }
        Reading::Bare
    }
}
