#![allow(clippy::unwrap_used)]

mod common;

use common::ports::{TestPorts, handle};

include!("../../kofra-account/tests/suites/flows.rs");

#[test]
fn an_invite_sign_up_counts_as_often_for_a_new_address_as_for_a_taken_one() {
    let h = Harness::new(SignupMode::Invite);
    let email = addr("ada");
    let writes = ["inv_conf_new", "inv_conf_taken"].map(|id| {
        let invite = h.invite_with_id(&email, id);
        let before = h.ports().throttle.hits.get();
        let a = h.call(
            "POST",
            "signup",
            None,
            Some(json!({"invite": invite, "email": email, "name": "Ada", "password": PW})),
        );
        assert_eq!(a.status, 202);
        h.ports().throttle.hits.get() - before
    });
    assert_eq!(
        writes[0], writes[1],
        "the work must not tell whether the address is taken"
    );
}
