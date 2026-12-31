use std::collections::{HashMap, HashSet};

use syn::{Item, ItemFn, ItemType, Path, UseTree};

#[derive(Default, Clone)]
pub(super) struct Names<'a> {
    imports: HashMap<String, String>,
    pub(super) types: HashMap<String, &'a ItemType>,
    pub(super) nominal_types: HashSet<String>,
    pub(super) functions: HashMap<String, &'a ItemFn>,
    readers: HashMap<String, Vec<usize>>,
    pub(super) self_ty: Option<String>,
    module: String,
}

impl<'a> Names<'a> {
    pub(super) fn collect(&mut self, items: impl Iterator<Item = &'a Item>) {
        self.collect_in("", items);
    }

    pub(super) fn scope_parent_types(&mut self, child: &syn::Ident) {
        if self.module.is_empty() {
            let root_aliases: Vec<_> = self
                .types
                .iter()
                .map(|(name, alias)| (format!("crate::{name}"), *alias))
                .collect();
            let root_nominals: Vec<_> = self
                .nominal_types
                .iter()
                .map(|name| format!("crate::{name}"))
                .collect();
            let root_imports: Vec<_> = self
                .imports
                .iter()
                .map(|(name, target)| (format!("crate::{name}"), target.clone()))
                .collect();
            let root_functions: Vec<_> = self
                .functions
                .iter()
                .map(|(name, function)| (format!("crate::{name}"), *function))
                .collect();
            self.types.extend(root_aliases);
            self.nominal_types.extend(root_nominals);
            self.imports.extend(root_imports);
            self.functions.extend(root_functions);
        }
        self.module.push_str(&format!("{child}::"));
        let parent_name = |name: String| {
            if name.starts_with("crate::") {
                name
            } else {
                format!("super::{name}")
            }
        };
        self.types = std::mem::take(&mut self.types)
            .into_iter()
            .map(|(name, alias)| (parent_name(name), alias))
            .collect();
        self.nominal_types = std::mem::take(&mut self.nominal_types)
            .into_iter()
            .map(parent_name)
            .collect();
        self.functions = std::mem::take(&mut self.functions)
            .into_iter()
            .map(|(name, function)| (parent_name(name), function))
            .collect();
        self.imports = std::mem::take(&mut self.imports)
            .into_iter()
            .map(|(name, target)| (parent_name(name), target))
            .collect();
    }

    pub(super) fn defining_module(&self, owner: &str) -> String {
        if !owner.starts_with("super::") {
            return owner.to_owned();
        }
        let mut module = self.module.as_str();
        let mut remaining = owner;
        while let Some(rest) = remaining.strip_prefix("super::") {
            remaining = rest;
            module = module
                .trim_end_matches("::")
                .rfind("::")
                .map_or("", |separator| &module[..separator + 2]);
        }
        format!("crate::{module}{remaining}")
    }

    fn qualified_item(&self, name: &str) -> bool {
        (name.starts_with("crate::") || name.starts_with("super::"))
            && (self.types.contains_key(name)
                || self.nominal_types.contains(name)
                || self.functions.contains_key(name))
    }

    fn collect_in(&mut self, prefix: &str, items: impl Iterator<Item = &'a Item>) {
        let mut uses = Vec::new();
        let mut impls = Vec::new();
        for item in items {
            match item {
                Item::Type(t) if !super::test_only(&t.attrs) => {
                    self.types.insert(format!("{prefix}{}", t.ident), t);
                }
                Item::Struct(t) if !super::test_only(&t.attrs) => {
                    self.nominal_types.insert(format!("{prefix}{}", t.ident));
                }
                Item::Enum(t) if !super::test_only(&t.attrs) => {
                    self.nominal_types.insert(format!("{prefix}{}", t.ident));
                }
                Item::Fn(f) if !super::test_only(&f.attrs) => {
                    self.functions.insert(format!("{prefix}{}", f.sig.ident), f);
                    self.reader(prefix, &f.sig);
                }
                Item::Impl(i) if !super::test_only(&i.attrs) => impls.push(i),
                Item::Mod(m) if !super::test_only(&m.attrs) => {
                    if let Some((_, items)) = &m.content {
                        self.collect_in(&format!("{prefix}{}::", m.ident), items.iter());
                    }
                }
                Item::Use(u) if !super::test_only(&u.attrs) => {
                    let root = if u.leading_colon.is_some() { "::" } else { "" };
                    uses.push((root, &u.tree));
                }
                _ => {}
            }
        }
        for (root, tree) in uses {
            self.import(prefix, root.to_owned(), tree);
        }
        for i in impls {
            if let syn::Type::Path(ty) = &*i.self_ty {
                let name = self.path_in(prefix, &ty.path);
                let owner = if ty.path.is_ident(name.as_str()) {
                    format!("{prefix}{name}::")
                } else {
                    format!("{name}::")
                };
                for item in &i.items {
                    if let syn::ImplItem::Fn(f) = item
                        && !super::test_only(&f.attrs)
                    {
                        self.reader(&owner, &f.sig);
                    }
                }
            }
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
            .get(name)
            .or_else(|| self.readers.get(local(name)))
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
            UseTree::Name(n) => self.bind(module, prefix, &n.ident, None),
            UseTree::Rename(r) => self.bind(module, prefix, &r.ident, Some(&r.rename)),
            UseTree::Glob(_) => {
                if matches!(prefix.as_str(), "serde_json::" | "::serde_json::") {
                    self.imports
                        .entry(format!("{module}from_value"))
                        .or_insert_with(|| format!("{prefix}from_value"));
                }
                let imported_bindings: Vec<_> = self
                    .imports
                    .keys()
                    .filter(|name| name.starts_with(&prefix))
                    .cloned()
                    .collect();
                for name in self
                    .types
                    .keys()
                    .chain(&self.nominal_types)
                    .chain(self.functions.keys())
                    .chain(&imported_bindings)
                {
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

    fn bind(
        &mut self,
        module: &str,
        prefix: String,
        ident: &syn::Ident,
        rename: Option<&syn::Ident>,
    ) {
        let target = if ident == "self" {
            prefix.trim_end_matches("::").to_owned()
        } else {
            format!("{prefix}{ident}")
        };
        let binding = rename
            .map(ToString::to_string)
            .unwrap_or_else(|| target.rsplit("::").next().unwrap_or_default().to_owned());
        self.imports.insert(format!("{module}{binding}"), target);
    }

    pub(super) fn path(&self, path: &Path) -> String {
        self.path_in("", path).trim_start_matches("::").to_owned()
    }

    pub(super) fn path_in(&self, module: &str, path: &Path) -> String {
        let mut name = path
            .segments
            .iter()
            .map(|s| s.ident.to_string())
            .collect::<Vec<_>>()
            .join("::");
        if path.leading_colon.is_some() {
            return format!("::{name}");
        }
        for _ in 0..=self.imports.len() {
            if name.starts_with("::") || self.qualified_item(&name) {
                return name;
            }
            if name.starts_with("super::") || name.starts_with("crate::") {
                let binding = std::iter::once(name.len())
                    .chain(name.rmatch_indices("::").map(|(index, _)| index))
                    .find_map(|end| {
                        let binding = &name[..end];
                        let target = self.imports.get(binding).or_else(|| {
                            if self.module.is_empty() {
                                self.imports.get(binding.strip_prefix("crate::")?)
                            } else {
                                None
                            }
                        });
                        target.map(|target| (end, target))
                    });
                let Some((end, target)) = binding else { break };
                let resolved = format!("{target}{}", &name[end..]);
                if resolved == name {
                    break;
                }
                name = resolved;
                continue;
            }
            let relative = local(&name);
            let first = relative.split("::").next().unwrap_or_default();
            let target = if first == "Self" {
                self.self_ty.as_ref()
            } else {
                self.imports.get(&format!("{module}{first}"))
            };
            let Some(target) = target else { break };
            let qualified_import = (target.starts_with("super::") || target.starts_with("crate::"))
                && self.imports.contains_key(target);
            if local(target) == first && !qualified_import {
                if relative == first && self.qualified_item(target) {
                    return target.clone();
                }
                break;
            }
            name = format!("{target}{}", &relative[first.len()..]);
        }
        let scoped = format!("{module}{}", name.trim_start_matches("self::"));
        if !module.is_empty()
            && (self.types.contains_key(&scoped) || self.nominal_types.contains(&scoped))
        {
            return scoped;
        }
        local(&name).to_owned()
    }

    // A rename can hide the spelling that would normally trigger a check.
    // Callers check any targets they can identify before falling back to this.
    pub(super) fn renamed_to(path: &Path, resolved: &str, spelling: &str) -> bool {
        path.segments.last().is_some_and(|s| s.ident == spelling)
            && resolved.rsplit("::").next() != Some(spelling)
    }
}

fn local(name: &str) -> &str {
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
            && match &*arg.ty {
                syn::Type::Path(ty) => types.iter().any(|t| ty.path.is_ident(*t)),
                // Only path calls have a receiver-independent entry in readers.
                syn::Type::ImplTrait(ty) if sig.receiver().is_none() => {
                    ty.bounds.iter().any(deserializer)
                }
                _ => false,
            }
        {
            inputs.push((i, pat.ident.to_string()));
        }
    }

    inputs
}
