use std::collections::HashMap;

use syn::{Item, ItemFn, ItemType, Path, UseTree};

#[derive(Default, Clone)]
pub(super) struct Names<'a> {
    imports: HashMap<String, String>,
    pub(super) types: HashMap<String, &'a ItemType>,
    pub(super) functions: HashMap<String, &'a ItemFn>,
    readers: HashMap<String, Vec<usize>>,
}

impl<'a> Names<'a> {
    pub(super) fn collect(&mut self, items: impl Iterator<Item = &'a Item>) {
        let mut uses = Vec::new();
        for item in items {
            self.declare("", item);
            if let Item::Use(u) = item
                && !super::test_only(&u.attrs)
            {
                uses.push(&u.tree);
            }
        }
        for tree in uses {
            self.import(String::new(), tree);
        }
    }

    fn declare(&mut self, prefix: &str, item: &'a Item) {
        match item {
            Item::Type(t) if !super::test_only(&t.attrs) => {
                self.types.insert(format!("{prefix}{}", t.ident), t);
            }
            Item::Fn(f) if !super::test_only(&f.attrs) => {
                let name = format!("{prefix}{}", f.sig.ident);
                self.functions.insert(name.clone(), f);
                let inputs: Vec<_> = deserializer_inputs(&f.sig)
                    .into_iter()
                    .map(|(i, _)| i)
                    .collect();
                if !inputs.is_empty() {
                    self.readers.insert(name, inputs);
                }
            }
            Item::Mod(m) if !super::test_only(&m.attrs) => {
                if let Some((_, items)) = &m.content {
                    let prefix = format!("{prefix}{}::", m.ident);
                    for item in items {
                        self.declare(&prefix, item);
                    }
                }
            }
            _ => {}
        }
    }

    pub(super) fn reader_inputs(&self, name: &str) -> Option<&[usize]> {
        if name.rsplit("::").next() == Some("deserialize") {
            return Some(&[0]);
        }
        self.readers.get(name).map(Vec::as_slice)
    }

    fn import(&mut self, prefix: String, tree: &UseTree) {
        match tree {
            UseTree::Path(p) => self.import(format!("{prefix}{}::", p.ident), &p.tree),
            UseTree::Group(g) => {
                for item in &g.items {
                    self.import(prefix.clone(), item);
                }
            }
            UseTree::Rename(r) => {
                let path = if r.ident == "self" {
                    prefix.trim_end_matches("::").to_owned()
                } else {
                    format!("{prefix}{}", r.ident)
                };
                self.imports.insert(r.rename.to_string(), path);
            }
            UseTree::Name(n) => {
                self.imports
                    .insert(n.ident.to_string(), format!("{prefix}{}", n.ident));
            }
            UseTree::Glob(_) => {
                for name in self.types.keys().chain(self.functions.keys()) {
                    if let Some(local) = name.strip_prefix(&prefix)
                        && !local.contains("::")
                    {
                        self.imports
                            .entry(local.to_owned())
                            .or_insert_with(|| name.clone());
                    }
                }
            }
        }
    }

    pub(super) fn path(&self, path: &Path) -> String {
        let mut parts = path.segments.iter().map(|s| s.ident.to_string());
        let Some(mut name) = parts.next() else {
            return String::new();
        };
        if path.leading_colon.is_none() {
            for _ in 0..self.imports.len() {
                let first = name.split("::").next().unwrap_or_default();
                let Some(import) = self.imports.get(first) else {
                    break;
                };
                let end = first.len();
                name.replace_range(..end, import);
            }
        }
        for part in parts {
            name.push_str("::");
            name.push_str(&part);
        }
        name
    }
}

pub(super) fn deserializer_inputs(sig: &syn::Signature) -> Vec<(usize, String)> {
    let mut inputs = Vec::new();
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
    for (i, arg) in sig.inputs.iter().enumerate() {
        if let syn::FnArg::Typed(arg) = arg
            && let syn::Pat::Ident(pat) = &*arg.pat
            && let syn::Type::Path(ty) = &*arg.ty
            && types.iter().any(|t| ty.path.is_ident(*t))
        {
            inputs.push((i, pat.ident.to_string()));
        }
    }

    inputs
}
