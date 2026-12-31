use std::collections::{HashMap, HashSet};

use syn::{Item, ItemFn, ItemType, Path, UseTree};

// A lexical scope that cannot collide with a Rust module name.
const BLOCK: &str = "<block>::";

// A module and a function may share a spelling. Only the last segment of
// an expression path is looked up in the value namespace.
type Namespace = HashMap<String, Binding>;

#[derive(Clone)]
struct Binding {
    target: Option<String>, // None for a declaration
    visible_in: String,
}

impl Binding {
    fn import(target: String, visible_in: &str) -> Self {
        Self {
            target: Some(target),
            visible_in: visible_in.to_owned(),
        }
    }
}

struct Glob {
    module: String,
    prefix: String,
    visible_in: String,
}

#[derive(Default, Clone)]
pub(super) struct Names<'a> {
    type_names: Namespace,
    values: Namespace,
    pub(super) locals: Vec<&'a syn::Ident>,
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

    pub(super) fn collect_block(&mut self, items: impl Iterator<Item = &'a Item>) {
        self.module.push_str(BLOCK);
        self.collect(items);
        // An inner block item can in turn shadow an outer let binding.
        self.locals
            .retain(|id| !self.values.contains_key(&format!("{}{id}", self.module)));
    }

    pub(super) fn collect(&mut self, items: impl Iterator<Item = &'a Item>) {
        let mut globs = Vec::new();
        let mut impls = Vec::new();
        self.collect_in(&self.module.clone(), items, &mut globs, &mut impls);
        // A glob can reexport another glob declared later in the file.
        loop {
            let before = self.type_names.len() + self.values.len();
            for glob in &globs {
                self.glob(glob);
            }
            if self.type_names.len() + self.values.len() == before {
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
        globs: &mut Vec<Glob>,
        impls: &mut Vec<(String, &'a syn::ItemImpl)>,
    ) {
        for item in items {
            match item {
                Item::Type(t) if !super::test_only(&t.attrs) => {
                    let key = declare(&mut self.type_names, prefix, &t.ident, &t.vis);
                    self.types.insert(key, t);
                }
                Item::Struct(t) if !super::test_only(&t.attrs) => {
                    let key = declare(&mut self.type_names, prefix, &t.ident, &t.vis);
                    self.nominal_types.insert(key);
                }
                Item::Enum(t) if !super::test_only(&t.attrs) => {
                    let key = declare(&mut self.type_names, prefix, &t.ident, &t.vis);
                    self.nominal_types.insert(key);
                }
                Item::Fn(f) if !super::test_only(&f.attrs) => {
                    let key = declare(&mut self.values, prefix, &f.sig.ident, &f.vis);
                    self.functions.insert(key, f);
                    self.reader(prefix, &f.sig);
                }
                Item::Impl(i) if !super::test_only(&i.attrs) => impls.push((prefix.to_owned(), i)),
                Item::Mod(m) if !super::test_only(&m.attrs) => {
                    declare(&mut self.type_names, prefix, &m.ident, &m.vis);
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
                    let visible = visibility(prefix, &u.vis);
                    self.import(prefix, root.to_owned(), &u.tree, &visible, globs);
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
        visible: &str,
        globs: &mut Vec<Glob>,
    ) {
        match tree {
            UseTree::Path(p) => self.import(
                module,
                format!("{prefix}{}::", p.ident),
                &p.tree,
                visible,
                globs,
            ),
            UseTree::Group(g) => {
                for item in &g.items {
                    self.import(module, prefix.clone(), item, visible, globs);
                }
            }
            UseTree::Name(n) => self.bind(module, prefix, &n.ident, None, visible),
            UseTree::Rename(r) => self.bind(module, prefix, &r.ident, Some(&r.rename), visible),
            UseTree::Glob(_) => globs.push(Glob {
                module: module.to_owned(),
                prefix,
                visible_in: visible.to_owned(),
            }),
        }
    }

    fn glob(&mut self, glob: &Glob) {
        let prefix = self.resolve(&glob.module, glob.prefix.clone(), &self.type_names);
        if matches!(prefix.as_str(), "serde_json::" | "::serde_json::") {
            self.values
                .entry(format!("{}from_value", glob.module))
                .or_insert_with(|| {
                    Binding::import(format!("{prefix}from_value"), &glob.visible_in)
                });
        }
        for names in [&mut self.type_names, &mut self.values] {
            let bindings: Vec<_> = names
                .iter()
                .filter_map(|(name, binding)| {
                    let local = name.strip_prefix(&prefix)?;
                    if local.contains("::") || !glob.module.starts_with(&binding.visible_in) {
                        return None;
                    }
                    // A re-export cannot widen the source's visibility.
                    let visible = if binding.visible_in.starts_with(&glob.visible_in) {
                        &binding.visible_in
                    } else {
                        &glob.visible_in
                    };
                    Some((
                        format!("{}{local}", glob.module),
                        Binding::import(name.clone(), visible),
                    ))
                })
                .collect();
            for (key, binding) in bindings {
                names.entry(key).or_insert(binding);
            }
        }
    }

    fn bind(
        &mut self,
        module: &str,
        prefix: String,
        ident: &syn::Ident,
        rename: Option<&syn::Ident>,
        visible: &str,
    ) {
        let target = if ident == "self" {
            prefix.trim_end_matches("::").to_owned()
        } else {
            format!("{prefix}{ident}")
        };
        let binding = rename
            .map(ToString::to_string)
            .unwrap_or_else(|| target.rsplit("::").next().unwrap_or_default().to_owned());
        // An explicit use can introduce both a type and a value. A local
        // declaration in either namespace still wins in that namespace.
        for names in [&mut self.type_names, &mut self.values] {
            names
                .entry(format!("{module}{binding}"))
                .or_insert_with(|| Binding::import(target.clone(), visible));
        }
    }

    pub(super) fn path(&self, path: &Path) -> String {
        self.path_in(&self.module, path)
            .trim_start_matches("::")
            .to_owned()
    }

    pub(super) fn path_in(&self, module: &str, path: &Path) -> String {
        self.lookup(module, path, &self.type_names)
    }

    pub(super) fn value_path(&self, path: &Path) -> String {
        self.lookup(&self.module, path, &self.values)
    }

    fn lookup(&self, module: &str, path: &Path, names: &Namespace) -> String {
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
        self.resolve(module, name, names)
    }

    fn qualify(&self, mut scope: &str, mut name: &str, names: &Namespace) -> String {
        if name.starts_with("crate::") || name.starts_with("::") {
            return name.to_owned();
        }
        // Only unqualified paths search enclosing blocks. self and super
        // always refer to modules, even inside a block with its own items.
        let (first, names) = name
            .split_once("::")
            .map_or((name, names), |(first, _)| (first, &self.type_names));
        if matches!(first, "self" | "super") {
            scope = scope.trim_end_matches(BLOCK);
        } else {
            while let Some(outer) = scope.strip_suffix(BLOCK) {
                let key = format!("{scope}{first}");
                if names.contains_key(&key) {
                    break;
                }
                scope = outer;
            }
        }
        while let Some(rest) = name.strip_prefix("super::") {
            scope = module_of(scope.trim_end_matches("::"));
            name = rest;
        }
        format!("{scope}{}", name.trim_start_matches("self::"))
    }

    fn resolve(&self, module: &str, mut name: String, names: &Namespace) -> String {
        // Every binding has a crate-qualified key. Interpret its target in the
        // scope containing that key, even when following a chain of reexports.
        let mut scope = module;
        for _ in 0..=(self.type_names.len() + self.values.len()) {
            if name.starts_with("::") {
                break;
            }
            let scoped = self.qualify(scope, &name, names);
            if scoped == "crate::"
                || self.readers.contains_key(&scoped)
                || scoped
                    .rsplit_once("::")
                    .is_some_and(|(owner, _)| self.types.contains_key(owner))
            {
                return scoped;
            }
            let full = scoped.trim_end_matches("::");
            let binding = names.get_key_value(full).or_else(|| {
                full.rmatch_indices("::")
                    .find_map(|(end, _)| self.type_names.get_key_value(&scoped[..end]))
            });
            let Some((key, binding)) = binding else {
                break;
            };
            let Some(target) = &binding.target else {
                if key == full {
                    return scoped;
                }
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

fn declare(
    names: &mut Namespace,
    module: &str,
    ident: &syn::Ident,
    vis: &syn::Visibility,
) -> String {
    let key = format!("{module}{ident}");
    names.insert(
        key.clone(),
        Binding {
            target: None,
            visible_in: visibility(module, vis),
        },
    );
    key
}

fn visibility(module: &str, vis: &syn::Visibility) -> String {
    match vis {
        syn::Visibility::Public(_) => "crate::".into(),
        syn::Visibility::Inherited => module.to_owned(),
        syn::Visibility::Restricted(r) => {
            let mut scope = module.to_owned();
            for part in &r.path.segments {
                match part.ident.to_string().as_str() {
                    "self" => {}
                    "super" => scope = module_of(scope.trim_end_matches("::")).to_owned(),
                    "crate" => scope = "crate::".into(),
                    ident => scope.push_str(&format!("{ident}::")),
                }
            }
            scope
        }
    }
}

pub(super) fn module_of(name: &str) -> &str {
    name.rfind("::").map_or("", |i| &name[..i + 2])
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
