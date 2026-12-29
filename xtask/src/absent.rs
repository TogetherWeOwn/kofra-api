//! Refuses code that reads a missing, a null and a repeated field alike.
//!
//! serde turns a missing field and an explicit null into the same `None`
//! unless an `Option` field says how it is read, and a parsed `Value` keeps
//! only the last of two equal fields.

use std::{
    fs,
    path::{Path, PathBuf},
};

use syn::{
    Attribute, ExprCall, Field, Item,
    visit::{self, Visit},
};

/// The code that reads request bodies and answers of the management plane.
/// `mgmt-types` is a pinned copy; `kofra-storage-mgmt::answer` reads its types.
const SCANNED: [&str; 4] = [
    "crates/kofra-account/src",
    "crates/kofra-api-core/src",
    "crates/kofra-api-types/src",
    "crates/kofra-storage-mgmt/src",
];

const SAY_WHICH: &str = "say how a field is read: `#[serde(deserialize_with = \"Option::deserialize\")]` for a field that is always sent and may be null, \
     `#[serde(default, deserialize_with = \"kofra_api_types::bounded::deserialize_present\")]` for one that may be left out and is never null";

const FROM_BYTES: &str = "reads a parsed `Value`, which has already dropped a repeated field: read the type from the bytes, as `validate::json_body` does";

const PLANE_ANSWER: &str =
    "reads a field the management plane left out as `None`: use `answer::read`";

/// Fields from before this check that do not say which. Only ever shorter.
const BARE: &[&str] = &[
    "kofra-account/src/handler.rs Change.current",
    "kofra-account/src/handler.rs PasskeyRegister.password",
    "kofra-account/src/handler.rs Reauth.code",
    "kofra-account/src/handler.rs Reset.code",
    "kofra-account/src/handler.rs Signup.invite",
    "kofra-account/src/handler.rs Signup.legal_version",
    "kofra-account/src/handler.rs Signup.turnstile",
    "kofra-account/src/handler.rs TotpConfirm.password",
    "kofra-account/src/handler.rs Verify.password",
    "kofra-account/src/passkeys.rs AssertionResponse.user_handle",
    "kofra-account/src/passkeys.rs AttestationResponse.authenticator_data",
    "kofra-account/src/passkeys.rs AttestationResponse.public_key",
    "kofra-account/src/passkeys.rs AttestationResponse.public_key_algorithm",
    "kofra-account/src/passkeys.rs AttestationResponse.transports",
    "kofra-account/src/passkeys.rs AuthenticationCredential.authenticator_attachment",
    "kofra-account/src/passkeys.rs AuthenticationCredential.client_extension_results",
    "kofra-account/src/passkeys.rs RegistrationCredential.authenticator_attachment",
    "kofra-account/src/passkeys.rs RegistrationCredential.client_extension_results",
];

/// An `Option` field that does not say how a missing value and a null are read.
pub fn is_bare(field: &Field) -> bool {
    let syn::Type::Path(ty) = &field.ty else {
        return false;
    };
    ty.path.segments.last().is_some_and(|s| s.ident == "Option")
        && !field.attrs.iter().any(|a| says(a, "deserialize_with"))
}

fn says(attr: &Attribute, word: &str) -> bool {
    matches!(&attr.meta, syn::Meta::List(list) if list.tokens.to_string().contains(word))
}

fn attributes(item: &Item) -> &[Attribute] {
    match item {
        Item::Fn(i) => &i.attrs,
        Item::Impl(i) => &i.attrs,
        Item::Mod(i) => &i.attrs,
        _ => &[],
    }
}

#[derive(Default)]
struct Found {
    file: String,
    bare: Vec<String>,
    calls: Vec<String>,
}

impl<'ast> Visit<'ast> for Found {
    fn visit_item(&mut self, item: &'ast Item) {
        let test = |a: &Attribute| a.path().is_ident("cfg") && says(a, "test");
        if !attributes(item).iter().any(test) {
            visit::visit_item(self, item);
        }
    }

    fn visit_item_struct(&mut self, item: &'ast syn::ItemStruct) {
        let read = |a: &Attribute| a.path().is_ident("derive") && says(a, "Deserialize");
        if !item.attrs.iter().any(read) {
            return;
        }
        for field in item.fields.iter().filter(|f| is_bare(f)) {
            let name = field.ident.as_ref().map(ToString::to_string);
            self.bare.push(format!(
                "{} {}.{}",
                self.file,
                item.ident,
                name.unwrap_or_default()
            ));
        }
    }

    fn visit_expr_call(&mut self, call: &'ast ExprCall) {
        if let syn::Expr::Path(path) = &*call.func {
            let names: Vec<String> = path
                .path
                .segments
                .iter()
                .map(|s| s.ident.to_string())
                .collect();
            let names: Vec<&str> = names.iter().map(String::as_str).collect();
            let why = match names.as_slice() {
                [.., "from_value"] | [.., "serde_path_to_error", "deserialize"] => Some(FROM_BYTES),
                ["serde_json", "from_slice" | "from_str"]
                    if self.file.starts_with("kofra-storage-mgmt/")
                        && !self.file.ends_with("/answer.rs") =>
                {
                    Some(PLANE_ANSWER)
                }
                _ => None,
            };
            if let Some(why) = why {
                self.calls
                    .push(format!("{}: `{}` {why}", self.file, names.join("::")));
            }
        }
        visit::visit_expr_call(self, call);
    }
}

fn scan(file: &str, source: &str, found: &mut Found) -> Result<(), String> {
    let parsed = syn::parse_file(source).map_err(|e| format!("{file}: {e}"))?;
    file.clone_into(&mut found.file);
    found.visit_file(&parsed);
    Ok(())
}

fn judge(found: Found, listed: &[&str]) -> Vec<String> {
    let mut out = found.calls.clone();
    for field in &found.bare {
        if !listed.contains(&field.as_str()) {
            out.push(format!(
                "{field}: a bare `Option` reads null as if it were left out"
            ));
        }
    }
    if out.len() > found.calls.len() {
        out.push(SAY_WHICH.to_owned());
    }
    for old in listed {
        if !found.bare.iter().any(|f| f == old) {
            out.push(format!(
                "{old}: no longer a bare `Option`; delete it from BARE in xtask/src/absent.rs"
            ));
        }
    }
    out
}

fn sources(dir: &Path, out: &mut Vec<PathBuf>) -> Result<(), String> {
    let entries = fs::read_dir(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    for entry in entries {
        let path = entry.map_err(|e| format!("{}: {e}", dir.display()))?.path();
        if path.is_dir() {
            sources(&path, out)?;
        } else if path.extension().is_some_and(|e| e == "rs") {
            out.push(path);
        }
    }
    Ok(())
}

pub fn problems(root: &Path) -> Result<Vec<String>, String> {
    let mut files = Vec::new();
    for dir in SCANNED {
        sources(&root.join(dir), &mut files)?;
    }
    files.sort();
    let mut found = Found::default();
    for path in files {
        let source = fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        let name = path.strip_prefix(root.join("crates")).unwrap_or(&path);
        scan(&name.to_string_lossy(), &source, &mut found)?;
    }
    Ok(judge(found, BARE))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn judged(file: &str, source: &str, listed: &[&str]) -> Vec<String> {
        let mut found = Found::default();
        scan(file, source, &mut found).expect("parses");
        judge(found, listed)
    }

    #[test]
    fn a_new_bare_option_is_refused_and_a_repaired_one_leaves_the_list() {
        let bare = "#[derive(Deserialize)] struct A { #[serde(default)] x: Option<u8> }";
        let got = judged("a.rs", bare, &[]);
        assert_eq!(got.len(), 2, "{got:?}");
        assert!(got[0].starts_with("a.rs A.x: a bare `Option`"), "{got:?}");
        assert!(got[1].contains("deserialize_present"), "{got:?}");
        assert!(judged("a.rs", bare, &["a.rs A.x"]).is_empty());

        let said = "#[derive(Deserialize)] struct A {
            #[serde(deserialize_with = \"Option::deserialize\")] x: Option<u8>,
            #[serde(default, deserialize_with = \"deserialize_present\")] y: Option<u8> }
            struct NotRead { z: Option<u8> }";
        assert!(judged("a.rs", said, &[]).is_empty());
        let got = judged("a.rs", said, &["a.rs A.x"]);
        assert_eq!(got.len(), 1);
        assert!(got[0].contains("delete it from BARE"), "{got:?}");
    }

    #[test]
    fn reading_a_parsed_value_is_refused_outside_tests() {
        let source = "fn f(v: Value) { serde_json::from_value::<A>(v); }
            fn g(v: Value) { serde_path_to_error::deserialize::<_, A>(v); }
            #[cfg(test)] mod tests { fn h(v: Value) { serde_json::from_value::<A>(v); } }";
        let got = judged("kofra-api-core/src/a.rs", source, &[]);
        assert_eq!(got.len(), 2, "{got:?}");
        assert!(got.iter().all(|m| m.contains("validate::json_body")));
    }

    #[test]
    fn only_the_answer_reader_parses_what_the_plane_sent() {
        let source = "fn f(b: &[u8]) { serde_json::from_slice::<A>(b); }";
        let got = judged("kofra-storage-mgmt/src/storage.rs", source, &[]);
        assert_eq!(got.len(), 1);
        assert!(got[0].contains("use `answer::read`"), "{got:?}");
        assert!(judged("kofra-storage-mgmt/src/answer.rs", source, &[]).is_empty());
        assert!(judged("kofra-api-core/src/problem.rs", source, &[]).is_empty());
    }
}

#[cfg(test)]
mod regressions;
