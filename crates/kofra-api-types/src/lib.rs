pub mod bounded;

#[rustfmt::skip]
mod generated;
#[rustfmt::skip]
pub mod routes;

pub use bounded::AccessKeyUpdate;
pub use generated::*;

pub const OPENAPI_JSON: &str = include_str!("../../../generated/openapi.json");

pub const OPENAPI_YAML: &str = include_str!("../../../generated/openapi.yaml");

pub const API_CATALOG_JSON: &str = include_str!("../../../generated/well-known/api-catalog");

pub const ERRORS_JSON: &str = include_str!("../../../generated/errors.json");
