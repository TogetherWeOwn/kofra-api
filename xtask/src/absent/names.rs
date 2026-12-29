use std::collections::HashMap;

use syn::{Item, ItemFn, ItemType, Path, UseTree};

#[derive(Default, Clone)]
pub(super) struct Names<'a> {
    imports: HashMap<String, String>,
    pub(super) types: HashMap<String, &'a ItemType>,
    pub(super) functions: HashMap<String, &'a ItemFn>,
    readers: HashMap<String, Vec<usize>>,
    pub(super) self_ty: Option<String>,
}

impl<'a> Names<'a> {
    pub(super) fn collect(&mut self, items: impl Iterator<Item = &'a Item>) {
        self.collect_in("", items);
    }

    fn collect_in(&mut self, prefix: &str, items: impl Iterator<Item = &'a Item>) {
        let mut uses = Vec::new();
        for item in items {
            match item {
                Item::Type(t) if !super::test_only(&t.attrs) => {
                    self.types.insert(format!("{prefix}{}", t.ident), t);
                }
                Item::Fn(f) if !super::test_only(&f.attrs) => {
                    self.functions.insert(format!("{prefix}{}", f.sig.ident), f);
                    self.reader(prefix, &f.sig);
                }
                Item::Impl(i) if !super::test_only(&i.attrs) => {
                    if let syn::Type::Path(ty) = &*i.self_ty {
                        let owner = format!("{prefix}{}::", self.path(&ty.path));
                        for item in &i.items {
                            if let syn::ImplItem::Fn(f) = item
                                && !super::test_only(&f.attrs)
                            {
                                self.reader(&owner, &f.sig);
                            }
                        }
                    }
                }
                Item::Mod(m) if !super::test_only(&m.attrs) => {
                    if let Some((_, items)) = &m.content {
                        self.collect_in(&format!("{prefix}{}::", m.ident), items.iter());
                    }
                }
                Item::Use(u) if !super::test_only(&u.attrs) => uses.push(&u.tree),
                _ => {}
            }
        }
        for tree in uses {
            self.import(prefix, String::new(), tree);
        }
    }

    fn reader(&mut self, prefix: &str, sig: &syn::Signature) {
        let inputs: Vec<_> = deserializer_inputs(sig)
            .into_iter()
            .map(|(i, _)| i)
            .collect();
        if !inputs.is_empty() {
            self.readers
                .insert(format!("{prefix}{}", sig.ident), inputs);
        }
    }

    pub(super) fn reader_inputs(&self, name: &str) -> Option<&[usize]> {
        self.readers
            .get(local(name))
            .map(Vec::as_slice)
            .or_else(|| (name.rsplit("::").next() == Some("deserialize")).then_some(&[0]))
    }

    fn import(&mut self, module: &str, prefix: String, tree: &UseTree) {
        match tree {
            UseTree::Path(p) => self.import(module, format!("{prefix}{}::", p.ident), &p.tree),
            UseTree::Group(g) => {
                for item in &g.items {
                    self.import(module, prefix.clone(), item);
                }
            }
            UseTree::Rename(r) => {
                let path = if r.ident == "self" {
                    prefix.trim_end_matches("::").to_owned()
                } else {
                    format!("{prefix}{}", r.ident)
                };
                self.imports.insert(format!("{module}{}", r.rename), path);
            }
            UseTree::Name(n) => {
                self.imports.insert(
                    format!("{module}{}", n.ident),
                    format!("{prefix}{}", n.ident),
                );
            }
            UseTree::Glob(_) => {
                for name in self.types.keys().chain(self.functions.keys()) {
                    if let Some(local) = name.strip_prefix(&prefix)
                        && !local.contains("::")
                    {
                        self.imports
                            .entry(format!("{module}{local}"))
                            .or_insert_with(|| name.clone());
                    }
                }
            }
        }
    }

    pub(super) fn path(&self, path: &Path) -> String {
        self.path_in("", path)
    }

    pub(super) fn path_in(&self, module: &str, path: &Path) -> String {
        let mut parts = path.segments.iter().map(|s| s.ident.to_string());
        let Some(mut name) = parts.next() else {
            return String::new();
        };
        if name == "Self"
            && let Some(owner) = &self.self_ty
        {
            name.clone_from(owner);
        } else if path.leading_colon.is_none() {
            for _ in 0..self.imports.len() {
                let first = name.split("::").next().unwrap_or_default();
                let Some(import) = self.imports.get(&format!("{module}{first}")) else {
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
        let scoped = format!("{module}{}", name.trim_start_matches("self::"));
        if !module.is_empty() && self.types.contains_key(&scoped) {
            return scoped;
        }
        name
    }
}

pub(super) fn local(name: &str) -> &str {
    name.trim_start_matches("self::")
        .trim_start_matches("super::")
        .trim_start_matches("crate::")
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
