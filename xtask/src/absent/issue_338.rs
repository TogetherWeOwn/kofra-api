use super::*;

const CASES: &[(&str, &str, Option<&str>)] = &[
    (
        "opaque type renamed Option",
        "mod other; use crate::other::Maybe as Option;
         #[derive(serde::Deserialize)] struct A { x: Option<u8> }",
        Some("A.x: cannot check"),
    ),
    (
        "resolved type renamed Option",
        "mod other { pub type Required<T> = Vec<T>; }
         use crate::other::Required as Option;
         #[derive(serde::Deserialize)] struct A { x: Option<u8> }",
        None,
    ),
    (
        "local type named Option",
        "type Option<T> = Vec<T>;
         #[derive(serde::Deserialize)] struct A { x: Option<u8> }",
        None,
    ),
    (
        "opaque function renamed from_value",
        "mod other; use crate::other::{decode as from_value};
         fn run(v: serde_json::Value) { from_value(v); }",
        Some("cannot resolve"),
    ),
    (
        "resolved function renamed from_value",
        "mod other { pub fn convert(n: u8) -> u8 { n } }
         use crate::other::convert as from_value;
         fn run() { from_value(1); }",
        None,
    ),
    (
        "resolved function imported as from_value",
        "mod other { pub fn from_value(n: u8) -> u8 { n } }
         use crate::other::from_value;
         fn run() { from_value(1); }",
        None,
    ),
    (
        "local function named from_value",
        "fn from_value(n: u8) -> u8 { n }
         fn run() { from_value(1); }",
        None,
    ),
    (
        "absolute serde reader cannot resolve to a local lookalike",
        "mod serde_json { pub fn from_value(n: u8) -> u8 { n } }
         fn run(v: ::serde_json::Value) { let _ = ::serde_json::from_value::<u8>(v); }",
        Some(FROM_BYTES),
    ),
    (
        "absolute nested serde reader cannot resolve to a local lookalike",
        "mod serde_json { pub mod value { pub fn from_value(n: u8) -> u8 { n } } }
         fn run(v: ::serde_json::Value) { let _ = ::serde_json::value::from_value::<u8>(v); }",
        Some(FROM_BYTES),
    ),
    (
        "absolute imported serde reader cannot resolve to a local lookalike",
        "mod serde_json { pub mod value { pub fn from_value(n: u8) -> u8 { n } } }
         use ::serde_json::value::from_value as decode;
         fn run(v: ::serde_json::Value) { let _ = decode::<u8>(v); }",
        Some(FROM_BYTES),
    ),
    (
        "a crate-qualified nested function named from_value is allowed",
        "mod serde_json { pub mod value { pub fn from_value(n: u8) -> u8 { n } } }
         fn run() { let _ = crate::serde_json::value::from_value(1); }",
        None,
    ),
    (
        "relative external serde reader is not shadowed by a parent module",
        "mod serde_json { pub mod value { pub fn from_value(n: u8) -> u8 { n } } }
         mod child {
             fn run(v: serde_json::Value) { let _ = serde_json::value::from_value::<u8>(v); }
         }",
        Some(FROM_BYTES),
    ),
    (
        "explicit child reference can call a harmless root helper",
        "mod serde_json { pub mod value { pub fn from_value(n: u8) -> u8 { n } } }
         mod child { fn run() { let _ = crate::serde_json::value::from_value(1); } }",
        None,
    ),
    (
        "serde glob in child module does not resolve to the parent's function",
        "fn from_value(n: u8) -> u8 { n }
         mod child { use serde_json::*; fn run(v: Value) { let _ = from_value::<u8>(v); } }",
        Some(FROM_BYTES),
    ),
    (
        "an explicit crate path at the root resolves a renamed serde reader",
        "use serde_json::from_value as decode;
         fn run(v: serde_json::Value) { let _ = crate::decode::<u8>(v); }",
        Some(FROM_BYTES),
    ),
    (
        "a parent glob can import a renamed serde reader",
        "use serde_json::from_value as decode;
         mod child {
             use super::*;
             fn run(v: serde_json::Value) { let _ = decode::<u8>(v); }
         }",
        Some(FROM_BYTES),
    ),
    (
        "a parent glob can import a harmless renamed function",
        "mod helpers { pub fn from_value(n: u8) -> u8 { n } }
         use crate::helpers::from_value as decode;
         mod child { use super::*; fn run() { let _ = decode(1); } }",
        None,
    ),
    (
        "an explicit super path resolves a parent's renamed serde reader",
        "use serde_json::from_value as decode;
         mod child {
             fn run(v: serde_json::Value) { let _ = super::decode::<u8>(v); }
         }",
        Some(FROM_BYTES),
    ),
    (
        "an explicit crate path resolves a renamed reader from a nested module",
        "mod helpers { pub use serde_json::from_value as decode; }
         mod child {
             fn run(v: serde_json::Value) { let _ = crate::helpers::decode::<u8>(v); }
         }",
        Some(FROM_BYTES),
    ),
    (
        "an explicit parent path preserves a harmless imported function",
        "mod helpers { pub fn from_value(n: u8) -> u8 { n } }
         use crate::helpers::from_value as decode;
         mod child { fn run() { let _ = super::decode(1); } }",
        None,
    ),
    (
        "a serde glob in a child module wins over the parent's import",
        "mod helpers { pub fn from_value(n: u8) -> u8 { n } }
         use crate::helpers::from_value;
         mod child {
             use serde_json::*;
             fn run(v: Value) { let _ = from_value::<u8>(v); }
         }",
        Some(FROM_BYTES),
    ),
    (
        "a child's explicit function import still wins over its serde glob",
        "mod helpers { pub fn from_value(n: u8) -> u8 { n } }
         mod child {
             use serde_json::*;
             use crate::helpers::from_value;
             fn run() { let _ = from_value(1); }
         }",
        None,
    ),
    (
        "parent nominal Option does not shadow the child's prelude Option",
        "struct Option;
         mod child { #[derive(serde::Deserialize)] struct A { x: Option<u8> } }",
        Some("A.x: a bare `Option`"),
    ),
    (
        "explicit parent Option import remains a known required type",
        "struct Option;
         mod child { use super::Option; #[derive(serde::Deserialize)] struct A { x: Option } }",
        None,
    ),
    (
        "parent Option alias does not shadow the child's prelude Option",
        "type Option<T> = Vec<T>;
         mod child { #[derive(serde::Deserialize)] struct A { x: Option<u8> } }",
        Some("A.x: a bare `Option`"),
    ),
    (
        "explicit parent Option alias import remains a known required type",
        "type List<T> = Vec<T>; type Option<T> = List<T>;
         mod child { use super::Option; #[derive(serde::Deserialize)] struct A { x: Option<u8> } }",
        None,
    ),
    (
        "crate-qualified optional alias is visible in a nested module",
        "type Maybe<T> = ::std::option::Option<T>;
         mod outer { mod child {
             #[derive(serde::Deserialize)] struct A { x: crate::Maybe<u8> }
         } }",
        Some("A.x: a bare `Option`"),
    ),
    (
        "crate-qualified required alias resolves independently of the prelude",
        "type Option<T> = Vec<T>;
         mod child { #[derive(serde::Deserialize)] struct A { x: crate::Option<u8> } }",
        None,
    ),
    (
        "crate-qualified alias remains visible through a renamed import",
        "type Maybe<T> = ::std::option::Option<T>;
         mod child {
             use crate::Maybe as Field;
             #[derive(serde::Deserialize)] struct A { x: Field<u8> }
         }",
        Some("A.x: a bare `Option`"),
    ),
    (
        "crate-qualified alias uses the imports of its defining module",
        "use std::option::Option as Container;
         type Maybe<T> = Container<T>;
         mod child {
             use std::vec::Vec as Container;
             #[derive(serde::Deserialize)] struct A { x: crate::Maybe<u8>, y: Container<u8> }
         }",
        Some("A.x: a bare `Option`"),
    ),
    (
        "parent alias uses the imports of its defining module",
        "mod outer {
             use std::option::Option as Container;
             type Maybe<T> = Container<T>;
             mod child {
                 use std::vec::Vec as Container;
                 #[derive(serde::Deserialize)] struct A { x: super::Maybe<u8>, y: Container<u8> }
             }
         }",
        Some("A.x: a bare `Option`"),
    ),
    (
        "child alias cannot shadow the prelude used by a parent alias",
        "type Maybe<T> = Option<T>;
         mod child {
             type Option<T> = Vec<T>;
             #[derive(serde::Deserialize)] struct A { x: super::Maybe<u8> }
         }",
        Some("A.x: a bare `Option`"),
    ),
    (
        "child module cannot shadow a crate-root alias's imported type",
        "use std::option::Option as Container;
         type Maybe<T> = Container<T>;
         mod child {
             mod std { pub mod option { pub struct Option<T>(T); } }
             #[derive(serde::Deserialize)] struct A { x: crate::Maybe<u8> }
         }",
        Some("A.x: a bare `Option`"),
    ),
    (
        "parent alias can use an optional alias in its defining module's submodule",
        "mod wrappers { pub type Maybe<T> = Option<T>; }
         type Outer<T> = wrappers::Maybe<T>;
         mod child { #[derive(serde::Deserialize)] struct A { x: super::Outer<u8> } }",
        Some("A.x: a bare `Option`"),
    ),
    (
        "parent alias can use a required type in its defining module's submodule",
        "mod wrappers { #[derive(serde::Deserialize)] pub struct Option<T>(T); }
         mod outer {
             mod wrappers { #[derive(serde::Deserialize)] pub struct Option<T>(T); }
             type Outer<T> = wrappers::Option<T>;
             mod child { #[derive(serde::Deserialize)] struct A { x: super::Outer<u8> } }
         }",
        None,
    ),
    (
        "a parent's local module does not shadow a child's external std path",
        "mod outer {
             mod std { pub mod option { pub struct Option<T>(T); } }
             mod child { #[derive(serde::Deserialize)] struct A { x: std::option::Option<u8> } }
         }",
        Some("A.x: a bare `Option`"),
    ),
    (
        "an explicitly qualified parent module still provides its local Option",
        "mod outer {
             mod std { pub mod option { #[derive(serde::Deserialize)] pub struct Option<T>(T); } }
             mod child {
                 #[derive(serde::Deserialize)] struct A { x: super::std::option::Option<u8> }
             }
         }",
        None,
    ),
    (
        "an absolute standard Option import cannot resolve to a local lookalike",
        "mod std { pub mod option { pub struct Option<T>(T); } }
         use ::std::option::Option as Maybe;
         #[derive(serde::Deserialize)] struct A { x: Maybe<u8> }",
        Some("A.x: a bare `Option`"),
    ),
    (
        "a crate-qualified import still resolves to its named local Option",
        "mod std { pub mod option { #[derive(serde::Deserialize)] pub struct Option<T>(T); } }
         use crate::std::option::Option as Required;
         #[derive(serde::Deserialize)] struct A { x: Required<u8> }",
        None,
    ),
    (
        "a generic default uses the alias's defining scope",
        "type Maybe<T = Option<u8>> = T;
         mod child {
             type Option<T> = Vec<T>;
             #[derive(serde::Deserialize)] struct A { x: super::Maybe }
         }",
        Some("A.x: a bare `Option`"),
    ),
    (
        "an explicit generic argument uses the calling scope",
        "type Maybe<T = Option<u8>> = T;
         mod child {
             type Option<T> = Vec<T>;
             #[derive(serde::Deserialize)] struct A { x: super::Maybe<Option<u8>> }
         }",
        None,
    ),
    (
        "a generic default can refer to an earlier alias parameter",
        "type Maybe<T, U = T> = U;
         #[derive(serde::Deserialize)] struct A { x: Maybe<Option<u8>> }",
        Some("A.x: a bare `Option`"),
    ),
    (
        "absolute standard Option cannot resolve to a local lookalike",
        "mod std { pub mod option { pub struct Option<T>(T); } }
         #[derive(serde::Deserialize)] struct A { x: ::std::option::Option<u8> }",
        Some("A.x: a bare `Option`"),
    ),
    (
        "crate-qualified Option resolves to a local lookalike",
        "mod std { pub mod option { #[derive(serde::Deserialize)] pub struct Option<T>(T); } }
         #[derive(serde::Deserialize)] struct A { x: crate::std::option::Option<u8> }",
        None,
    ),
    (
        "absolute standard Arc and Box cannot resolve to local lookalikes",
        "mod std { pub mod sync { pub struct Arc<T>(T); }
                   pub mod boxed { pub struct Box<T>(T); } }
         #[derive(serde::Deserialize)]
         struct A { x: ::std::sync::Arc<::std::boxed::Box<::core::option::Option<u8>>> }",
        Some("A.x: a bare `Option`"),
    ),
    (
        "Debug renamed Deserialize",
        "use std::fmt::Debug as Deserialize;
         #[derive(Deserialize)] struct A { x: Option<u8> }",
        None,
    ),
    (
        "opaque derive renamed Deserialize",
        "mod other; use crate::other::Decode as Deserialize;
         #[derive(Deserialize)] struct A { x: Option<u8> }",
        Some("cannot resolve"),
    ),
    (
        "Serialize renamed Deserialize",
        "use serde::Serialize as Deserialize;
         #[derive(Deserialize)] struct A { x: Option<u8> }",
        None,
    ),
    (
        "imported impl forwards a parsed value through its alias",
        "mod other; use crate::other::Request as R;
         impl R {
             fn read<D: serde::Deserializer<'static>>(d: D) { T::deserialize(d); }
         }
         fn run(v: serde_json::Value) { R::read(v); }",
        Some("validate::json_body"),
    ),
    (
        "imported impl forwards a parsed value through Self",
        "mod other; use crate::other::Request as R;
         impl R {
             fn read<D: serde::Deserializer<'static>>(d: D) { T::deserialize(d); }
             fn run(v: serde_json::Value) { Self::read(v); }
         }",
        Some("validate::json_body"),
    ),
    (
        "imported impl forwards a byte stream",
        "mod other; use crate::other::Request as R;
         impl R {
             fn read<D: serde::Deserializer<'static>>(d: D) { T::deserialize(d); }
             fn run() { Self::read(serde_json::Deserializer::from_str(text)); }
         }
         fn run() { R::read(serde_json::Deserializer::from_str(text)); }",
        None,
    ),
    (
        "Arc wrapping Option",
        "use std::sync::Arc as Shared;
         #[derive(serde::Deserialize)] struct A { x: Shared<Option<u8>> }",
        Some("A.x: a bare `Option`"),
    ),
    (
        "Arc wrapping a required field",
        "use std::sync::Arc;
         #[derive(serde::Deserialize)] struct A { x: Arc<u8> }",
        None,
    ),
    (
        // syn leaves the item inside the statement macro's tokens.
        "statement macro emits a struct inside a function",
        "macro_rules! emit { ($item:item) => { $item }; }
         fn run() { emit!(#[derive(serde::Deserialize)] struct A { x: Option<u8> }); }",
        None,
    ),
];

#[test]
fn issue_338_fixtures() {
    for &(label, source, expected) in CASES {
        let mut found = Found::default();
        scan("fixture.rs", source, &mut found).expect("fixture parses");
        let errors = judge(found, &[]);
        match expected {
            Some(reason) => assert!(
                errors.iter().any(|e| e.contains(reason)),
                "{label}: {errors:?}"
            ),
            None => assert!(errors.is_empty(), "{label}: {errors:?}"),
        }
    }
}
