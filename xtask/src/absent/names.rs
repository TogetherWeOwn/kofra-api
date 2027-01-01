use std::collections::{HashMap, HashSet};

use syn::ext::IdentExt;
use syn::{Item, ItemFn, ItemType, Path, UseTree, Visibility};

#[derive(Default, Clone)]
pub(super) struct Names<'a> {
    types_only: bool,
    outer: Option<std::rc::Rc<Self>>,
    value_only: HashSet<String>,
    type_only_items: HashSet<String>,
    derive_reads: HashMap<String, bool>,
    stringify_modules: HashSet<String>,
    stringify_aliases: HashSet<String>,
    macros: HashSet<String>,
    imported_macros: HashSet<String>,
    alternatives: Vec<(String, String)>,
    imports: HashMap<String, String>,
    uncertain_values: HashSet<String>,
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
            |index| Self::with_index(index, &format!("{}{}::", self.module, ident.unraw())),
        )
    }

    pub(super) fn enter_block(&mut self) {
        self.outer = Some(std::rc::Rc::new(self.clone()));
    }

    // Resolve alias bodies at their definition, and generic arguments at the use site.
    pub(super) fn definition(&self, name: &str, alias: &ItemType) -> &Self {
        let mut scope = self;
        while let Some(parent) = &scope.outer {
            if !parent
                .type_alias(name)
                .is_some_and(|t| std::ptr::eq(t, alias))
            {
                break;
            }
            scope = parent;
        }
        scope
    }

    pub(super) fn inherited_stringify(&self) -> bool {
        self.index.is_some_and(|index| {
            index
                .stringify_modules
                .iter()
                .any(|prefix| self.module.starts_with(prefix))
        })
    }

    pub(super) fn builtin_stringify(&self, path: &Path) -> bool {
        if let Some(id) = path.get_ident() {
            let name = id.unraw().to_string();
            if self.stringify_aliases.contains(&name) {
                return true;
            }
            if self.imported_macros.contains(&name) {
                return false;
            }
            if name == "stringify" {
                return true;
            }
        }
        matches!(
            self.path(path).as_str(),
            "std::stringify" | "core::stringify"
        )
    }

    pub(super) fn derive(&self, path: &Path) -> Option<bool> {
        let id = path.get_ident()?.unraw().to_string();
        self.derive_reads.get(&id).copied().or_else(|| {
            self.index?
                .derive_reads
                .get(&format!("{}{id}", self.module))
                .copied()
        })
    }

    pub(super) fn collect(&mut self, items: impl Iterator<Item = &'a Item>) {
        self.collect_modules([("", items)]);
    }

    // A block import takes precedence over an enclosing item, even for globs.
    pub(super) fn collect_block(
        &mut self,
        items: impl Iterator<Item = &'a Item>,
        locals: Option<&mut HashSet<String>>,
    ) {
        // Collect the current block in isolation. An enclosing function or
        // constant must not make a declaration here occupy the value namespace.
        let functions = std::mem::take(&mut self.functions);
        let values = std::mem::take(&mut self.value_only);
        let imports = std::mem::take(&mut self.imports);
        let outer_uncertain = std::mem::take(&mut self.uncertain_values);
        let outer_types = std::mem::take(&mut self.type_only_items);
        let declared = std::mem::take(&mut self.declared);
        let derives = std::mem::take(&mut self.derive_reads);
        self.collect(items);
        if let Some(locals) = locals {
            locals.retain(|name| {
                self.type_only_items.contains(name)
                    || (!self.imports.contains_key(name) && !self.declared.contains(name))
            });
        }
        // A local Serialize alias shadows Deserialize, but a same-name
        // type or value leaves the enclosing derive in scope.
        for (name, reads) in derives {
            self.derive_reads.entry(name).or_insert(reads);
        }
        for (binding, target) in imports {
            if !self.types_only
                && (self.type_only_items.contains(&binding)
                    || (!outer_uncertain.contains(&binding)
                        && self.uncertain_values.remove(&binding)))
            {
                self.imports.insert(binding, target);
            } else if !self.declared.contains(&binding) {
                let entry = self.imports.entry(binding.clone());
                if matches!(entry, std::collections::hash_map::Entry::Vacant(_))
                    && outer_uncertain.contains(&binding)
                {
                    self.uncertain_values.insert(binding);
                }
                entry.or_insert(target);
            }
        }
        for (name, function) in functions {
            self.functions.entry(name).or_insert(function);
        }
        self.value_only.extend(values);
        self.type_only_items.extend(outer_types);
        self.declared.extend(declared);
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
        let has_imports = !uses.is_empty();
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
        // An external glob can also export a value under a type's name. Prefer
        // a known type over an unclassified glob, never over an explicit import.
        let mut uncertain = HashSet::new();
        // Rust permits multiple explicit imports with the same spelling in
        // different namespaces. Resolve re-exports before choosing a binding.
        let mut explicit = HashSet::new();
        let mut fallback_paths = Vec::new();
        if has_imports {
            let alternatives = std::mem::take(&mut self.alternatives);
            let index = self.index.unwrap_or(self);
            let mut selected = HashMap::new();
            let mut definite_values = HashMap::new();
            let mut uncertain_explicit = Vec::new();
            let mut stringify_aliases = HashSet::new();
            let mut macro_sources = Vec::new();
            let mut values = Vec::new();
            let mut derives = Vec::new();
            let mut type_bindings = HashSet::new();
            let mut macro_bindings = HashSet::new();
            let mut value_bindings = HashSet::new();
            for (binding, target) in self
                .imports
                .iter()
                .chain(alternatives.iter().map(|(k, v)| (k, v)))
            {
                let owner = binding
                    .rsplit_once("::")
                    .map_or(self.module.as_str(), |(scope, _)| scope);
                let source = index.qualify(owner, target, true);
                let resolved = index.resolve(owner, target, true);
                let ty = index.types.contains_key(&resolved)
                    || index.type_only_items.contains(&resolved)
                    || external_type(&resolved);
                if matches!(resolved.as_str(), "std::stringify" | "core::stringify")
                    || index.stringify_aliases.contains(&source)
                {
                    stringify_aliases.insert(binding.clone());
                } else if source.starts_with("crate::") {
                    macro_sources.push((binding, source));
                }
                let is_macro = external_macro(&resolved)
                    || index.macros.contains(&resolved)
                    || index.imported_macros.contains(&resolved);
                if is_macro {
                    macro_bindings.insert(binding.clone());
                }
                if ty {
                    type_bindings.insert(binding.clone());
                }
                let external = external_value(&resolved);
                let value = index.functions.contains_key(&resolved)
                    || index.value_only.contains(&resolved)
                    || external;
                let serde_derive = matches!(
                    resolved.as_str(),
                    "serde::Deserialize"
                        | "serde_derive::Deserialize"
                        | "serde::Serialize"
                        | "serde_derive::Serialize"
                );
                if !ty && !is_macro {
                    value_bindings.insert(binding.clone());
                }
                if serde_derive || (!ty && !value) {
                    explicit.insert(binding.clone());
                }
                if self.types_only {
                    if (value || is_macro) && !index.declared.contains(&resolved) {
                        // Lowercase external names may also be modules. Keep a
                        // qualified path fallback, but never displace a type.
                        let local = binding.rsplit("::").next().unwrap_or_default();
                        if external
                            && !super::fields::option(local)
                            && !super::fields::transparent_wrapper(local)
                            && local != "Deserialize"
                        {
                            fallback_paths.push((binding.clone(), target.clone()));
                        } else {
                            values.push(binding.clone());
                        }
                        continue;
                    }
                    if serde_derive {
                        derives.push((binding.clone(), resolved.ends_with("::Deserialize")));
                    }
                } else if !value && (ty || is_macro) {
                    if ty {
                        fallback_paths.push((binding.clone(), target.clone()));
                    }
                    continue;
                }
                // A proven function or constant takes precedence over a name
                // inferred from an external path, which could also be a macro.
                if !self.types_only
                    && (index.known_value(&resolved)
                        || resolved == "serde_json::from_value"
                        || definite_external_fn(&resolved))
                {
                    definite_values.insert(binding.clone(), target.clone());
                } else {
                    if !self.types_only {
                        uncertain.insert(binding.clone());
                        uncertain_explicit.push(binding.clone());
                    }
                    selected.insert(binding.clone(), target.clone());
                }
            }
            self.type_only_items
                .extend(type_bindings.difference(&value_bindings).cloned());
            self.uncertain_values.extend(uncertain_explicit);
            for key in definite_values.keys() {
                uncertain.remove(key);
                self.uncertain_values.remove(key);
            }
            selected.extend(definite_values);
            // Follow macro re-exports independently of the selected type or
            // value. A cycle terminates once no new aliases are discovered.
            loop {
                let before = stringify_aliases.len();
                for (binding, source) in &macro_sources {
                    if stringify_aliases.contains(source) {
                        stringify_aliases.insert((*binding).clone());
                    }
                }
                if before == stringify_aliases.len() {
                    break;
                }
            }
            self.stringify_aliases
                .retain(|name| !macro_bindings.contains(name));
            self.stringify_aliases.extend(stringify_aliases);
            self.imported_macros.extend(macro_bindings);
            self.value_only
                .extend(values.into_iter().filter(|key| !selected.contains_key(key)));
            self.derive_reads.extend(derives);
            self.imports = selected;
        }
        // A type declaration leaves the value namespace open for a glob or
        // an outer reader only if this scope supplies no value of its own.
        if !self.types_only {
            self.type_only_items.retain(|name| {
                !self.imports.contains_key(name)
                    && !self.functions.contains_key(name)
                    && !self.value_only.contains(name)
            });
        }
        // Imports, including re-exports, must be available before naming an impl owner.
        loop {
            let before = self.imports.len()
                + self.derive_reads.len()
                + self.stringify_aliases.len()
                + self.exported.len();
            for (module, target, exported) in &globs {
                let index = self.index.unwrap_or(self);
                let scope = if module.is_empty() {
                    &self.module
                } else {
                    module
                };
                let prefix = format!("{}::", index.indexed_path(scope, target));
                let bindings: Vec<_> = index
                    .declared
                    .iter()
                    .chain(index.imports.keys())
                    .chain(index.stringify_aliases.iter())
                    .filter_map(|name| {
                        let local = name.strip_prefix(&prefix)?;
                        if local.contains("::")
                            || !(scope.starts_with(&prefix) || index.exported.contains(name))
                        {
                            return None;
                        }
                        let resolved = index.indexed_path("", name);
                        let stringify_alias =
                            matches!(resolved.as_str(), "std::stringify" | "core::stringify")
                                || index.stringify_aliases.contains(name);
                        let macro_only = stringify_alias
                            && !index.imports.contains_key(name)
                            && !index.declared.contains(name);
                        if macro_only
                            || (!self.types_only
                                && (external_macro(&resolved)
                                    || external_type(&resolved)
                                    || index.types.contains_key(&resolved)
                                    || index.type_only_items.contains(&resolved))
                                && !index.functions.contains_key(&resolved))
                        {
                            return stringify_alias.then(|| {
                                (
                                    format!("{module}{local}"),
                                    name.clone(),
                                    None,
                                    false,
                                    true,
                                    false,
                                    false,
                                )
                            });
                        }
                        let derive =
                            index
                                .derive_reads
                                .get(name)
                                .copied()
                                .or(match resolved.as_str() {
                                    "serde::Deserialize" | "serde_derive::Deserialize" => {
                                        Some(true)
                                    }
                                    "serde::Serialize" | "serde_derive::Serialize" => Some(false),
                                    _ => None,
                                });
                        let known_type = self.types_only
                            && (external_type(&resolved)
                                || index.declared(&resolved)
                                || super::fields::option(&resolved)
                                || super::fields::transparent_wrapper(&resolved));
                        let uncertain_value = !self.types_only
                            && !index.known_value(&resolved)
                            && resolved != "serde_json::from_value"
                            && !definite_external_fn(&resolved);
                        Some((
                            format!("{module}{local}"),
                            name.clone(),
                            derive,
                            known_type,
                            stringify_alias,
                            uncertain_value,
                            true,
                        ))
                    })
                    .collect();
                for (
                    binding,
                    target,
                    derive,
                    known_type,
                    stringify_alias,
                    uncertain_value,
                    import_binding,
                ) in bindings
                {
                    let target_exported = *exported
                        && (self.exported.contains(&target)
                            || self.index.is_some_and(|idx| idx.exported.contains(&target)));
                    if stringify_alias
                        && !explicit.contains(&binding)
                        && !self.macros.contains(&binding)
                    {
                        self.stringify_aliases.insert(binding.clone());
                        if target_exported {
                            self.exported.insert(binding.clone());
                        }
                    }
                    if !import_binding {
                        continue;
                    }
                    if let Some(reads) = derive
                        && !explicit.contains(&binding)
                    {
                        self.derive_reads.insert(binding.clone(), reads);
                    }
                    let known = if self.types_only {
                        known_type
                    } else {
                        !uncertain_value
                    };
                    if binding != target
                        && (!self.declared.contains(&binding)
                            || (!self.types_only && self.type_only_items.contains(&binding)))
                        && (!self.imports.contains_key(&binding)
                            || (known && uncertain.remove(&binding)))
                    {
                        if (self.types_only && !known_type) || uncertain_value {
                            uncertain.insert(binding.clone());
                            if uncertain_value {
                                self.uncertain_values.insert(binding.clone());
                            }
                        } else {
                            self.uncertain_values.remove(&binding);
                        }
                        if target_exported {
                            self.exported.insert(binding.clone());
                        }
                        if !self.types_only {
                            self.type_only_items.remove(&binding);
                        }
                        self.imports.insert(binding, target);
                    }
                }
            }
            if self.imports.len()
                + self.derive_reads.len()
                + self.stringify_aliases.len()
                + self.exported.len()
                == before
            {
                break;
            }
        }
        // Resolve module prefixes and associated readers only after direct and glob imports.
        for (binding, target) in fallback_paths {
            if !self.declared.contains(&binding) {
                self.imports.entry(binding).or_insert(target);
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
        let mut stringify = false;
        for item in items {
            let (ident, vis) = match item {
                Item::Macro(m) if !super::test_only(&m.attrs) => {
                    if let Some(id) = &m.ident {
                        self.macros.insert(format!("{prefix}{}", id.unraw()));
                        stringify |= id.unraw() == "stringify";
                    }
                    continue;
                }
                Item::Static(c) if !super::test_only(&c.attrs) => {
                    self.value_only
                        .insert(format!("{prefix}{}", c.ident.unraw()));
                    if self.types_only {
                        continue;
                    }
                    (&c.ident, &c.vis)
                }
                Item::Const(c) if !super::test_only(&c.attrs) => {
                    self.value_only
                        .insert(format!("{prefix}{}", c.ident.unraw()));
                    if self.types_only {
                        continue;
                    }
                    (&c.ident, &c.vis)
                }
                Item::Type(t) if !super::test_only(&t.attrs) => {
                    self.types.insert(format!("{prefix}{}", t.ident.unraw()), t);
                    if !self.types_only {
                        continue;
                    }
                    (&t.ident, &t.vis)
                }
                Item::Fn(f) if !super::test_only(&f.attrs) => {
                    self.functions
                        .insert(format!("{prefix}{}", f.sig.ident.unraw()), f);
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
                    if stringify {
                        self.stringify_modules
                            .insert(format!("{prefix}{}::", m.ident.unraw()));
                    }
                    if let Some((_, items)) = &m.content {
                        self.collect_items(
                            &format!("{prefix}{}::", m.ident.unraw()),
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
                Item::Trait(t) if !super::test_only(&t.attrs) => (&t.ident, &t.vis),
                Item::Struct(s) if !super::test_only(&s.attrs) => (&s.ident, &s.vis),
                Item::Enum(e) if !super::test_only(&e.attrs) => (&e.ident, &e.vis),
                Item::Union(u) if !super::test_only(&u.attrs) => (&u.ident, &u.vis),
                _ => continue,
            };
            let name = format!("{prefix}{}", ident.unraw());
            if matches!(
                item,
                Item::Enum(_)
                    | Item::Trait(_)
                    | Item::Mod(_)
                    | Item::Union(_)
                    | Item::Struct(syn::ItemStruct {
                        fields: syn::Fields::Named(_),
                        ..
                    })
            ) {
                self.type_only_items.insert(name.clone());
            }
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
                .insert(format!("{prefix}{}", sig.ident.unraw()), inputs);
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
                    format!("{prefix}{}::", p.ident.unraw()),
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
            format!("{prefix}{}", ident.unraw())
        };
        let binding = rename
            .map(|id| id.unraw().to_string())
            .unwrap_or_else(|| target.rsplit("::").next().unwrap_or_default().to_owned());
        let binding = format!("{module}{binding}");
        if exported {
            self.exported.insert(binding.clone());
        }
        if let Some(previous) = self.imports.insert(binding.clone(), target) {
            self.alternatives.push((binding, previous));
        }
    }

    pub(super) fn path(&self, path: &Path) -> String {
        self.path_in("", path)
    }

    pub(super) fn path_in(&self, module: &str, path: &Path) -> String {
        let mut name = path
            .segments
            .iter()
            .map(|s| s.ident.unraw().to_string())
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
        self.resolve(module, path, false)
    }

    fn qualify(&self, module: &str, path: &str, include_macros: bool) -> String {
        if let Some(absolute) = path.strip_prefix("::") {
            return absolute.to_owned();
        }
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
                        || (include_macros
                            && (self.macros.contains(p) || self.imported_macros.contains(p)))
                        || self.imports.contains_key(p)
                        || self.readers.contains_key(p))
            })
        {
            scoped
        } else {
            path.to_owned()
        }
    }

    // Only imports can refer to all namespaces. A macro with the same spelling
    // must not qualify an ordinary field type or function reference.
    fn resolve(&self, module: &str, path: &str, importing: bool) -> String {
        if let Some(absolute) = path.strip_prefix("::") {
            return absolute.to_owned();
        }
        let mut name = self.qualify(module, path, importing);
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
            let qualified = self.qualify(scope, target, true);
            if qualified == *binding {
                if self.macros.contains(binding) {
                    break;
                }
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

    pub(super) fn known_value(&self, name: &str) -> bool {
        self.function(name).is_some()
            || self.value_only.contains(name)
            || self
                .index
                .is_some_and(|index| index.value_only.contains(name))
    }

    pub(super) fn function(&self, name: &str) -> Option<&'a ItemFn> {
        self.functions
            .get(name)
            .or_else(|| self.index.and_then(|index| index.functions.get(name)))
            .copied()
    }
}

// External definitions are not in the crate index. For standard library and
// Serde items use their naming conventions to distinguish functions and
// constants from types. Leave unknown crates and module paths unresolved.
fn external_type(path: &str) -> bool {
    // Module aliases may qualify a guarded field even when a value has
    // the same name. Preserve the modules used by option and wrapper paths.
    if matches!(
        path,
        "std::option"
            | "core::option"
            | "std::boxed"
            | "alloc::boxed"
            | "std::sync"
            | "alloc::sync"
            | "std::prelude"
            | "core::prelude"
            | "serde::de"
    ) || path
        .strip_prefix("std::prelude::")
        .or_else(|| path.strip_prefix("core::prelude::"))
        .is_some_and(|suffix| !suffix.contains("::"))
        || path.starts_with("std::primitive::")
        || path.starts_with("core::primitive::")
    {
        return true;
    }
    let leaf = path.rsplit("::").next().unwrap_or_default();
    matches!(
        path.split("::").next(),
        Some("std" | "core" | "alloc" | "serde" | "serde_derive" | "serde_json")
    ) && leaf.starts_with(char::is_uppercase)
        && leaf.contains(char::is_lowercase)
}

// These macros cannot supply a callable value, even when renamed.
fn external_macro(path: &str) -> bool {
    matches!(
        path,
        "std::stringify"
            | "core::stringify"
            | "std::println"
            | "core::println"
            | "std::dbg"
            | "core::dbg"
            | "std::format"
            | "core::format"
            | "std::concat"
            | "core::concat"
            | "std::assert"
            | "core::assert"
            | "serde_json::json"
    )
}

fn definite_external_fn(path: &str) -> bool {
    let mut parts = path.split("::");
    matches!(parts.next(), Some("std" | "core" | "alloc"))
        && parts.next().is_some_and(|seg| seg != "prelude")
        && parts.next().is_some()
        && path
            .rsplit("::")
            .next()
            .is_some_and(|leaf| leaf.starts_with(char::is_lowercase))
}

fn external_value(path: &str) -> bool {
    if external_type(path) || external_macro(path) {
        return false;
    }
    let Some((root, _)) = path.split_once("::") else {
        return false;
    };
    if !matches!(root, "std" | "core" | "alloc" | "serde" | "serde_json") {
        return false;
    }
    let leaf = path.rsplit("::").next().unwrap_or_default();
    leaf.starts_with(char::is_lowercase) || !leaf.contains(char::is_lowercase)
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
    let deserializer = |b: &syn::TypeParamBound| matches!(b, syn::TypeParamBound::Trait(t) if t.path.segments.last().is_some_and(|s| s.ident.unraw() == "Deserializer"));
    let mut types = Vec::new();
    for param in sig.generics.type_params() {
        if param.bounds.iter().any(deserializer) {
            types.push(param.ident.unraw());
        }
    }
    if let Some(clause) = &sig.generics.where_clause {
        for pred in &clause.predicates {
            if let syn::WherePredicate::Type(t) = pred
                && let syn::Type::Path(ty) = &t.bounded_ty
                && let Some(id) = ty.path.get_ident()
                && sig
                    .generics
                    .type_params()
                    .any(|p| p.ident.unraw() == id.unraw())
                && t.bounds.iter().any(deserializer)
            {
                types.push(id.unraw());
            }
        }
    }
    for (i, arg) in sig.inputs.iter().enumerate() {
        if let syn::FnArg::Typed(arg) = arg
            && let syn::Pat::Ident(pat) = &*arg.pat
            && match &*arg.ty {
                syn::Type::Path(ty) => ty
                    .path
                    .get_ident()
                    .is_some_and(|id| types.contains(&id.unraw())),
                // Only path calls have a receiver-independent entry in readers.
                syn::Type::ImplTrait(ty) if sig.receiver().is_none() => {
                    ty.bounds.iter().any(deserializer)
                }
                _ => false,
            }
        {
            inputs.push((i, pat.ident.unraw().to_string()));
        }
    }

    inputs
}
