use super::*;

fn check(file: &str, source: &str) -> Vec<String> {
    let mut found = Found::default();
    scan(file, source, &mut found).expect("parses");
    judge(found, &[])
}

fn refuses(source: &str, reason: &str) {
    let errors = check("kofra-storage-mgmt/src/storage.rs", source);
    assert!(errors.iter().any(|e| e.contains(reason)), "{errors:?}");
}

#[test]
fn imported_slice_reader() {
    refuses(
        "use serde_json::from_slice; fn f() { from_slice(b); }",
        "answer::read",
    );
}

#[test]
fn renamed_slice_reader() {
    refuses(
        "use serde_json::{from_slice as read}; fn f() { read(b); }",
        "answer::read",
    );
}

#[test]
fn stream_reader() {
    refuses("fn f() { serde_json::from_reader(input); }", "answer::read");
}

#[test]
fn deserializer_constructor() {
    refuses(
        "fn f() { serde_json::Deserializer::from_slice(b); }",
        "answer::read",
    );
}

#[test]
fn value_reader_passed_as_a_function() {
    refuses(
        "fn f() { v.map(serde_json::from_value::<A>); }",
        "validate::json_body",
    );
}

#[test]
fn slice_reader_passed_as_a_function() {
    refuses(
        "fn f() { b.map(serde_json::from_slice::<A>); }",
        "answer::read",
    );
}

#[test]
fn deserialize_parsed_value() {
    refuses(
        "fn f(value: serde_json::Value) { T::deserialize(value); }",
        "validate::json_body",
    );
}

#[test]
fn variant_field() {
    refuses(
        "#[derive(Deserialize)] enum E { A { x: Option<u8> } }",
        "E::A.x",
    );
}

#[test]
fn aliased_option() {
    refuses(
        "type Maybe<T> = Option<T>; #[derive(Deserialize)] struct A { x: Maybe<u8> }",
        "A.x",
    );
}

#[test]
fn boxed_option() {
    refuses(
        "#[derive(Deserialize)] struct A { x: Box<Option<u8>> }",
        "A.x",
    );
}

#[test]
fn default_with_nullable_reader() {
    refuses(
        r#"#[derive(Deserialize)] struct A {
        #[serde(default, deserialize_with = "Option::deserialize")] x: Option<u8>
    }"#,
        "A.x",
    );
}

#[test]
fn macro_generated_struct() {
    refuses(
        "macro_rules! body { () => { #[derive(Deserialize)] struct A { x: Option<u8> } } }
        body!();",
        "cannot check",
    );
}

#[test]
fn conditional_derive() {
    refuses(
        r#"#[cfg_attr(feature = "read", derive(serde::Deserialize))] struct A { x: Option<u8> }"#,
        "A.x",
    );
}

#[test]
fn outside_test_builds() {
    refuses(
        "#[cfg(not(test))] fn f() { serde_json::from_value(v); }",
        "validate::json_body",
    );
}

#[test]
fn standalone_test() {
    let errors = check("a.rs", "#[test] fn f() { serde_json::from_value(v); }");
    assert!(errors.is_empty(), "{errors:?}");
}

#[test]
fn serde_module_reader() {
    let errors = check(
        "a.rs",
        r#"#[derive(Deserialize)] struct A {
        #[serde(with = "present")] x: Option<u8>
    }"#,
    );
    assert!(errors.is_empty(), "{errors:?}");
}

fn scan_files(case: &str, files: &[(&str, &str)]) -> Vec<String> {
    let root = std::env::temp_dir().join(format!(
        "xtask-{}-{}",
        std::process::id(),
        case.replace('/', "-")
    ));
    for path in SCANNED {
        fs::create_dir_all(root.join(path)).expect("create source directory");
    }
    for (path, source) in files {
        fs::create_dir_all(root.join(path).parent().expect("fixture parent"))
            .expect("create fixture directory");
        fs::write(root.join(path), source).expect("write fixture");
    }
    let errors = problems(&root);
    fs::remove_dir_all(root).expect("remove fixture");
    errors.expect("scan fixture")
}

fn scans(dir: &str) {
    let errors = scan_files(
        dir,
        &[(
            &format!("{dir}/input.rs"),
            "#[derive(Deserialize)] struct Probe { x: Option<u8> }",
        )],
    );
    assert!(errors.iter().any(|e| e.contains("Probe.x")), "missed {dir}");
}

fn renamed_import(case: &str, provider: &str, consumer: &str) -> Vec<String> {
    scan_files(
        case,
        &[
            (
                "crates/kofra-api-types/src/lib.rs",
                "mod provider; mod consumer;",
            ),
            ("crates/kofra-api-types/src/provider.rs", provider),
            ("crates/kofra-api-types/src/consumer.rs", consumer),
        ],
    )
    .into_iter()
    .filter(|error| error.starts_with("kofra-api-types/src/consumer.rs"))
    .collect()
}

#[test]
fn cross_file_renamed_option() {
    let consumer = "use crate::provider::Maybe as Option;
        #[derive(serde::Deserialize)] struct Probe { x: Option<u8> }";
    let good = renamed_import(
        "plain_option",
        "#[derive(serde::Deserialize)] pub struct Maybe<T>(pub T);",
        consumer,
    );
    assert!(good.is_empty(), "{good:?}");
    let bad = renamed_import("aliased_option", "pub type Maybe<T> = Option<T>;", consumer);
    assert_eq!(bad.len(), 1, "{bad:?}");
    assert!(bad[0].contains("Probe.x: a bare `Option`"), "{bad:?}");
}

#[test]
fn cross_file_renamed_from_value() {
    let consumer = "use crate::provider::read as from_value;
        fn probe(v: serde_json::Value) { let _ = from_value::<u8>(v); }";
    let good = renamed_import(
        "plain_from_value",
        "pub fn read<T>(_v: serde_json::Value) -> Option<T> { None }",
        consumer,
    );
    assert!(good.is_empty(), "{good:?}");
    let bad = renamed_import(
        "aliased_from_value",
        "pub use serde_json::from_value as read;",
        consumer,
    );
    assert_eq!(bad.len(), 1, "{bad:?}");
    assert!(bad[0].contains("validate::json_body"), "{bad:?}");
}

#[test]
fn cross_file_renamed_deserialize() {
    let consumer = "use crate::provider::Derive as Deserialize;
        #[derive(Deserialize)] struct Probe { x: Option<u8> }";
    let good = renamed_import(
        "plain_deserialize",
        "pub use serde::Serialize as Derive;",
        consumer,
    );
    assert!(good.is_empty(), "{good:?}");
    let bad = renamed_import(
        "aliased_deserialize",
        "pub use serde::Deserialize as Derive;",
        consumer,
    );
    assert_eq!(bad.len(), 1, "{bad:?}");
    assert!(bad[0].contains("Probe.x: a bare `Option`"), "{bad:?}");
}

#[test]
fn worker_sources() {
    scans("workers/kofra-api/src");
}

#[test]
fn store_sources() {
    scans("crates/kofra-store/src");
}

#[test]
fn list_macro_has_no_optional_field() {
    let source = "macro_rules! distinct_list {
        ($name:ident) => {
            #[derive(Serialize)] struct $name(Vec<u8>);
            impl Deserialize for $name {}
        }
    }
    distinct_list!(Items);";
    assert!(check("kofra-api-types/src/bounded.rs", source).is_empty());
}

#[test]
fn generic_and_byte_deserializers_keep_the_input_stream() {
    let source = "fn read<D: Deserializer>(d: D) { T::deserialize(d); }
        fn body() {
            let mut d = serde_json::Deserializer::from_slice(bytes);
            T::deserialize(serde_path_to_error::Deserializer::new(&mut d, track));
        }";
    let errors = check("a.rs", source);
    assert!(errors.is_empty(), "{errors:?}");
}

#[test]
fn local_aliases_stay_in_scope() {
    let source = "fn f() { use serde_json::from_slice as read; read(b); }
        fn g() { read(b); }";
    let errors = check("kofra-storage-mgmt/src/storage.rs", source);
    assert_eq!(errors.len(), 1, "{errors:?}");
}

#[test]
fn text_in_an_unrelated_attribute_does_not_supply_a_reader() {
    refuses(
        r#"#[derive(Deserialize)] struct A {
        #[serde(rename = "deserialize_with")] x: Option<u8>
    }"#,
        "A.x",
    );
}

#[test]
fn conditional_production_code_and_qualified_nullable_reader() {
    refuses(
        r#"#[cfg(any(test, feature = "client"))] mod client {
        #[derive(Deserialize)] struct A {
            #[serde(default)]
            #[serde(deserialize_with = "::std::option::Option::deserialize")] x: Option<u8>
        }
    }"#,
        "A.x",
    );
}

#[test]
fn reader_imported_through_a_module_alias() {
    refuses(
        "use serde_json as json; use json::from_slice as read; fn f() { read(b); }",
        "answer::read",
    );
}

#[test]
fn generated_box_cannot_use_an_option_reader() {
    let field: Field = syn::parse_quote!(x: Box<Option<u8>>);
    assert!(needs_present_reader(&field).is_err());
}

#[test]
fn generic_helper_called_on_a_value() {
    refuses(
        "fn parse<D: Deserializer>(d: D) { T::deserialize(d); }
        fn f(value: Value) { parse(value); }",
        "validate::json_body",
    );
}

#[test]
fn seed_called_on_a_value() {
    refuses(
        "fn f(value: Value) { seed.deserialize(value); }",
        "validate::json_body",
    );
}

#[test]
fn path_to_error_accepts_bytes() {
    let errors = check(
        "a.rs",
        "fn f() { let mut d = serde_json::Deserializer::from_slice(bytes);
        serde_path_to_error::deserialize(&mut d); }",
    );
    assert!(errors.is_empty(), "{errors:?}");
}

#[test]
fn conditional_default() {
    refuses(
        r#"#[derive(Deserialize)] struct A {
        #[cfg_attr(not(test), serde(default))]
        #[serde(deserialize_with = "Option::deserialize")] x: Option<u8>
    }"#,
        "A.x",
    );
}

#[test]
fn explicit_default_supplies_some() {
    let errors = check(
        "a.rs",
        r#"fn initial() -> Option<u8> { Some(3) }
        #[derive(Deserialize)] struct A {
        #[serde(default = "initial", deserialize_with = "Option::deserialize")] x: Option<u8>
    }"#,
    );
    assert!(errors.is_empty(), "{errors:?}");
}

#[test]
fn substituted_alias() {
    refuses(
        "type Wrap<T> = Box<T>; #[derive(Deserialize)] struct A { x: Wrap<Option<u8>> }",
        "A.x",
    );
}

#[test]
fn qualified_alias() {
    refuses(
        "mod types { pub type Maybe = Option<u8>; }
        #[derive(Deserialize)] struct A { x: types::Maybe }",
        "A.x",
    );
}

#[test]
fn glob_imported_alias() {
    refuses(
        "use types::*; mod types { pub type Maybe = Option<u8>; }
        #[derive(Deserialize)] struct A { x: Maybe }",
        "A.x",
    );
}

#[test]
fn composite_test_condition() {
    let errors = check(
        "a.rs",
        r#"#[cfg(all(test, feature = "extended"))]
        fn f() { serde_json::from_value(value); }"#,
    );
    assert!(errors.is_empty(), "{errors:?}");
}

#[test]
fn explicit_default_supplies_none() {
    refuses(
        r#"fn empty() -> Option<u8> { None }
        #[derive(Deserialize)] struct A {
        #[serde(default = "empty", deserialize_with = "Option::deserialize")] x: Option<u8>
    }"#,
        "both give None",
    );
}

#[test]
fn unknown_default_is_reported() {
    refuses(
        r#"#[derive(Deserialize)] struct A {
        #[serde(default = "external::initial", deserialize_with = "Option::deserialize")] x: Option<u8>
    }"#,
        "cannot check",
    );
}

#[test]
fn generic_and_seed_callers_can_forward_byte_readers() {
    let source = "fn parse<D: Deserializer>(d: D) { T::deserialize(d); }
        fn body() {
            let mut reader = serde_json::Deserializer::from_slice(bytes);
            parse(&mut reader);
            seed.deserialize(&mut reader);
        }";
    let errors = check("a.rs", source);
    assert!(errors.is_empty(), "{errors:?}");
}

#[test]
fn shadowed_stream_is_not_a_byte_reader() {
    refuses(
        "fn f() { let mut d = serde_json::Deserializer::from_slice(bytes);
        let d = value; serde_path_to_error::deserialize(d); }",
        "validate::json_body",
    );
}

#[test]
fn typed_binding_can_shadow_the_byte_reader() {
    refuses(
        "fn f() { let mut d = serde_json::Deserializer::from_slice(bytes);
        let d: Value = value; serde_path_to_error::deserialize(d); }",
        "validate::json_body",
    );
}

#[test]
fn associated_reader_cannot_forward_a_value() {
    refuses(
        "impl Request {
        fn read<'de, D: serde::Deserializer<'de>>(d: D) { serde_path_to_error::deserialize(d); }
    }
    fn run(v: serde_json::Value) { Request::read(v); }",
        "validate::json_body",
    );
}

#[test]
fn module_qualified_reader_cannot_forward_a_value() {
    refuses(
        "fn read<'de, D: serde::Deserializer<'de>>(d: D) { serde_path_to_error::deserialize(d); }
        fn run(v: serde_json::Value) { self::read(v); }",
        "validate::json_body",
    );
}

#[test]
fn nullable_alias_reader_with_a_default() {
    refuses(
        r#"type Maybe = Option<u8>;
        #[derive(Deserialize)] struct A {
            #[serde(default, deserialize_with = "Maybe::deserialize")] x: Maybe
        }"#,
        "A.x",
    );
}

#[test]
fn inferred_nullable_reader_with_a_default() {
    refuses(
        r#"#[derive(Deserialize)] struct A {
        #[serde(default, deserialize_with = "serde::Deserialize::deserialize")] x: Option<u8>
    }"#,
        "A.x",
    );
}

#[test]
fn alias_uses_its_defining_modules_imports() {
    refuses(
        "mod types {
        use std::option::Option as Opt;
        pub type Maybe = Opt<u8>;
    }
    #[derive(Deserialize)] struct A { x: types::Maybe }",
        "A.x",
    );
}

#[test]
fn path_to_error_requires_evidence_of_a_byte_stream() {
    refuses(
        "fn read<D: Deserializer>(d: D) { serde_path_to_error::deserialize(d); }",
        "cannot check",
    );
}

#[test]
fn generic_serde_readers_check_qualified_calls() {
    for call in ["Request::parse", "self::parse", "crate::parse"] {
        let source = format!(
            "fn parse<D: Deserializer>(d: D) {{ T::deserialize(d); }}
            impl Request {{ fn parse<D: Deserializer>(d: D) {{ T::deserialize(d); }} }}
            fn run(value: Value) {{ {call}(value); }}"
        );
        refuses(&source, "validate::json_body");
    }
}

#[test]
fn qualified_readers_accept_a_known_byte_stream() {
    let source = "fn read<D: Deserializer>(d: D) { T::deserialize(d); }
        impl Request { fn read<D: Deserializer>(d: D) { T::deserialize(d); } }
        fn run() {
            let mut reader = serde_json::Deserializer::from_str(text);
            self::read(&mut reader);
            Request::read(&mut reader);
        }";
    let errors = check("a.rs", source);
    assert!(errors.is_empty(), "{errors:?}");
}

#[test]
fn self_qualified_reader_in_an_impl() {
    refuses(
        "impl Request {
        fn read<D: Deserializer>(d: D) { T::deserialize(d); }
        fn run(v: Value) { Self::read(v); }
    }",
        "validate::json_body",
    );
}

#[test]
fn option_module_with_default_reads_missing_and_null_alike() {
    refuses(
        r#"#[derive(Deserialize)] struct A {
            #[serde(default, with = "Option")] x: Option<u8>
        }"#,
        "both give None",
    );
}

#[test]
fn crate_reexport_still_reads_a_plane_answer() {
    refuses(
        "use crate::serde_json; fn read(b: &[u8]) { serde_json::from_slice::<A>(b); }",
        "answer::read",
    );
}

#[test]
fn grouped_self_import_keeps_the_local_reader() {
    refuses(
        "use serde_json::{self, Value};
        fn read<'de, D: serde::Deserializer<'de>>(d: D) { T::deserialize(d); }
        fn run(v: Value) { self::read(v); }",
        "validate::json_body",
    );
}

#[test]
fn grouped_self_import_keeps_the_local_type_alias() {
    refuses(
        "use serde_json::{self, Value};
        type Maybe = Option<Value>;
        #[derive(Deserialize)] struct A { x: self::Maybe }",
        "A.x",
    );
}

#[test]
fn module_and_function_readers_with_distinct_missing_values_are_allowed() {
    let source = r#"use serde_json::{self, Value};
        type Maybe = Option<Value>;
        #[derive(Deserialize)] struct A {
            #[serde(with = "Option")] required: self::Maybe,
            #[serde(default, with = "present")] optional: Option<u8>,
            #[serde(deserialize_with = "Option::deserialize")] nullable: Option<u8>
        }"#;
    let errors = check("a.rs", source);
    assert!(errors.is_empty(), "{errors:?}");
}

#[test]
fn plane_answer_module_can_read_the_reexport() {
    let errors = check(
        "kofra-storage-mgmt/src/answer.rs",
        "use crate::serde_json; fn read(b: &[u8]) { serde_json::from_slice::<A>(b); }",
    );
    assert!(errors.is_empty(), "{errors:?}");
}

#[test]
fn typed_byte_reader_with_a_grouped_import() {
    let errors = check(
        "a.rs",
        "use serde_json::{self, Value};
        fn read<'de, D: serde::Deserializer<'de>>(d: D) { T::deserialize(d); }
        fn run(b: &[u8]) {
            let mut reader: serde_json::Deserializer<_> = serde_json::Deserializer::from_slice(b);
            self::read(&mut reader);
            serde_path_to_error::deserialize::<_, Value>(&mut reader);
        }",
    );
    assert!(errors.is_empty(), "{errors:?}");
}

#[test]
fn impl_deserializer_helper_called_with_bytes() {
    let errors = check(
        "a.rs",
        "fn read<'de>(d: impl serde::Deserializer<'de>) { T::deserialize(d); }
        fn run(b: &[u8]) {
            let mut reader = serde_json::Deserializer::from_slice(b);
            read(&mut reader);
        }",
    );
    assert!(errors.is_empty(), "{errors:?}");
}

#[test]
fn impl_deserializer_helper_called_with_value() {
    refuses(
        "fn read<'de>(d: impl serde::Deserializer<'de>) { T::deserialize(d); }
        fn run(v: Value) { self::read(v); }",
        "validate::json_body",
    );
}

#[test]
fn nested_reexport_cannot_hide_a_plane_reader() {
    refuses(
        "use crate::exports::serde_json; fn f() { serde_json::from_str(text); }",
        "answer::read",
    );
}

#[test]
fn qualified_imported_plane_reader() {
    refuses(
        "use crate::serde_json::{self as json, Value}; fn f() { self::json::from_slice(b); }",
        "answer::read",
    );
}

#[test]
fn impl_deserializer_method_cannot_forward_a_value() {
    refuses(
        "impl Read {
        fn decode<'de>(&self, d: impl serde::Deserializer<'de>) { T::deserialize(d); }
    }
    fn run(r: Read, v: Value) { r.decode(v); }",
        "validate::json_body",
    );
}

#[test]
fn crate_rename_preserves_the_original_reader_name() {
    refuses(
        "use crate::json as serde_json; fn f() { serde_json::from_slice(b); }",
        "answer::read",
    );
}

fn paired(case: &str, bad: &str, good: &str, consumer: &str, reason: &str) {
    let errors = renamed_import(&format!("{case}-bad"), bad, consumer);
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert!(errors[0].contains(reason), "{errors:?}");
    let errors = renamed_import(&format!("{case}-good"), good, consumer);
    assert!(errors.is_empty(), "{errors:?}");
}

#[test]
fn renamed_from_value() {
    paired(
        "renamed-from-value",
        "use ::serde_json as json; pub use json::from_value as read;",
        "pub fn read<T>(_value: serde_json::Value) -> Option<T> { None }",
        "use crate::provider::read as from_value;
         fn probe(value: serde_json::Value) { let _ = from_value::<u8>(value); }",
        "has already dropped a repeated field",
    );

    let errors = renamed_import(
        "unrelated-from-value",
        "pub fn from_value(_: u8) {}",
        "use crate::provider::from_value; fn probe() { from_value(0); }",
    );
    assert!(errors.is_empty(), "{errors:?}");
}

#[test]
fn relative_reexports_use_the_alias_definitions_scope() {
    paired(
        "relative-reexport",
        "mod aliases {
             use std::{boxed::Box as Heap, option::Option as Maybe};
             pub type Wrapped<T = Maybe<u8>> = Heap<T>;
         }
         pub mod exports {
             use super::{self as parent};
             pub use parent::aliases::Wrapped as Response;
         }
         pub use self::exports::Response;",
        "mod aliases {
             use std::boxed::Box as Heap;
             pub type Wrapped<T = u8> = Heap<T>;
         }
         pub mod exports {
             use super::{self as parent};
             pub use parent::aliases::Wrapped as Response;
         }
         pub use self::exports::Response;",
        "use crate::provider::Response;
         #[derive(serde::Deserialize)] struct Probe { x: Response }",
        "Probe.x: a bare `Option`",
    );
}

#[test]
fn arc_and_box_are_transparent_until_a_collection() {
    let errors = renamed_import(
        "nested-wrappers",
        "",
        r#"use std::sync::Arc as Shared;
           #[derive(serde::Deserialize)]
           struct Probe {
               bad: Shared<Box<Shared<Option<u8>>>>,
               existing: Box<Option<u8>>,
               collection: Shared<Box<Vec<Option<u8>>>>,
               #[serde(default, deserialize_with = "Shared::deserialize")]
               nullable_default: Shared<Option<u8>>,
               #[serde(deserialize_with = "Shared::deserialize")]
               explicit: Shared<Option<u8>>,
           }"#,
    );
    assert_eq!(errors.len(), 3, "{errors:?}");
    for reason in [
        "Probe.bad",
        "Probe.existing",
        "Probe.nullable_default: default",
    ] {
        assert!(errors.iter().any(|e| e.contains(reason)), "{errors:?}");
    }
}

#[test]
fn readers_in_impls_for_imported_types() {
    let consumer = "
        use crate::provider::Request as Payload;
        impl Payload {
            fn read<'de>(d: impl serde::Deserializer<'de>) {
                let _ = <u8 as serde::Deserialize>::deserialize(d);
            }
            fn bad(v: serde_json::Value) {
                Self::read(v);
                Payload::read(v);
            }
            fn good(bytes: &[u8]) {
                let mut d = serde_json::Deserializer::from_slice(bytes);
                Self::read(&mut d);
                Payload::read(&mut d);
            }
        }";
    let errors = renamed_import("imported-impl", "pub struct Request;", consumer);
    assert_eq!(errors.len(), 2, "{errors:?}");
    assert!(
        errors
            .iter()
            .all(|e| e.contains("Request::read") && e.contains("cannot check")),
        "{errors:?}"
    );
}

#[test]
fn function_macro_item_arguments() {
    let errors = renamed_import(
        "function-macro",
        "",
        "macro_rules! define { ($item:item) => { $item } }
         macro_rules! value { ($value:expr) => { $value } }
         fn checked() {
             define!(#[derive(serde::Deserialize)] struct Probe { x: Option<u8> });
             value!(1);
             stringify!(struct Example;);
         }
         #[cfg(test)]
         fn excluded() { define!(struct Probe); }",
    );
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert!(
        errors[0].contains("cannot check fields generated by `define!`"),
        "{errors:?}"
    );
}

#[test]
fn unresolved_guarded_imports() {
    let errors = renamed_import(
        "unresolved-import",
        "",
        "use crate::provider::{unknown as from_value, Unknown as Option, Derive as Deserialize};
         #[derive(serde::Deserialize)] struct Probe { x: Option<u8> }
         #[derive(Deserialize)] struct Other { x: u8 }
         fn probe(value: serde_json::Value) { from_value(value); }",
    );
    assert_eq!(errors.len(), 3, "{errors:?}");
    for reason in [
        "Probe.x: cannot check",
        "cannot resolve imported `Deserialize`",
        "cannot resolve imported reader",
    ] {
        assert!(errors.iter().any(|e| e.contains(reason)), "{errors:?}");
    }
}

#[test]
fn glob_reexports_resolve_independently_of_file_order() {
    let errors = renamed_import(
        "glob-reexport",
        "pub type Maybe = Option<u8>;",
        "pub use crate::provider::*;
         #[derive(serde::Deserialize)] struct Probe { x: crate::consumer::Maybe }",
    );
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert!(errors[0].contains("Probe.x: a bare `Option`"), "{errors:?}");
    let errors = renamed_import(
        "glob-shadowing",
        "pub type Maybe = Option<u8>;",
        "pub use crate::provider::*;
         #[derive(serde::Deserialize)] pub struct Maybe(u8);
         #[derive(serde::Deserialize)] struct Probe { x: Maybe }",
    );
    assert!(errors.is_empty(), "{errors:?}");
    let errors = renamed_import(
        "glob-private",
        "type Option<T> = Vec<T>;",
        "use crate::provider::*;
         #[derive(serde::Deserialize)] struct Probe { x: Option<u8> }",
    );
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert!(errors[0].contains("Probe.x: a bare `Option`"), "{errors:?}");
}

#[test]
fn imported_readers_and_defaults_use_the_provider() {
    let errors = renamed_import(
        "imported-functions",
        "pub fn initial() -> Option<u8> { Some(3) }
         pub fn read<'de>(d: impl serde::Deserializer<'de>) {
             let _ = <u8 as serde::Deserialize>::deserialize(d);
         }",
        r#"use crate::provider::{initial, read as parse};
           #[derive(serde::Deserialize)]
           struct Probe {
               #[serde(default = "initial", deserialize_with = "Option::deserialize")]
               x: Option<u8>,
           }
           fn bad(v: serde_json::Value) { parse(v); }
           fn good(bytes: &[u8]) {
               let mut d = serde_json::Deserializer::from_slice(bytes);
               parse(&mut d);
           }"#,
    );
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert!(
        errors[0].contains("provider::read") && errors[0].contains("cannot check"),
        "{errors:?}"
    );
}

#[test]
fn child_alias_shadows_outer_optional_import() {
    let errors = renamed_import(
        "child-alias",
        "pub type Item = Option<u8>;",
        "use crate::provider::Item as Field;
         mod child {
             type Field = u8;
             #[derive(serde::Deserialize)] struct Probe { x: Field }
         }",
    );
    assert!(errors.is_empty(), "{errors:?}");
}

#[test]
fn crate_qualified_default_resolves_in_the_defining_file() {
    let errors = scan_files(
        "local-default",
        &[(
            "crates/kofra-api-types/src/lib.rs",
            r#"mod review_defaults { pub fn some() -> Option<u8> { Some(7) } }
               use crate::review_defaults::some as review_fallback;
               #[derive(serde::Deserialize)] struct Probe {
                   #[serde(default = "crate::review_fallback", deserialize_with = "Option::deserialize")]
                   x: Option<u8>,
               }"#,
        )],
    );
    assert!(!errors.iter().any(|e| e.contains("Probe.x")), "{errors:?}");
}

#[test]
fn function_names_do_not_hide_optional_types() {
    for (case, imports) in [
        ("function", "fn Option() {}"),
        ("value-first", "use crate::value::*; use crate::ty::*;"),
        ("type-first", "use crate::ty::*; use crate::value::*;"),
    ] {
        let source =
            format!("{imports} #[derive(serde::Deserialize)] struct Probe {{ x: Option<u8> }}");
        let errors = scan_files(
            case,
            &[
                ("crates/kofra-api-types/src/value.rs", "pub fn Option() {}"),
                (
                    "crates/kofra-api-types/src/ty.rs",
                    "pub use std::option::Option;",
                ),
                ("crates/kofra-api-types/src/input.rs", &source),
            ],
        );
        assert!(
            errors.iter().any(|e| e.contains("Probe.x: a bare")),
            "{case}: {errors:?}"
        );
    }
}

#[test]
fn prelude_option_is_optional_even_when_renamed() {
    let errors = renamed_import(
        "prelude",
        "pub use core::prelude::rust_2021::Option as Maybe;",
        "use crate::provider::Maybe;
         #[derive(serde::Deserialize)] struct Probe { x: std::prelude::v1::Option<i32>, y: Maybe<i32> }",
    );
    assert_eq!(errors.len(), 2, "{errors:?}");
}

#[test]
fn block_items_shadow_imports_only_inside_the_block() {
    let errors = renamed_import(
        "block-items",
        "pub use serde_json::from_value as decode; pub type Field = u8;",
        "use crate::provider::{decode as from_value, Field};
         fn local() {
             fn from_value(_: u8) {}
             from_value(4);
             type Field = Option<u8>;
             #[derive(serde::Deserialize)] struct Inner { x: Field }
         }
         fn outside(v: serde_json::Value) { from_value(v); }
         #[derive(serde::Deserialize)] struct Outer { x: Field }",
    );
    assert_eq!(errors.len(), 2, "{errors:?}");
    assert!(
        errors.iter().any(|e| e.contains("Inner.x: a bare")),
        "{errors:?}"
    );
    assert!(
        errors.iter().any(|e| e.contains("validate::json_body")),
        "{errors:?}"
    );
}

#[test]
fn generic_and_inferred_unresolved_calls_agree() {
    let errors = renamed_import(
        "generic",
        "",
        "use crate::provider::read as from_value;
         fn read(v: serde_json::Value) { from_value(v); from_value::<i32>(v); }",
    );
    assert_eq!(errors.len(), 2, "{errors:?}");
    assert!(
        errors
            .iter()
            .all(|e| e.contains("cannot resolve imported reader"))
    );
}

#[test]
fn stringify_is_text_even_with_a_derive_attribute() {
    let errors = check(
        "a.rs",
        "fn f() { stringify!(#[derive(serde::Deserialize)] struct Probe { x: Option<i32> }); }",
    );
    assert!(errors.is_empty(), "{errors:?}");
}

#[test]
fn nullable_defaults_and_prelude_boxes_ignore_value_names() {
    let errors = renamed_import(
        "nullable-values",
        "pub fn unrelated() {}",
        r#"
        fn Option() {}
        #[derive(serde::Deserialize)] struct Probe {
            #[serde(default, deserialize_with="Option::deserialize")] x: Option<u8>,
            y: std::prelude::rust_2024::Box<Option<u8>>,
        }"#,
    );
    assert_eq!(errors.len(), 2, "{errors:?}");
    let errors = renamed_import(
        "imported-value",
        "pub fn unrelated() {}",
        r#"
        use crate::provider::unrelated as Option;
        #[derive(serde::Deserialize)] struct Probe {
            #[serde(deserialize_with="Option::deserialize")] x: Option<u8>,
        }"#,
    );
    assert!(errors.is_empty(), "{errors:?}");
}

#[test]
fn module_qualified_items_ignore_block_shadowing() {
    for (case, outer, inner, expected) in [
        ("module-optional", "Option<u8>", "u8", 2),
        ("module-required", "u8", "Option<u8>", 1),
    ] {
        let errors = renamed_import(
            case,
            &format!("pub type Field={outer}; pub use serde_json::from_value as decode;"),
            &format!(
                "use crate::provider::{{decode as from_value, Field}};
              fn f(v: serde_json::Value) {{
                fn from_value(_: u8) {{}}
                type Field={inner};
                #[derive(serde::Deserialize)] struct Probe {{ x: self::Field }}
                let _ = self::from_value::<u8>(v);
              }}"
            ),
        );
        assert_eq!(errors.len(), expected, "{errors:?}");
        assert!(
            errors.iter().any(|e| e.contains("validate::json_body")),
            "{errors:?}"
        );
    }
}

#[test]
fn locally_defined_stringify_can_emit_items() {
    let errors = check(
        "a.rs",
        "fn f() {
        stringify!(#[derive(serde::Deserialize)] struct Before { x: Option<u8> });
        {
        macro_rules! stringify { ($item:item) => { $item } }
        stringify!{#[derive(serde::Deserialize)] struct Probe { x: Option<u8> }}
        std::stringify!(#[derive(serde::Deserialize)] struct Text { x: Option<u8> });
        }
        stringify!(#[derive(serde::Deserialize)] struct After { x: Option<u8> });
    }",
    );
    assert_eq!(errors.len(), 1, "{errors:?}");
}

#[test]
fn qualified_unresolved_reader_is_reported() {
    let errors = renamed_import(
        "qualified-unresolved",
        "",
        "use crate::provider::read as from_value;
        fn f(v: serde_json::Value) { self::from_value::<i32>(v); }",
    );
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert!(errors[0].contains("cannot resolve imported reader"));
}

#[test]
fn reader_and_derive_globs_ignore_unrelated_namespaces() {
    for (case, imports) in [
        ("values-first", "use crate::values::*; use crate::types::*;"),
        ("types-first", "use crate::types::*; use crate::values::*;"),
    ] {
        let input = format!(
            "{imports}
            #[derive(Decode)] struct Probe {{ x: Option<u8> }}
            fn run(v: serde_json::Value) {{ let _ = decode::<u8>(v); }}"
        );
        let errors = scan_files(
            case,
            &[
                (
                    "crates/kofra-api-types/src/values.rs",
                    "pub use serde_json::from_value as decode; pub fn Decode() {}",
                ),
                (
                    "crates/kofra-api-types/src/types.rs",
                    "pub type decode = u8; pub use serde::Deserialize as Decode;",
                ),
                ("crates/kofra-api-types/src/input.rs", &input),
            ],
        );
        for reason in ["Probe.x: a bare", "validate::json_body"] {
            assert!(
                errors.iter().any(|e| e.contains(reason)),
                "{case}: {errors:?}"
            );
        }
    }
}

#[test]
fn alias_bodies_keep_their_declaration_scope() {
    for source in [
        "type Column=Option<u8>;fn run(){type Option<T>=Vec<T>; FIELD }",
        "type Column=Box<Option<u8>>;fn run(){type Box<T>=Vec<T>; FIELD }",
        "fn run(){type Column=Option<u8>;{type Option<T>=Vec<T>; FIELD }}",
        "type Column=Option<u8>;fn run(){type Option<T>=Vec<T>; #[derive(serde::Deserialize)] struct Probe { x:self::Column } }",
    ] {
        let input = source.replace(
            "FIELD",
            "#[derive(serde::Deserialize)] struct Probe { x: Column }",
        );
        let errors = renamed_import("alias-scope", "", &input);
        assert_eq!(errors.len(), 1, "{source} {errors:?}");
    }
}

#[test]
fn reexported_globs_work_in_blocks_and_modules() {
    for imports in [
        "use crate::values::*; use crate::types::*;",
        "use crate::types::*; use crate::values::*;",
    ] {
        let body = format!(
            "{imports} #[derive(Decode)] struct Probe {{ x: Option<u8> }} fn run(v:serde_json::Value) {{ decode::<u8>(v); }}"
        );
        for input in [body.clone(), format!("fn outer() {{ {body} }}")] {
            let errors = scan_files(
                "glob-context",
                &[
                    (
                        "crates/kofra-api-types/src/values.rs",
                        "pub use std::mem::drop as Option; pub use serde_json::from_value as decode; pub type Decode=u8;",
                    ),
                    (
                        "crates/kofra-api-types/src/types.rs",
                        "pub use core::option::Option; pub use crate::aliases::Number as decode; pub use serde::Deserialize as Decode;",
                    ),
                    (
                        "crates/kofra-api-types/src/aliases.rs",
                        "pub type Number=u8;",
                    ),
                    ("crates/kofra-api-types/src/input.rs", &input),
                ],
            );
            for reason in ["Probe.x: a bare", "validate::json_body"] {
                assert!(
                    errors.iter().any(|e| e.contains(reason)),
                    "{input}: {reason}"
                );
            }
        }
    }
}

#[test]
fn stringify_uses_the_macro_namespace_and_parent_scope() {
    let source = "fn f(){ stringify!{#[derive(serde::Deserialize)] struct Probe {x:Option<u8>}} }";
    assert!(
        renamed_import(
            "text",
            "pub fn text() {}",
            &format!("use crate::provider::text as stringify; {source}")
        )
        .is_empty()
    );
    let errors = scan_files(
        "inherited-macro",
        &[
            (
                "crates/kofra-api-types/src/lib.rs",
                "macro_rules! stringify { ($item:item) => { $item } } mod child;",
            ),
            ("crates/kofra-api-types/src/child.rs", source),
        ],
    );
    assert!(errors.iter().any(|e| e.contains("child.rs")));
}

#[test]
fn constant_imports_do_not_hide_types() {
    assert!(renamed_import("constant","pub const X:u8=1;",r#"use crate::provider::X as Option;
    #[derive(serde::Deserialize)] struct Probe {#[serde(deserialize_with="Option::deserialize")] x:Option<u8>}"#).is_empty());
}
#[test]
fn renamed_unknown_option_is_unresolved() {
    assert_eq!(renamed_import("unknown-option","","use crate::provider::Option as Opt; #[derive(serde::Deserialize)] struct Probe {x:Opt<u8>}").len(),1);
}
#[test]
fn impl_reader_via_type_alias() {
    let errors = renamed_import(
        "impl-alias",
        "pub struct Message; impl Message {pub fn read<D:serde::Deserializer<'static>>(d:D) {}}",
        "use crate::provider::Message; type Alias=Message; fn run(v:serde_json::Value){Alias::read(v);}",
    );
    assert_eq!(errors.len(), 1, "{errors:?}");
}

#[test]
fn out_of_line_test_module_is_excluded_only_when_never_production() {
    for (case, declaration, expected) in [
        ("test-child", "#[cfg(test)] mod child;", false),
        (
            "both-child",
            "#[cfg(test)] mod child; #[cfg(not(test))] mod child;",
            true,
        ),
        ("prod-child", "mod child;", true),
    ] {
        let errors = scan_files(
            case,
            &[
                ("crates/kofra-api-types/src/lib.rs", declaration),
                (
                    "crates/kofra-api-types/src/child.rs",
                    "#[derive(serde::Deserialize)] struct Probe { x:Option<u8> }",
                ),
            ],
        );
        assert_eq!(
            errors.iter().any(|e| e.contains("child.rs Probe.x")),
            expected
        );
    }
}

#[test]
fn inline_production_module_keeps_children_in_scope() {
    let errors = scan_files(
        "mixed-inline",
        &[
            (
                "crates/kofra-api-types/src/lib.rs",
                "#[cfg(test)] mod b; #[cfg(not(test))] mod b { mod child; }",
            ),
            (
                "crates/kofra-api-types/src/b/child.rs",
                "fn run(v:serde_json::Value){serde_json::from_value::<u8>(v);}",
            ),
        ],
    );
    assert!(errors.iter().any(|e| e.contains("validate::json_body")));
}

#[test]
fn imported_values_and_types_leave_builtins_visible() {
    for import in ["use crate::provider::*;", "use std::mem::drop as Option;"] {
        let errors = renamed_import(
            "value-option",
            "pub use std::mem::drop as Option;",
            &format!("{import} #[derive(serde::Deserialize)] struct Probe {{ x: Option<u8> }}"),
        );
        assert_eq!(errors.len(), 1, "{import}: {errors:?}");
    }
    assert!(renamed_import("type-stringify","pub struct Text {x:u8}","use crate::provider::Text as stringify; fn f(){ stringify!{#[derive(serde::Deserialize)] struct Probe {x:Option<u8>}} }").is_empty());
}

#[test]
fn explicit_derive_beats_a_glob_in_both_orders() {
    for imports in [
        "use crate::provider::*; use crate::other::Alias as Deserialize;",
        "use crate::other::Alias as Deserialize; use crate::provider::*;",
    ] {
        let errors = scan_files(
            "explicit-derive",
            &[
                (
                    "crates/kofra-api-types/src/provider.rs",
                    "pub use serde::Deserialize;",
                ),
                (
                    "crates/kofra-api-types/src/other.rs",
                    "pub use serde::Serialize as Alias;",
                ),
                (
                    "crates/kofra-api-types/src/input.rs",
                    &format!("{imports} #[derive(Deserialize)] struct Probe {{ x: Option<u8> }}"),
                ),
            ],
        );
        assert!(!errors.iter().any(|e| e.contains("Probe.x")));
    }
}

#[test]
fn globbed_types_cannot_hide_reader_values() {
    for ty in ["pub enum decode {}", "pub struct decode { x:u8 }"] {
        for imports in [
            "use crate::types::*; use crate::values::*;",
            "use crate::values::*; use crate::types::*;",
        ] {
            let errors = scan_files(
                "glob-readers",
                &[
                    ("crates/kofra-api-types/src/types.rs", ty),
                    (
                        "crates/kofra-api-types/src/values.rs",
                        "pub use serde_json::from_value as decode;",
                    ),
                    (
                        "crates/kofra-api-types/src/input.rs",
                        &format!("{imports} fn run(v:serde_json::Value) {{decode::<u8>(v);}}"),
                    ),
                ],
            );
            assert!(
                errors.iter().any(|e| e.contains("validate::json_body")),
                "{ty} {imports}"
            );
        }
    }
}

#[test]
fn block_globs_shadow_outer_items() {
    for (inner, outer, count) in [("Option<u8>", "u8", 2), ("u8", "Option<u8>", 1)] {
        let errors = renamed_import(
            "block-glob",
            &format!("pub type Column={inner}; pub use serde_json::from_value as decode;"),
            &format!(
                "type Column={outer}; fn decode(_:u8){{}} fn f(v:serde_json::Value){{ use crate::provider::*; #[derive(serde::Deserialize)] struct Probe {{x:Column}} decode::<u8>(v); }}"
            ),
        );
        assert_eq!(errors.len(), count, "{errors:?}");
        assert!(errors.iter().any(|e| e.contains("validate::json_body")));
    }
}

#[test]
fn bindings_hide_readers_only_for_their_scope() {
    let errors = renamed_import(
        "local-reader",
        "pub use serde_json::from_value as decode;",
        "use crate::provider::decode;
        fn f(decode:fn(u8)){decode(0);}
        fn g(v:serde_json::Value){ {let decode=|x:u8| x; decode(1);} decode::<u8>(v); }",
    );
    assert_eq!(errors.len(), 1, "{errors:?}");
}

#[test]
fn inline_children_override_test_file_declarations() {
    let errors = scan_files(
        "mixed-child",
        &[
            (
                "crates/kofra-api-types/src/lib.rs",
                "#[cfg(test)] mod a; #[cfg(not(test))] mod a { mod child; }",
            ),
            ("crates/kofra-api-types/src/a.rs", "#[cfg(test)] mod child;"),
            (
                "crates/kofra-api-types/src/a/child.rs",
                "#[derive(serde::Deserialize)] struct Packet { item: Option<u16> }",
            ),
        ],
    );
    assert!(errors.iter().any(|e| e.contains("Packet.item")));
}

#[test]
fn inner_imports_hide_parameters_and_locals() {
    for import in [
        "use crate::provider::*;",
        "use crate::provider::read;",
        "use serde_json::from_value as read;",
    ] {
        let errors=renamed_import("reverse-shadow","pub use serde_json::from_value as read;",&format!("
        fn f(read:fn(u8),v:serde_json::Value) {{ {{ {import} let _:Result<u8,_>=read(v); }} read(1); }}
        fn g(v:serde_json::Value) {{ let read=|x:u8|x; {{ {import} let _:Result<u8,_>=read(v); }} read(1); }}
        fn h(v:serde_json::Value) {{ let _=|read:fn(u8)| {{ {import} let _:Result<u8,_>=read(v); }}; }}"));
        assert_eq!(errors.len(), 3, "{import}: {errors:?}");
    }
}

#[test]
fn external_values_cannot_replace_the_option_type() {
    for value in [
        "std::mem::size_of",
        "std::cmp::min",
        "std::f32::consts::PI",
        "serde_json::from_value",
    ] {
        for import in ["use crate::provider::*;", "use crate::provider::Option;"] {
            let errors = renamed_import(
                "external-value",
                &format!("pub use {value} as Option;"),
                &format!("{import} #[derive(serde::Deserialize)] struct Probe {{ x:Option<u8> }}"),
            );
            assert_eq!(errors.len(), 1, "{value} {import}");
            assert!(
                errors[0].contains("Probe.x: a bare"),
                "{value} {import}: {errors:?}"
            );
        }
    }
}

#[test]
fn explicit_imports_can_bind_distinct_namespaces() {
    let values = "use crate::provider::{load as from_value, f as Option};";
    let types = "use crate::provider::{Tag as from_value, List as Option, Tag as Deserialize};";
    for imports in [format!("{values}{types}"), format!("{types}{values}")] {
        let errors = renamed_import(
            "explicit-namespaces",
            "pub use serde_json::from_value as load; pub fn f(){} pub enum Tag{} pub type List<T>=Vec<T>; pub use serde::Deserialize;",
            &format!(
                "{imports} use crate::provider::*;
            #[derive(Deserialize)] struct Probe {{ valid:Option<u8>, bad:std::option::Option<u8> }}
            fn run(v:serde_json::Value){{from_value::<u8>(v);}}"
            ),
        );
        assert!(
            errors.iter().any(|e| e.contains("validate::json_body")),
            "{errors:?}"
        );
        assert!(errors.iter().any(|e| e.contains("Probe.bad")), "{errors:?}");
        assert!(
            !errors.iter().any(|e| e.contains("Probe.valid")),
            "{errors:?}"
        );
    }
}

#[test]
fn imported_macro_can_shadow_stringify() {
    let errors = renamed_import(
        "macro-import",
        "macro_rules! emit { ($item:item) => { $item } } pub(crate) use emit;",
        "use crate::provider::emit as stringify; fn f(){ stringify!{#[derive(serde::Deserialize)] struct Probe {x:Option<u8>}} }",
    );
    assert_eq!(errors.len(), 1, "{errors:?}");
}

#[test]
fn imported_named_struct_keeps_its_associated_reader() {
    let errors=renamed_import("named-impl",
        "pub struct Request { x:u8 } impl Request { pub fn read<'de>(d: impl serde::Deserializer<'de>) {} }",
        "use crate::provider::Request as Payload;
         fn bad(v:serde_json::Value){Payload::read(v);}
         fn good(bytes:&[u8]) {let mut d=serde_json::Deserializer::from_slice(bytes); Payload::read(&mut d);}");
    assert_eq!(errors.len(), 1, "{errors:?}");
}

#[test]
fn modules_and_values_cannot_displace_readers_and_derives() {
    let unrelated = "use crate::provider::Tag as from_value; use std::mem::drop as Deserialize;";
    for guarded in [
        "use serde_json::from_value; use serde::Deserialize;",
        "use crate::provider::{read as from_value, Decode as Deserialize};",
    ] {
        for imports in [
            format!("{unrelated}{guarded}"),
            format!("{guarded}{unrelated}"),
        ] {
            let errors = renamed_import(
                "module-order",
                "pub mod Tag {} pub use serde_json::from_value as read; pub use serde::Deserialize as Decode;",
                &format!(
                    "{imports} #[derive(Deserialize)] struct Probe {{x:Option<u8>}} fn run(v:serde_json::Value) {{from_value::<u8>(v);}}"
                ),
            );
            for reason in ["Probe.x: a bare", "validate::json_body"] {
                assert!(
                    errors.iter().any(|e| e.contains(reason)),
                    "{imports} {errors:?}"
                );
            }
        }
    }
}

#[test]
fn external_types_and_value_only_reexports() {
    let errors = renamed_import(
        "external-types",
        "pub use std::collections::VecDeque as Queue; pub use std::result::Result as Outcome;",
        "use crate::provider::Queue as Option; #[derive(serde::Deserialize)] struct Probe {x:Option<u8>} fn f(){use crate::provider::Outcome as Option; #[derive(serde::Deserialize)] struct Inner {x:Option<u8,u8>}}",
    );
    assert!(errors.is_empty(), "{errors:?}");
    for import in [
        "use crate::provider::*;",
        "use crate::provider::{Box,Option};",
    ] {
        let errors = renamed_import(
            "external-box",
            "pub use std::mem::drop as Box; pub use std::cmp::min as Option;",
            &format!(
                r#"{import} #[derive(serde::Deserialize)] struct Probe {{ x:Box<Option<u8>>, #[serde(deserialize_with="Option::deserialize")] valid:Option<u8> }}"#
            ),
        );
        assert_eq!(errors.len(), 1, "{errors:?}");
        assert!(errors[0].contains("Probe.x: a bare"), "{errors:?}");
    }
}

#[test]
fn pattern_bindings_end_at_their_branch() {
    let errors = renamed_import(
        "pattern-shadow",
        "pub use serde_json::from_value as decode;",
        "use crate::provider::decode;
        fn f((decode,):(fn(u8),)){decode(1);}
        fn g(cb:Option<fn(u8)>,v:serde_json::Value){
            let _=|(decode,):(fn(u8),)|decode(2);
            if let Some(decode)=cb {decode(3);}
            match cb {Some(decode)=>decode(4),None=>{}}
            for decode in cb {decode(5);}
            decode::<u8>(v);
        }",
    );
    assert_eq!(errors.len(), 1, "{errors:?}");
}

#[test]
fn module_macro_only_shadows_after_definition() {
    let errors = renamed_import(
        "late-stringify",
        "",
        "fn before(){stringify!{#[derive(serde::Deserialize)] struct Text {x:Option<u8>}}}
        macro_rules! stringify { ($item:item) => { $item } }
        fn after(){stringify!{#[derive(serde::Deserialize)] struct Real {x:Option<u8>}}}",
    );
    assert_eq!(errors.len(), 1, "{errors:?}");
}

#[test]
fn globbed_named_struct_keeps_its_reader() {
    let errors = renamed_import(
        "globbed-reader",
        "pub struct Request { x:u8 } impl Request { pub fn read<'de>(d: impl serde::Deserializer<'de>) {} }",
        "use crate::provider::*; fn bad(v:serde_json::Value){Request::read(v);} fn good(bytes:&[u8]) {let mut d=serde_json::Deserializer::from_slice(bytes); Request::read(&mut d);}",
    );
    assert_eq!(errors.len(), 1, "{errors:?}");
}

#[test]
fn external_type_import_order_preserves_value_reader() {
    for value in [
        "use serde_json::from_value;",
        "use crate::provider::read as from_value;",
    ] {
        let ty = "use std::collections::VecDeque as from_value;";
        for imports in [format!("{ty}{value}"), format!("{value}{ty}")] {
            let input =
                format!("{imports} fn run(v:serde_json::Value) {{ let _=from_value::<u8>(v); }}");
            let errors = renamed_import(
                "external-reader",
                "pub use serde_json::from_value as read;",
                &input,
            );
            assert!(
                errors.iter().any(|e| e.contains("validate::json_body")),
                "{imports} {errors:?}"
            );
        }
    }
}

#[test]
fn inner_types_preserve_outer_values_and_derives() {
    for item in [
        "struct decode{x:u8}",
        "enum decode{}",
        "mod decode{}",
        "use crate::provider::Tag as decode;",
    ] {
        let input = format!(
            "use serde_json::from_value as decode; use crate::provider::Decode as Deserialize;
            fn run(v:serde_json::Value) {{ {item} use crate::provider::Tag as Deserialize;
            #[derive(Deserialize)] struct Probe {{x:Option<u8>}} decode::<u8>(v); }}"
        );
        for (derive, count) in [("Deserialize", 2), ("Serialize", 1)] {
            let errors = renamed_import(
                "block-types",
                &format!("pub enum Tag{{}} pub use serde::{derive} as Decode;"),
                &input,
            );
            assert_eq!(errors.len(), count, "{item} {derive} {errors:?}");
            assert!(errors.iter().any(|e| e.contains("validate::json_body")));
        }
    }
}

#[test]
fn test_files_cannot_supply_inline_production_names() {
    for layout in [
        "crates/kofra-api-types/src/review.rs",
        "crates/kofra-api-types/src/review/mod.rs",
    ] {
        for (production, test, expected) in [("Option", "Vec", true), ("Vec", "Option", false)] {
            let errors = scan_files(
                "mixed-alias",
                &[
                    (
                        "crates/kofra-api-types/src/lib.rs",
                        &format!(
                            "#[cfg(test)] mod review; #[cfg(not(test))] mod review {{pub type Slot={production}<u8>; pub use serde::Deserialize as Decode; mod child;}}"
                        ),
                    ),
                    (
                        layout,
                        &format!(
                            "pub type Slot={test}<u8>; pub use serde::Serialize as Decode; #[derive(serde::Deserialize)] struct TestOnly{{x:Option<u8>}}"
                        ),
                    ),
                    (
                        "crates/kofra-api-types/src/review/child.rs",
                        "use super::{Slot,Decode}; #[derive(Decode)] struct Probe {x:Slot}",
                    ),
                ],
            );
            assert!(!errors.iter().any(|e| e.contains("TestOnly.x")));
            assert_eq!(
                errors.iter().any(|e| e.contains("Probe.x: a bare")),
                expected,
                "{layout} {production}"
            );
        }
    }
}

#[test]
fn primitive_static_and_macro_imports_respect_field_types() {
    let source = "pub use std::primitive::u32 as Count; pub static N:u8=0; macro_rules! emit { ($item:item)=>{$item} } pub(crate) use emit;";
    for import in [
        "use std::primitive::u32 as Option;",
        "use crate::provider::Count as Option;",
    ] {
        let errors = renamed_import(
            "primitive",
            source,
            &format!("{import} #[derive(serde::Deserialize)] struct Probe{{x:Option}}"),
        );
        assert!(errors.is_empty(), "{errors:?}");
    }
    for value in ["N", "emit"] {
        let errors = renamed_import(
            "non-type",
            source,
            &format!(
                r#"use crate::provider::{value} as Option; #[derive(serde::Deserialize)] struct Probe{{ #[serde(deserialize_with="Option::deserialize")] x:Option<u8>, y:Option<u8> }}"#
            ),
        );
        assert_eq!(errors.len(), 1, "{value} {errors:?}");
        assert!(errors[0].contains("Probe.y: a bare"), "{value} {errors:?}");
    }
}

#[test]
fn imported_macro_survives_same_name_type() {
    for imports in [
        "emit as stringify, Tag as stringify",
        "Tag as stringify, emit as stringify",
    ] {
        let errors = renamed_import(
            "macro-type",
            "pub enum Tag{} macro_rules! emit { ($item:item)=>{$item} } pub(crate) use emit;",
            &format!(
                "use crate::provider::{{{imports}}}; fn f(){{ stringify!{{#[derive(serde::Deserialize)] struct Probe{{x:Option<u8>}}}} }}"
            ),
        );
        assert_eq!(errors.len(), 1, "{imports} {errors:?}");
        assert!(
            errors[0].contains("generated by `stringify!`"),
            "{errors:?}"
        );
    }
}

const READER_PAIR: &str = "
    pub use serde_json::from_value as load;
    pub fn noop<T>(_:serde_json::Value)->Vec<T>{Vec::new()}
    pub use serde_json::Value as Data;
    macro_rules! give { () => {} } pub(crate) use give;";

#[test]
fn inner_value_import_wins_even_with_a_same_named_type() {
    for declaration in [
        "struct from_value { n:u8 }",
        "enum from_value {}",
        "mod from_value {}",
        "use crate::provider::Data as from_value;",
    ] {
        for (outer, inner, expected) in [("noop", "load", 1), ("load", "noop", 0)] {
            let input = format!(
                "use crate::provider::{outer} as from_value;
                fn run(v:serde_json::Value) {{
                    {declaration}
                    use crate::provider::{inner} as from_value;
                    let _=from_value::<u16>(v);
                }}"
            );
            let errors = renamed_import("inner-type-value", READER_PAIR, &input);
            assert_eq!(errors.len(), expected, "{declaration} {inner} {errors:?}");
            assert!(errors.iter().all(|e| e.contains("validate::json_body")));
        }
    }
}

#[test]
fn external_types_and_macros_leave_function_imports_intact() {
    for other in [
        "use serde_json::Value as from_value;",
        "use crate::provider::Data as from_value;",
        "use crate::provider::give as from_value;",
    ] {
        for (reader, count) in [
            ("serde_json::from_value", 1),
            ("crate::provider::load", 1),
            ("crate::provider::noop", 0),
        ] {
            let value = format!("use {reader} as from_value;");
            for imports in [format!("{other}{value}"), format!("{value}{other}")] {
                let input =
                    format!("{imports} fn run(v:serde_json::Value){{let _=from_value::<u8>(v);}}");
                let errors = renamed_import("competing-reader", READER_PAIR, &input);
                assert_eq!(errors.len(), count, "{imports} {errors:?}");
                assert!(
                    errors.iter().all(|e| e.contains("validate::json_body")),
                    "{imports} {errors:?}"
                );
            }
        }
    }
}

#[test]
fn callable_constants_shadow_readers_only_inside_the_block() {
    for kind in ["static", "const"] {
        let input = format!(
            "use crate::provider::load as from_value;
            fn run(v:serde_json::Value) {{
                {{ {kind} from_value:fn(u8)=|_|{{}}; from_value(1); }}
                let _=from_value::<u16>(v);
            }}"
        );
        let errors = renamed_import("callable-value", READER_PAIR, &input);
        assert_eq!(errors.len(), 1, "{kind} {errors:?}");
        assert!(errors[0].contains("validate::json_body"));
    }
}

#[test]
fn glob_supplies_a_reader_only_without_a_local_value() {
    for (local, count) in [
        ("", 1),
        ("fn decode(_:serde_json::Value)->Result<u8,()>{Ok(1)}", 0),
    ] {
        let errors = renamed_import(
            "local-glob-value",
            "pub use serde_json::from_value as decode;",
            &format!(
                "fn f(v:serde_json::Value){{struct decode{{x:u8}} {local} use crate::provider::*; let _:Result<u8,_>=decode(v);}}"
            ),
        );
        assert_eq!(errors.len(), count, "{local} {errors:?}");
        assert!(errors.iter().all(|e| e.contains("validate::json_body")));
    }
}

#[test]
fn nested_type_only_scope_preserves_the_nearest_value() {
    for outer in [
        "const from_value:fn(u8)=|_|{};",
        "static from_value:fn(u8)=|_|{};",
        "fn from_value(_:u8){}",
    ] {
        for ty in [
            "struct from_value {x:u8}",
            "enum from_value {}",
            "mod from_value {}",
        ] {
            for import in ["use serde_json::from_value;", "use crate::provider::*;"] {
                let input = format!(
                    "{outer} fn f(v:serde_json::Value){{
                    {import} {{ {ty} let _=from_value::<u8>(v); }}
                }} fn restored(){{ from_value(1); }}"
                );
                let errors =
                    renamed_import("nested-value", "pub use serde_json::from_value;", &input);
                assert_eq!(errors.len(), 1, "{input}: {errors:?}");
                assert!(errors[0].contains("validate::json_body"));
            }
        }
    }
}

const RENAMED_MACRO: &str = "
    macro_rules! other { ($item:item) => { $item } }
    pub(crate) use other as emit;
    pub(crate) use other as Option;
    pub(crate) use other as Box;
    pub use serde_json::from_value as read;
    pub fn noop<T>(_:serde_json::Value)->Vec<T>{Vec::new()}";

#[test]
fn renamed_macro_reexports_leave_prelude_types_visible() {
    for import in [
        "use crate::provider::{Box,Option};",
        "use crate::provider::*;",
    ] {
        let input = format!(
            "fn f(){{ {import} #[derive(serde::Deserialize)] struct Packet {{ x:Box<Option<u8>> }} }}"
        );
        let errors = renamed_import("macro-prelude", RENAMED_MACRO, &input);
        assert_eq!(errors.len(), 1, "{import}: {errors:?}");
        assert!(errors[0].contains("Packet.x: a bare"), "{errors:?}");
    }
}

#[test]
fn renamed_macro_and_reader_are_independent() {
    let other = "use crate::provider::emit as from_value;";
    for (reader, count) in [
        ("serde_json::from_value", 1),
        ("crate::provider::read", 1),
        ("crate::provider::noop", 0),
    ] {
        let value = format!("use {reader} as from_value;");
        for imports in [format!("{other}{value}"), format!("{value}{other}")] {
            let input =
                format!("{imports} fn run(v:serde_json::Value){{let _=from_value::<u8>(v);}}");
            let errors = renamed_import("renamed-macro-reader", RENAMED_MACRO, &input);
            assert_eq!(errors.len(), count, "{imports} {errors:?}");
            assert!(
                errors.iter().all(|e| e.contains("validate::json_body")),
                "{errors:?}"
            );
        }
    }
}

#[test]
fn renamed_macro_can_emit_items_under_a_builtin_name() {
    let errors = renamed_import(
        "renamed-emit",
        RENAMED_MACRO,
        "use crate::provider::emit as stringify; fn run(){stringify!{#[derive(serde::Deserialize)] struct Packet{x:Option<u8>}}}",
    );
    assert_eq!(errors.len(), 1, "{errors:?}");
}

#[test]
fn macro_import_does_not_replace_an_outer_derive() {
    let errors = renamed_import(
        "macro-derive",
        "macro_rules! out {()=>{}} pub(crate) use out as Deserialize;",
        "use serde::Deserialize; fn run(){use crate::provider::Deserialize; #[derive(Deserialize)] struct Packet{x:Option<u8>}}",
    );
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert!(errors[0].contains("Packet.x: a bare"), "{errors:?}");
}

#[test]
fn serde_traits_cannot_replace_value_imports() {
    let provider = "pub use serde::Deserialize as Decode; pub use serde_json::from_value as load; pub fn noop<T>(_:serde_json::Value)->Vec<T>{Vec::new()}";
    let ty = "use crate::provider::Decode as from_value;";
    for (reader, count) in [
        ("serde_json::from_value", 1),
        ("crate::provider::load", 1),
        ("crate::provider::noop", 0),
    ] {
        let value = format!("use {reader} as from_value;");
        for imports in [format!("{ty}{value}"), format!("{value}{ty}")] {
            let input =
                format!("{imports} fn run(v:serde_json::Value){{let _=from_value::<u16>(v);}}");
            let errors = renamed_import("trait-reader", provider, &input);
            assert_eq!(errors.len(), count, "{imports} {errors:?}");
            assert!(
                errors.iter().all(|e| e.contains("validate::json_body")),
                "{errors:?}"
            );
        }
    }
}

#[test]
fn external_functions_do_not_replace_renamed_field_types() {
    for (ty, expected) in [("std::option::Option", 1), ("std::vec::Vec", 0)] {
        let value = "pub use std::mem::drop as Maybe;";
        let alias = format!("pub use {ty} as Maybe;");
        for imports in [format!("{value}{alias}"), format!("{alias}{value}")] {
            for (provider,consumer) in [
                (imports.clone(),"use crate::provider::Maybe as Option; #[derive(serde::Deserialize)] struct Packet { x:Option<u16> }".to_owned()),
                ("pub use std::mem::drop as discard;".to_owned(),format!("{} #[derive(serde::Deserialize)] struct Packet {{ x:Maybe<u16> }}",imports.replace("std::mem::drop","crate::provider::discard"))),
            ] {
                let errors=renamed_import("function-field",&provider,&consumer);
                assert_eq!(errors.len(),expected,"{provider} {consumer} {errors:?}");
                assert!(errors.iter().all(|e|e.contains("Packet.x: a bare")),"{errors:?}");
            }
        }
    }
}

#[test]
fn lowercase_external_modules_can_still_qualify_types() {
    let errors = renamed_import(
        "external-module",
        "pub use std::option as opts;",
        "use crate::provider::opts as kinds; #[derive(serde::Deserialize)] struct Packet { x:kinds::Option<u16> }",
    );
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert!(errors[0].contains("Packet.x: a bare"));
}

#[test]
fn external_non_values_cannot_replace_a_reader() {
    for other in [
        "std::stringify",
        "std::println",
        "serde_json::json",
        "std::option",
    ] {
        let other = format!("use {other} as from_value;");
        for reader in ["serde_json::from_value", "crate::provider::load"] {
            let value = format!("use {reader} as from_value;");
            for imports in [format!("{other}{value}"), format!("{value}{other}")] {
                let input =
                    format!("{imports} fn run(v:serde_json::Value){{let _=from_value::<u8>(v);}}");
                let errors = renamed_import("macro-module-reader", READER_PAIR, &input);
                assert_eq!(errors.len(), 1, "{imports} {errors:?}");
                assert!(errors[0].contains("validate::json_body"), "{errors:?}");
            }
        }
    }
}

#[test]
fn module_aliases_win_over_values_in_qualified_types() {
    for name in ["group", "Option"] {
        for module in ["std::option", "crate::provider::options"] {
            let ty = format!("use {module} as {name};");
            let value = format!("use std::mem::drop as {name};");
            for imports in [format!("{ty}{value}"), format!("{value}{ty}"), ty.clone()] {
                let input = format!(
                    "{imports} #[derive(serde::Deserialize)] struct Packet{{x:{name}::Option<u16>}}"
                );
                let errors = renamed_import(
                    "module-qualified",
                    "pub use std::option as options;",
                    &input,
                );
                assert_eq!(errors.len(), 1, "{imports} {errors:?}");
                assert!(errors[0].contains("Packet.x: a bare"), "{errors:?}");
            }
        }
    }
}

#[test]
fn local_trait_is_not_an_imported_reader() {
    let ty = "use crate::provider::Tag as from_value;";
    let value = "use crate::provider::load as from_value;";
    for imports in [format!("{ty}{value}"), format!("{value}{ty}")] {
        let input = format!("{imports} fn run(v:serde_json::Value){{let _=from_value::<u8>(v);}}");
        let errors = renamed_import(
            "trait-value",
            "pub trait Tag {} pub fn load<T>(_:serde_json::Value)->Vec<T>{Vec::new()}",
            &input,
        );
        assert!(errors.is_empty(), "{imports} {errors:?}");
    }
}

#[test]
fn stringify_alias_is_independent_of_an_enum() {
    let ty = "use crate::provider::Thing as render;";
    let text = "use std::stringify as render;";
    for imports in [format!("{ty}{text}"), format!("{text}{ty}")] {
        let input = format!(
            "{imports} fn run(){{render!{{#[derive(serde::Deserialize)] struct Packet{{x:Option<u8>}}}}}}"
        );
        let errors = renamed_import("text-enum", "pub enum Thing{}", &input);
        assert!(errors.is_empty(), "{imports} {errors:?}");
    }
}

#[test]
fn absolute_reader_imports_keep_their_namespace() {
    let other = "use std::stringify as from_value;";
    for reader in ["::serde_json::from_value", "crate::provider::read"] {
        let value = format!("use {reader} as from_value;");
        for imports in [format!("{other}{value}"), format!("{value}{other}")] {
            let input =
                format!("{imports} fn run(v:serde_json::Value){{let _=from_value::<u8>(v);}}");
            let errors = renamed_import(
                "absolute-reader",
                "pub use ::serde_json::from_value as read;",
                &input,
            );
            assert_eq!(errors.len(), 1, "{imports} {errors:?}");
            assert!(errors[0].contains("validate::json_body"), "{errors:?}");
        }
    }
}

#[test]
fn absolute_drop_imports_cannot_hide_option() {
    let value = "pub use ::std::mem::drop as T;";
    let ty = "pub use std::option::Option as T;";
    for imports in [format!("{value}{ty}"), format!("{ty}{value}")] {
        for (provider, consumer) in [
            ("", imports.replace("as T", "as Option")),
            (
                imports.as_str(),
                "use crate::provider::T as Option;".to_owned(),
            ),
        ] {
            let errors = renamed_import(
                "absolute-drop",
                provider,
                &format!("{consumer} #[derive(serde::Deserialize)] struct Packet{{x:Option<u8>}}"),
            );
            assert_eq!(errors.len(), 1, "{provider} {consumer} {errors:?}");
            assert!(errors[0].contains("Packet.x: a bare"), "{errors:?}");
        }
    }
}

#[test]
fn declared_alias_is_not_displaced_by_a_value_reexport() {
    let value = "pub use std::mem::drop as Same;";
    for (inner, count) in [("Vec", 0), ("Option", 1)] {
        let ty = format!("pub type Same<T>={inner}<T>;");
        for provider in [format!("{value}{ty}"), format!("{ty}{value}")] {
            let errors = renamed_import(
                "declared-alias",
                &provider,
                "use crate::provider::Same as Option; #[derive(serde::Deserialize)] struct Packet{x:Option<u8>}",
            );
            assert_eq!(errors.len(), count, "{provider} {errors:?}");
            assert!(
                errors.iter().all(|e| e.contains("Packet.x: a bare")),
                "{errors:?}"
            );
        }
    }
}

#[test]
fn stringify_reexport_keeps_its_macro_identity() {
    let text = "pub use std::stringify as text;";
    let ty = "pub use std::option::Option as text;";
    for provider in [format!("{text}{ty}"), format!("{ty}{text}")] {
        let errors = renamed_import(
            "stringify-reexport",
            &provider,
            "use crate::provider::text as render; fn g(){render!{#[derive(serde::Deserialize)] struct Packet{x:Option<u16>}};}",
        );
        assert!(errors.is_empty(), "{provider} {errors:?}");
    }
}

#[test]
fn prelude_functions_do_not_displace_types() {
    for source in ["std::prelude::v1", "core::prelude::rust_2024"] {
        let value = format!("use {source}::drop as Option;");
        let ty = "use ::core::option::Option;";
        for imports in [format!("{value}{ty}"), format!("{ty}{value}")] {
            let input = format!(
                "{imports} #[derive(serde::Deserialize)] struct Parcel{{slot:Option<u16>}}"
            );
            let errors = renamed_import("prelude-drop", "", &input);
            assert!(
                errors.iter().any(|e| e.contains("Parcel.slot: a bare")),
                "{input} {errors:?}"
            );
        }
        for (alias, count) in [("Option", 1), ("Vec", 0)] {
            let provider = format!("pub type Same<T>={alias}<T>; pub use {source}::drop as Same;");
            let errors = renamed_import(
                "prelude-reexport",
                &provider,
                "use crate::provider::Same as Option; #[derive(serde::Deserialize)] struct Parcel{slot:Option<u16>}",
            );
            assert_eq!(errors.len(), count, "{provider} {errors:?}");
        }
    }
}

#[test]
fn inner_derive_replaces_outer_derive_until_block_exit() {
    for inner in ["serde::Serialize", "crate::provider::Write"] {
        let input=format!("use serde::Deserialize; fn run(){{ {{ use {inner} as Deserialize; #[derive(Deserialize)] struct Text{{x:Option<u8>}} }}
            #[derive(Deserialize)] struct Packet{{x:Option<u8>}} }}");
        let errors = renamed_import("derive-scope", "pub use serde::Serialize as Write;", &input);
        assert_eq!(errors.len(), 1, "{inner} {errors:?}");
        assert!(errors[0].contains("Packet.x: a bare"));
    }
}

#[test]
fn raw_identifiers_refer_to_the_same_imports() {
    for (derive, reader, ty, count) in [
        (
            "Deserialize",
            "pub use serde_json::from_value as read;",
            "Option",
            2,
        ),
        (
            "Serialize",
            "pub fn read<T>(_:serde_json::Value){}",
            "Vec",
            0,
        ),
    ] {
        let provider =
            format!("pub use serde::{derive} as Read; {reader} pub type r#Slot<T>={ty}<T>;");
        for input in [
            "use crate::provider::{Read as Deserialize, r#read as from_value, Slot as Option}; #[derive(r#Deserialize)] struct Parcel{slot:Option<u8>} fn g(v:serde_json::Value){from_value::<u8>(v);}",
            "use crate::r#provider::{r#Read as r#Deserialize, read as r#from_value, r#Slot as r#Option}; #[derive(Deserialize)] struct Parcel{slot:r#Option<u8>} fn g(v:serde_json::Value){from_value::<u8>(v);}",
        ] {
            let errors = renamed_import("raw-imports", &provider, input);
            assert_eq!(errors.len(), count, "{input} {errors:?}");
            if count > 0 {
                for reason in ["Parcel.slot: a bare", "validate::json_body"] {
                    assert!(errors.iter().any(|e| e.contains(reason)), "{errors:?}");
                }
            }
        }
    }
}

#[test]
fn raw_macro_and_reader_bindings_have_ordinary_scope() {
    let errors = renamed_import(
        "raw-local",
        "pub fn read<'de, r#D>(d:D) where D:serde::Deserializer<'de> {}",
        "use crate::provider::read;
        fn f(v:serde_json::Value){
            r#stringify!{#[derive(serde::Deserialize)] struct Text{x:Option<u8>}}
            macro_rules! r#stringify { ($i:item)=>{$i} }
            stringify!{#[derive(serde::Deserialize)] struct Packet{x:Option<u8>}}
            read(v);
        }",
    );
    assert_eq!(errors.len(), 2, "{errors:?}");
    assert!(
        errors
            .iter()
            .any(|e| e.contains("generated by `stringify!`")),
        "{errors:?}"
    );
}

#[test]
fn macro_globs_leave_reader_values_visible() {
    for imports in [
        "use crate::q::*; use crate::p::*;",
        "use crate::p::*; use crate::q::*;",
    ] {
        let input = format!("{imports} fn f(v:serde_json::Value){{let _=from_value::<u16>(v);}}");
        let errors = scan_files(
            "macro-glob",
            &[
                (
                    "crates/kofra-api-types/src/p.rs",
                    "pub use serde_json::from_value;",
                ),
                (
                    "crates/kofra-api-types/src/q.rs",
                    "pub use std::stringify as from_value;",
                ),
                ("crates/kofra-api-types/src/c.rs", &input),
            ],
        );
        assert!(
            errors.iter().any(|e| e.contains("validate::json_body")),
            "{imports} {errors:?}"
        );
    }
}

#[test]
fn local_macro_import_preserves_outer_reader() {
    for alias in [
        "use crate::provider::*;",
        "use std::stringify as r#from_value;",
    ] {
        let input = format!(
            "use serde_json::from_value; fn f(v:serde_json::Value){{{alias} let _=from_value::<u16>(v);}}"
        );
        let errors = renamed_import("local-macro", "pub use std::println as from_value;", &input);
        assert!(
            errors.iter().any(|e| e.contains("validate::json_body")),
            "{alias} {errors:?}"
        );
    }
}

#[test]
fn serde_trait_globs_do_not_shadow_derive_macros() {
    for (outer, inner, count) in [
        ("Deserialize", "ser::Serialize", 1),
        ("Serialize", "de::Deserialize", 0),
    ] {
        let errors = renamed_import(
            "trait-glob",
            &format!("pub use serde::{inner} as Deserialize;"),
            &format!(
                "use serde::{outer} as Deserialize; fn f(){{use crate::provider::*; #[derive(Deserialize)] struct Parcel{{slot:Option<u16>}}}}"
            ),
        );
        assert_eq!(errors.len(), count, "{outer} {errors:?}");
    }
}

#[test]
fn raw_cfg_test_is_excluded() {
    let errors = renamed_import(
        "raw-cfg",
        "pub use serde::Deserialize as Read;",
        "#[r#cfg(test)] use crate::provider::Read; #[r#cfg(test)] #[derive(Read)] struct Parcel{slot:Option<u16>}",
    );
    assert!(errors.is_empty(), "{errors:?}");
}

#[test]
fn local_macro_shadows_stringify_alias_only_in_scope() {
    let errors = renamed_import(
        "shadow-alias",
        "",
        "use std::stringify as show; fn f(){{macro_rules! show {($i:item)=>{$i}} show!{#[derive(serde::Deserialize)] struct Parcel{slot:Option<u16>}}} show!{#[derive(serde::Deserialize)] struct Text{slot:Option<u16>}}}",
    );
    assert_eq!(errors.len(), 1, "{errors:?}");
}

#[test]
fn macro_globs_for_dbg_format_concat_assert_leave_reader_visible() {
    for macro_path in ["std::dbg", "std::format", "core::concat", "core::assert"] {
        for imports in [
            "use crate::q::*; use crate::p::*;",
            "use crate::p::*; use crate::q::*;",
        ] {
            let input =
                format!("{imports} fn f(v:serde_json::Value){{let _=from_value::<u16>(v);}}");
            let q = format!("pub use {macro_path} as from_value;");
            let errors = scan_files(
                "macro-glob-extra",
                &[
                    (
                        "crates/kofra-api-types/src/p.rs",
                        "pub use serde_json::from_value;",
                    ),
                    ("crates/kofra-api-types/src/q.rs", &q),
                    ("crates/kofra-api-types/src/c.rs", &input),
                ],
            );
            assert!(
                errors.iter().any(|e| e.contains("validate::json_body")),
                "{macro_path} {imports} {errors:?}"
            );
        }
    }
}

#[test]
fn unrelated_declarations_do_not_replace_serde_derive_macros() {
    let errors = renamed_import(
        "unrelated-fn-derive",
        "pub fn Serialize() {} pub use Serialize as Deserialize;",
        "use serde::Deserialize; fn f(){use crate::provider::*; #[derive(Deserialize)] struct Wire{slot:Option<u16>}}",
    );
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert!(errors[0].contains("Wire.slot: a bare `Option`"), "{errors:?}");

    let errors = renamed_import(
        "unrelated-trait-derive",
        "pub trait Deserialize {}",
        "use serde::Serialize as Deserialize; fn f(){use crate::provider::*; #[derive(Deserialize)] struct Wire{slot:Option<u16>}}",
    );
    assert!(errors.is_empty(), "{errors:?}");
}

#[test]
fn glob_imported_stringify_alias_is_ignored() {
    let errors = renamed_import(
        "glob-stringify",
        "pub use std::stringify as quote;",
        "use crate::provider::*; fn f(){quote!{#[derive(serde::Deserialize)] struct Wire{slot:Option<u16>}}; }",
    );
    assert!(errors.is_empty(), "{errors:?}");
}

#[test]
fn external_crate_macro_globs_leave_reader_visible() {
    for imports in [
        "use crate::q::*; use crate::p::*;",
        "use crate::p::*; use crate::q::*;",
    ] {
        let input = format!("{imports} fn f(v:serde_json::Value){{let _=from_value::<u16>(v);}}");
        let errors = scan_files(
            "ext-macro-glob",
            &[
                (
                    "crates/kofra-api-types/src/p.rs",
                    "pub use serde_json::from_value;",
                ),
                (
                    "crates/kofra-api-types/src/q.rs",
                    "pub use syn::parse_quote as from_value;",
                ),
                ("crates/kofra-api-types/src/c.rs", &input),
            ],
        );
        assert!(
            errors.iter().any(|e| e.contains("validate::json_body")),
            "{imports} {errors:?}"
        );
    }
}

#[test]
fn nested_unclassified_macro_globs_preserve_outer_readers() {
    for macro_path in ["std::todo", "std::vec", "std::panic", "syn::parse_quote"] {
        let q = format!("pub use {macro_path} as from_value;");
        for outer in ["use serde_json::from_value;", "use crate::p::*;"] {
            let input =
                format!("{outer} fn f(v:serde_json::Value){{use crate::q::*; let _=from_value::<u16>(v);}}");
            let errors = scan_files(
                "nested-macro-glob",
                &[
                    (
                        "crates/kofra-api-types/src/p.rs",
                        "pub use serde_json::from_value;",
                    ),
                    ("crates/kofra-api-types/src/q.rs", &q),
                    ("crates/kofra-api-types/src/c.rs", &input),
                ],
            );
            assert!(
                errors.iter().any(|e| e.contains("validate::json_body")),
                "{macro_path} {outer} {errors:?}"
            );
        }
    }
}

#[test]
fn chained_glob_stringify_alias_is_ignored() {
    for provider in [
        "pub use std::stringify as quote;",
        "pub use std::stringify as quote; pub fn quote() {}",
    ] {
        let errors: Vec<_> = scan_files(
            "chained-glob-stringify",
            &[
                ("crates/kofra-api-types/src/p.rs", provider),
                ("crates/kofra-api-types/src/q.rs", "pub use crate::p::*;"),
                (
                    "crates/kofra-api-types/src/c.rs",
                    "use crate::q::*; fn f(){quote!{#[derive(serde::Deserialize)] struct Wire{slot:Option<u16>}}; }",
                ),
            ],
        )
        .into_iter()
        .filter(|e| !e.contains("no longer a bare `Option`"))
        .collect();
        assert!(errors.is_empty(), "{provider} {errors:?}");
    }
}

#[test]
fn explicit_macro_reexport_leaves_glob_reader_visible() {
    for consumer in [
        "use crate::p::*; use crate::q::from_value; fn f(v:serde_json::Value){let _=from_value::<u16>(v);}",
        "use crate::q::from_value; use crate::p::*; fn f(v:serde_json::Value){let _=from_value::<u16>(v);}",
        "use crate::p::*; fn f(v:serde_json::Value){use crate::q::from_value; let _=from_value::<u16>(v);}",
    ] {
        let errors = scan_files(
            "explicit-macro-glob-reader",
            &[
                (
                    "crates/kofra-api-types/src/p.rs",
                    "pub use serde_json::from_value;",
                ),
                (
                    "crates/kofra-api-types/src/q.rs",
                    "pub use syn::parse_quote as from_value;",
                ),
                ("crates/kofra-api-types/src/c.rs", consumer),
            ],
        );
        assert!(
            errors.iter().any(|e| e.contains("validate::json_body")),
            "{consumer} {errors:?}"
        );
    }
}

#[test]
fn nested_external_function_glob_shadows_outer_reader() {
    for (p, q, call) in [
        (
            "pub use serde_json::from_value as decode;",
            "pub use std::mem::drop as decode;",
            "decode(1u8)",
        ),
        (
            "pub use serde_json::from_value;",
            "pub use std::convert::identity as from_value;",
            "from_value(1u8)",
        ),
    ] {
        let input = format!("use crate::p::*; fn f(){{use crate::q::*; {call};}}");
        let errors: Vec<_> = scan_files(
            "nested-ext-fn-glob",
            &[
                ("crates/kofra-api-types/src/p.rs", p),
                ("crates/kofra-api-types/src/q.rs", q),
                ("crates/kofra-api-types/src/c.rs", &input),
            ],
        )
        .into_iter()
        .filter(|e| !e.contains("no longer a bare `Option`"))
        .collect();
        assert!(errors.is_empty(), "{q} {errors:?}");
    }
}

#[test]
fn nested_stdlib_macro_reexports_preserve_outer_reader() {
    for macro_path in ["std::ptr::addr_of", "std::arch::is_x86_feature_detected"] {
        let q = format!("pub use {macro_path} as from_value;");
        for consumer in [
            "use crate::p::*; fn f(v:serde_json::Value){use crate::q::*; let _=from_value::<u16>(v);}",
            "use crate::p::*; fn f(v:serde_json::Value){use crate::q::from_value; let _=from_value::<u16>(v);}",
        ] {
            let errors = scan_files(
                "nested-stdlib-macro",
                &[
                    (
                        "crates/kofra-api-types/src/p.rs",
                        "pub use serde_json::from_value;",
                    ),
                    ("crates/kofra-api-types/src/q.rs", &q),
                    ("crates/kofra-api-types/src/c.rs", consumer),
                ],
            );
            assert!(
                errors.iter().any(|e| e.contains("validate::json_body")),
                "{macro_path} {consumer} {errors:?}"
            );
        }
    }
}
