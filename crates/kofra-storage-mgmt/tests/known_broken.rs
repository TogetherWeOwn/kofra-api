//! Rules of the `verify-usage-totals` catalog that are false today. Each test
//! states the rule and passes only while it fails, so a fix turns the test red:
//! drop `should_panic` then, and mark the rule proven.

mod common;

use common::fake::{Fake, OWNER, TENANT};
use common::*;
use kofra_api_core::ports::Storage;
use kofra_api_types as t;
use pollster::block_on;
use serde_json::json;

/// A17a, issue 235. `regressions.rs` in `kofra-api-core` shows the in-memory
/// storage keeping this rule.
#[test]
#[should_panic(expected = "the retry lost the first answer: KeyNotFound")]
fn a_retried_key_change_answers_its_first_result_after_a_revoke() {
    let grant = |bucket: &str| -> t::GrantInput {
        serde_json::from_value(json!({ "bucket": bucket, "access": "read" })).expect("grant")
    };
    let console = Some(kofra_api_core::confirm::testing::CONSOLE);
    let fake = Fake::new();
    let s = adapter(&fake);
    let key = block_on(s.create_key(
        acting(TENANT, OWNER, None, console),
        Some("k"),
        &[grant("photos")],
    ))
    .expect("key");
    let widen = || {
        let a = acting(TENANT, OWNER, Some("widen"), console);
        block_on(s.update_key(a, key.id.as_str(), None, Some(&[grant("backups")])))
    };
    widen().expect("the first widening");
    block_on(s.revoke_key(acting(TENANT, OWNER, None, console), key.id.as_str())).expect("revoke");
    if let Err(e) = widen() {
        panic!("the retry lost the first answer: {e:?}");
    }
}

/// A17d, issue 235.
#[test]
#[should_panic(expected = "the plane may send a key id the API cannot show")]
fn every_key_id_the_plane_may_send_fits_the_public_contract() {
    for id in ["A", "akia0000000000000001"] {
        assert!(mgmt_types::ids::valid_key_id(id));
        assert!(
            id.parse::<t::AccessKeyId>().is_ok(),
            "the plane may send a key id the API cannot show: {id}"
        );
    }
}
