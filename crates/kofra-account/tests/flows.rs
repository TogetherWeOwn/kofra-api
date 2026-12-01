//! The account interface end to end, through the handler, on in-memory ports.

use kofra_account::memory::MemoryPorts as TestPorts;

include!("suites/flows.rs");

#[test]
fn signup_records_the_legal_version_once() {
    let h = Harness::new(SignupMode::Open);
    let email = addr("ada");
    let signup = |version| {
        h.call(
            "POST",
            "signup",
            None,
            Some(json!({
                "email": email,
                "name": "Ada",
                "password": PW,
                "legal_version": version
            })),
        )
    };
    assert_eq!(signup("old").status, 400);
    assert_eq!(signup("2026-02-31").status, 400);
    assert_eq!(signup("2026-01-01").status, 202);
    assert_eq!(signup("2026-02-01").status, 202);
    let store = &h.ports().store;
    let user = pollster::block_on(store.user_by_email(&email))
        .unwrap()
        .unwrap();
    assert_eq!(store.legal_version(&user.id).as_deref(), Some("2026-01-01"));
}
