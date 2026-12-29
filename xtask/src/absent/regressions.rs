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

fn scans(dir: &str) {
    let root = std::env::temp_dir().join(format!(
        "xtask-{}-{}",
        std::process::id(),
        dir.replace('/', "-")
    ));
    for path in SCANNED.into_iter().chain([dir]) {
        fs::create_dir_all(root.join(path)).expect("create source directory");
    }
    fs::write(
        root.join(dir).join("input.rs"),
        "#[derive(Deserialize)] struct Probe { x: Option<u8> }",
    )
    .expect("write fixture");
    let errors = problems(&root).expect("scan fixture");
    fs::remove_dir_all(root).expect("remove fixture");
    assert!(errors.iter().any(|e| e.contains("Probe.x")), "missed {dir}");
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
