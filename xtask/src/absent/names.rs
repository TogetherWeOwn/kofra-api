use std::collections::HashMap;

use syn::{Item, Path, Type, UseTree};

#[derive(Default, Clone)]
pub(super) struct Names<'a> {
    imports: HashMap<String, String>,
    pub(super) types: HashMap<String, &'a Type>,
}

impl<'a> Names<'a> {
    pub(super) fn collect(&mut self, items: impl Iterator<Item = &'a Item>) {
        for item in items {
            match item {
                Item::Type(t) if !super::test_only(&t.attrs) => {
                    self.types.insert(t.ident.to_string(), &t.ty);
                }
                Item::Use(u) if !super::test_only(&u.attrs) => self.import(String::new(), &u.tree),
                _ => {}
            }
        }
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
            UseTree::Glob(_) => {}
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
