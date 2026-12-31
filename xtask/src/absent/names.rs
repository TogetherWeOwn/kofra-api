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
    pub(super) module: String,
}

impl<'a> Names<'a> {
    pub(super) fn root() -> Self {
        Self {
            module: "crate::".into(),
            ..Self::default()
        }
    }

    pub(super) fn collect(&mut self, items: impl Iterator<Item = &'a Item>) {
        let mut globs = Vec::new();
        let mut impls = Vec::new();
        self.collect_in(&self.module.clone(), items, &mut globs, &mut impls);
        // A glob can reexport another glob declared later in the file.
        loop {
            let before = self.imports.len();
            for (module, prefix) in &globs {
                self.glob(module, prefix);
            }
            if self.imports.len() == before {
                break;
            }
        }
        for (prefix, i) in impls {
            if let syn::Type::Path(ty) = &*i.self_ty {
                let name = self.path_in(&prefix, &ty.path);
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

    fn collect_in(
        &mut self,
        prefix: &str,
        items: impl Iterator<Item = &'a Item>,
        globs: &mut Vec<(String, String)>,
        impls: &mut Vec<(String, &'a syn::ItemImpl)>,
    ) {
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
                Item::Impl(i) if !super::test_only(&i.attrs) => impls.push((prefix.to_owned(), i)),
                Item::Mod(m) if !super::test_only(&m.attrs) => {
                    if let Some((_, items)) = &m.content {
                        self.collect_in(
                            &format!("{prefix}{}::", m.ident),
                            items.iter(),
                            globs,
                            impls,
                        );
                    }
                }
                Item::Use(u) if !super::test_only(&u.attrs) => {
                    let root = if u.leading_colon.is_some() { "::" } else { "" };
                    self.import(prefix, root.to_owned(), &u.tree, globs);
                }
                _ => {}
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
            .map(Vec::as_slice)
            .or_else(|| (name.rsplit("::").next() == Some("deserialize")).then_some(&[0]))
    }

    fn import(
        &mut self,
        module: &str,
        prefix: String,
        tree: &UseTree,
        globs: &mut Vec<(String, String)>,
    ) {
        match tree {
            UseTree::Path(p) => {
                self.import(module, format!("{prefix}{}::", p.ident), &p.tree, globs)
            }
            UseTree::Group(g) => {
                for item in &g.items {
                    self.import(module, prefix.clone(), item, globs);
                }
            }
            UseTree::Name(n) => self.bind(module, prefix, &n.ident, None),
            UseTree::Rename(r) => self.bind(module, prefix, &r.ident, Some(&r.rename)),
            UseTree::Glob(_) => globs.push((module.to_owned(), prefix)),
        }
    }

    fn glob(&mut self, module: &str, prefix: &str) {
        if matches!(prefix, "serde_json::" | "::serde_json::") {
            self.imports
                .entry(format!("{module}from_value"))
                .or_insert_with(|| format!("{prefix}from_value"));
        }
        let prefix = qualify(module, prefix);
        let bindings: Vec<_> = self
            .types
            .keys()
            .chain(&self.nominal_types)
            .chain(self.functions.keys())
            .chain(self.imports.keys())
            .filter_map(|name| {
                let local = name.strip_prefix(&prefix)?;
                (!local.contains("::")).then(|| (format!("{module}{local}"), name.clone()))
            })
            .collect();
        for (binding, target) in bindings {
            self.imports.entry(binding).or_insert(target);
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
        self.path_in(&self.module, path)
            .trim_start_matches("::")
            .to_owned()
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
        if let Some(suffix) = name.strip_prefix("Self::")
            && let Some(owner) = &self.self_ty
        {
            name = format!("{owner}::{suffix}");
        }

        // Every binding has a crate-qualified key. Interpret its target in the
        // module containing that key, even when following a chain of reexports.
        let mut scope = module;
        for _ in 0..=self.imports.len() {
            if name.starts_with("::") {
                break;
            }
            let scoped = qualify(scope, &name);
            if self.types.contains_key(&scoped)
                || self.nominal_types.contains(&scoped)
                || self.functions.contains_key(&scoped)
                || self.readers.contains_key(&scoped)
                || scoped
                    .rsplit_once("::")
                    .is_some_and(|(owner, _)| self.types.contains_key(owner))
            {
                return scoped;
            }
            let binding = std::iter::once(scoped.len())
                .chain(scoped.rmatch_indices("::").map(|(index, _)| index))
                .find_map(|end| self.imports.get_key_value(&scoped[..end]));
            let Some((key, target)) = binding else {
                break;
            };
            let resolved = format!("{target}{}", &scoped[key.len()..]);
            if resolved == name && scope == module_of(key) {
                break;
            }
            scope = module_of(key);
            name = resolved;
        }
        name
    }

    // A rename can hide the spelling that would normally trigger a check.
    // Callers check any targets they can identify before falling back to this.
    pub(super) fn renamed_to(path: &Path, resolved: &str, spelling: &str) -> bool {
        path.segments.last().is_some_and(|s| s.ident == spelling)
            && resolved.rsplit("::").next() != Some(spelling)
    }
}

pub(super) fn module_of(name: &str) -> &str {
    name.rfind("::").map_or("", |i| &name[..i + 2])
}

fn qualify(mut module: &str, mut name: &str) -> String {
    if name.starts_with("crate::") || name.starts_with("::") {
        return name.to_owned();
    }
    while let Some(rest) = name.strip_prefix("super::") {
        module = module_of(module.trim_end_matches("::"));
        name = rest;
    }
    format!("{module}{}", name.trim_start_matches("self::"))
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
