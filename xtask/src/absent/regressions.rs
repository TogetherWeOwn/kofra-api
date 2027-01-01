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
