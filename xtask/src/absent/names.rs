use std::collections::{HashMap, HashSet};

use syn::{Item, ItemFn, ItemType, Path, UseTree, Visibility};

#[derive(Default, Clone)]
pub(super) struct Names<'a> {
    types_only: bool,
    imports: HashMap<String, String>,
    types: HashMap<String, &'a ItemType>,
    functions: HashMap<String, &'a ItemFn>,
    declared: HashSet<String>,
    exported: HashSet<String>,
    readers: HashMap<String, Vec<usize>>,
    pub(super) self_ty: Option<String>,
    index: Option<&'a Names<'a>>,
    module: String,
}

impl<'a> Names<'a> {
    // A value named Option must not shadow a field type, even through globs.
    pub(super) fn field_types() -> Self {
        Self {
            types_only: true,
            ..Self::default()
        }
    }

    pub(super) fn with_index(index: &'a Self, module: &str) -> Self {
        Self {
            types_only: index.types_only,
            index: Some(index),
            module: module.to_owned(),
            ..Self::default()
        }
    }

    pub(super) fn nested(&self, ident: &syn::Ident) -> Self {
        self.index.map_or_else(
            || self.clone(),
            |index| Self::with_index(index, &format!("{}{ident}::", self.module)),
        )
    }

    pub(super) fn collect(&mut self, items: impl Iterator<Item = &'a Item>) {
        self.collect_modules([("", items)]);
    }

    pub(super) fn collect_modules<'m>(
        &mut self,
        modules: impl IntoIterator<Item = (&'m str, impl Iterator<Item = &'a Item>)>,
    ) {
        let mut uses = Vec::new();
        let mut impls = Vec::new();
        for (prefix, items) in modules {
            self.collect_items(prefix, items, &mut uses, &mut impls);
        }
        let mut globs = Vec::new();
        let filter_values = self.types_only && !uses.is_empty();
        for (module, item) in uses {
            let prefix = if item.leading_colon.is_some() {
                "::"
            } else {
                ""
            };
            self.import(
                &module,
                prefix.to_owned(),
                &item.tree,
                !matches!(item.vis, Visibility::Inherited),
                &mut globs,
            );
        }
        // A function-only import cannot shadow a prelude type.
        if filter_values {
            let index = self.index.unwrap_or(self);
            let values: Vec<_> = self
                .imports
                .iter()
                .filter_map(|(binding, target)| {
                    let owner = binding
                        .rsplit_once("::")
                        .map_or(self.module.as_str(), |(scope, _)| scope);
                    let resolved = index.indexed_path(owner, target);
                    (index.functions.contains_key(&resolved) && !index.declared.contains(&resolved))
                        .then(|| binding.clone())
                })
                .collect();
            for binding in values {
                self.imports.remove(&binding);
            }
        }
        // Imports, including re-exports, must be available before naming an impl owner.
        loop {
            let before = self.imports.len();
            for (module, target, exported) in &globs {
                let prefix = format!("{}::", self.indexed_path(module, target));
                let bindings: Vec<_> = self
                    .declared
                    .iter()
                    .chain(self.imports.keys())
                    .filter_map(|name| {
                        let local = name.strip_prefix(&prefix)?;
                        (!local.contains("::")
                            && (module.starts_with(&prefix) || self.exported.contains(name)))
                        .then(|| (format!("{module}{local}"), name.clone()))
                    })
                    .collect();
                for (binding, target) in bindings {
                    if binding != target
                        && !self.declared.contains(&binding)
                        && !self.imports.contains_key(&binding)
                    {
                        if *exported && self.exported.contains(&target) {
                            self.exported.insert(binding.clone());
                        }
                        self.imports.insert(binding, target);
                    }
                }
            }
            if self.imports.len() == before {
                break;
            }
        }
        for (module, item) in impls {
            if let syn::Type::Path(ty) = &*item.self_ty {
                let owner = format!("{}::", self.path_in(&module, &ty.path));
                for item in &item.items {
                    if let syn::ImplItem::Fn(f) = item
                        && !super::test_only(&f.attrs)
                    {
                        self.reader(&owner, &f.sig);
                    }
                }
            }
        }
    }

    fn collect_items(
        &mut self,
        prefix: &str,
        items: impl Iterator<Item = &'a Item>,
        uses: &mut Vec<(String, &'a syn::ItemUse)>,
        impls: &mut Vec<(String, &'a syn::ItemImpl)>,
    ) {
        for item in items {
            let (ident, vis) = match item {
                Item::Type(t) if !super::test_only(&t.attrs) => {
                    self.types.insert(format!("{prefix}{}", t.ident), t);
                    if !self.types_only {
                        continue;
                    }
                    (&t.ident, &t.vis)
                }
                Item::Fn(f) if !super::test_only(&f.attrs) => {
                    self.functions.insert(format!("{prefix}{}", f.sig.ident), f);
                    if self.types_only {
                        continue;
                    }
                    self.reader(prefix, &f.sig);
                    (&f.sig.ident, &f.vis)
                }
                Item::Impl(i) if !self.types_only && !super::test_only(&i.attrs) => {
                    impls.push((prefix.to_owned(), i));
                    continue;
                }
                Item::Mod(m) if !super::test_only(&m.attrs) => {
                    if let Some((_, items)) = &m.content {
                        self.collect_items(
                            &format!("{prefix}{}::", m.ident),
                            items.iter(),
                            uses,
                            impls,
                        );
                    }
                    (&m.ident, &m.vis)
                }
                Item::Use(u) if !super::test_only(&u.attrs) => {
                    uses.push((prefix.to_owned(), u));
                    continue;
                }
                Item::Struct(s) if !super::test_only(&s.attrs) => (&s.ident, &s.vis),
                Item::Enum(e) if !super::test_only(&e.attrs) => (&e.ident, &e.vis),
                Item::Union(u) if !super::test_only(&u.attrs) => (&u.ident, &u.vis),
                _ => continue,
            };
            let name = format!("{prefix}{ident}");
            if !matches!(vis, Visibility::Inherited) {
                self.exported.insert(name.clone());
            }
            self.imports.remove(&name);
            self.declared.insert(name);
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
            .or_else(|| self.index.and_then(|index| index.readers.get(name)))
            .map(Vec::as_slice)
            .or_else(|| (name.rsplit("::").next() == Some("deserialize")).then_some(&[0]))
    }

    fn import(
        &mut self,
        module: &str,
        prefix: String,
        tree: &UseTree,
        exported: bool,
        globs: &mut Vec<(String, String, bool)>,
    ) {
        match tree {
            UseTree::Path(p) => {
                self.import(
                    module,
                    format!("{prefix}{}::", p.ident),
                    &p.tree,
                    exported,
                    globs,
                );
            }
            UseTree::Group(g) => {
                for item in &g.items {
                    self.import(module, prefix.clone(), item, exported, globs);
                }
            }
            UseTree::Name(n) => self.bind(module, prefix, &n.ident, None, exported),
            UseTree::Rename(r) => self.bind(module, prefix, &r.ident, Some(&r.rename), exported),
            UseTree::Glob(_) => {
                globs.push((
                    module.to_owned(),
                    prefix.trim_end_matches("::").to_owned(),
                    exported,
                ));
            }
        }
    }

    fn bind(
        &mut self,
        module: &str,
        prefix: String,
        ident: &syn::Ident,
        rename: Option<&syn::Ident>,
        exported: bool,
    ) {
        let target = if ident == "self" {
            prefix.trim_end_matches("::").to_owned()
        } else {
            format!("{prefix}{ident}")
        };
        let binding = rename
            .map(ToString::to_string)
            .unwrap_or_else(|| target.rsplit("::").next().unwrap_or_default().to_owned());
        let binding = format!("{module}{binding}");
        if exported {
            self.exported.insert(binding.clone());
        }
        self.imports.insert(binding, target);
    }

    pub(super) fn path(&self, path: &Path) -> String {
        self.path_in("", path)
    }

    pub(super) fn path_in(&self, module: &str, path: &Path) -> String {
        let mut name = path
            .segments
            .iter()
            .map(|s| s.ident.to_string())
            .collect::<Vec<_>>()
            .join("::");
        if path.leading_colon.is_some() {
            return name;
        }
        if module.starts_with("crate::") {
            return self.index.unwrap_or(self).indexed_path(module, &name);
        }
        let indexed_module = format!("{}{module}", self.module);
        for _ in 0..=self.imports.len() {
            if let Some(absolute) = name.strip_prefix("::") {
                return absolute.to_owned();
            }
            if let Some(index) = self.index
                && (name.starts_with("crate::")
                    || name.starts_with("super::")
                    || name.starts_with("self::"))
            {
                return index.indexed_path(&indexed_module, &name);
            }
            let relative = local(&name);
            let first = relative.split("::").next().unwrap_or_default();
            let target = if first == "Self" {
                self.self_ty.as_ref()
            } else {
                self.imports.get(&format!("{module}{first}"))
            };
            let Some(target) = target else { break };
            if target == first {
                break;
            }
            name = format!("{target}{}", &relative[first.len()..]);
        }
        let scoped = format!("{module}{}", name.trim_start_matches("self::"));
        if self.declared.contains(&scoped) || self.readers.contains_key(&scoped) {
            return scoped;
        }
        if let Some(index) = self.index {
            return index.indexed_path(&indexed_module, &name);
        }
        local(&name).to_owned()
    }

    fn indexed_path(&self, module: &str, path: &str) -> String {
        let qualify = |module: &str, path: &str| {
            if path.starts_with("crate::") {
                return path.to_owned();
            }
            let mut scope = module.trim_end_matches("::");
            let mut relative = path;
            while let Some(rest) = relative
                .strip_prefix("super::")
                .or_else(|| (relative == "super").then_some(""))
            {
                scope = scope.rsplit_once("::").map_or(scope, |(parent, _)| parent);
                relative = rest;
            }
            if matches!(relative, "" | "self") {
                return scope.to_owned();
            }
            let bare = relative.trim_start_matches("self::");
            let scoped = if scope.is_empty() {
                bare.to_owned()
            } else {
                format!("{scope}::{bare}")
            };
            if bare != path
                || prefixes(&scoped).any(|p| {
                    p.len() > scope.len()
                        && (self.declared.contains(p)
                            || self.imports.contains_key(p)
                            || self.readers.contains_key(p))
                })
            {
                scoped
            } else {
                path.to_owned()
            }
        };
        let mut name = qualify(module, path);
        for _ in 0..=self.imports.len() {
            let Some((binding, target)) =
                prefixes(&name).find_map(|prefix| self.imports.get_key_value(prefix))
            else {
                break;
            };
            let scope = binding.rsplit_once("::").map_or("", |(parent, _)| parent);
            let suffix = &name[binding.len()..];
            if let Some(absolute) = target.strip_prefix("::") {
                return format!("{absolute}{suffix}");
            }
            let qualified = qualify(scope, target);
            if qualified == *binding {
                if target != binding {
                    // A grouping such as `use serde_json::{self, Value}` binds the extern crate.
                    return format!("{target}{suffix}");
                }
                break;
            }
            name = format!("{qualified}{suffix}");
        }
        name
    }

    pub(super) fn declared(&self, name: &str) -> bool {
        self.declared.contains(name)
            || self
                .index
                .is_some_and(|index| index.declared.contains(name))
    }

    pub(super) fn unresolved(&self, name: &str) -> bool {
        name.starts_with("crate::")
            && !self.declared(name)
            && !self.readers.contains_key(name)
            && !self
                .index
                .is_some_and(|index| index.readers.contains_key(name))
    }

    pub(super) fn type_alias(&self, name: &str) -> Option<&'a ItemType> {
        self.types
            .get(name)
            .or_else(|| self.index.and_then(|index| index.types.get(name)))
            .copied()
    }

    pub(super) fn type_alias_count(&self) -> usize {
        self.types.len() + self.index.map_or(0, |index| index.types.len())
    }

    pub(super) fn function(&self, name: &str) -> Option<&'a ItemFn> {
        self.functions
            .get(name)
            .or_else(|| self.index.and_then(|index| index.functions.get(name)))
            .copied()
    }
}

fn prefixes(path: &str) -> impl Iterator<Item = &str> {
    std::iter::once(path).chain(path.rmatch_indices("::").map(|(i, _)| &path[..i]))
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
