use kofra_api_types as t;

use crate::{
    auth::{Credential, Principal},
    ports::{Acting, Confirmation, ConfirmationKind as Kind, StorageError},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Need {
    Nothing,
    Confirmation,
    Record,
}

pub const DELETE_BUCKET: Need = Need::Confirmation;
pub const WRITE_OBJECTS: Need = Need::Confirmation;
pub const DELETE_TENANT: Need = Need::Record;
pub const RESTORE_TENANT: Need = Need::Record;

pub fn create_key(grants: &[t::GrantInput]) -> Need {
    if grants.iter().all(|g| g.access == t::GrantInputAccess::Read) {
        Need::Nothing
    } else {
        Need::Confirmation
    }
}

pub fn update_key(grants: Option<&[t::GrantInput]>) -> Need {
    match grants {
        Some(g) if !g.is_empty() => Need::Confirmation,
        _ => Need::Nothing,
    }
}

/// Whether `confirmation` is enough for `need`. A confirmation record's ID
/// must be a valid `Idempotency-Key` (it becomes the storage call's key).
pub fn check(confirmation: Option<Confirmation<'_>>, need: Need) -> Result<(), StorageError> {
    let record_ok = |id: &str| crate::idempotency::parse_key(id).is_ok();
    match (need, confirmation.map(|c| c.0)) {
        (Need::Nothing, _) | (Need::Confirmation, Some(Kind::Console)) => Ok(()),
        (Need::Confirmation | Need::Record, Some(Kind::Record(id))) if record_ok(id) => Ok(()),
        _ => Err(StorageError::ConfirmationRequired),
    }
}

/// The session cookie and the CSRF check are the console's: it must sign an
/// assertion for a write only after both passed, because this API cannot
/// see either.
pub fn of(principal: &Principal) -> Option<Confirmation<'static>> {
    match principal.credential {
        Credential::Console { .. } => Some(Confirmation(Kind::Console)),
        Credential::Token { .. } => None,
    }
}

pub const TEST_SUPPORT: bool = cfg!(feature = "test-support");

#[cfg(any(test, feature = "test-support"))]
pub mod testing {
    use super::{Confirmation, Kind};

    pub const CONSOLE: Confirmation<'static> = Confirmation(Kind::Console);

    pub const fn record(id: &str) -> Confirmation<'_> {
        Confirmation(Kind::Record(id))
    }
}

impl Acting<'_> {
    pub fn require(&self, need: Need) -> Result<(), StorageError> {
        check(self.confirmation, need)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn grant(access: t::GrantInputAccess) -> t::GrantInput {
        t::GrantInput {
            bucket: "photos".parse().unwrap(),
            access,
        }
    }

    #[test]
    fn each_need_takes_exactly_its_confirmations() {
        let record = Some(testing::record("cnf_1"));
        let console = Some(testing::CONSOLE);
        let refused = Err(StorageError::ConfirmationRequired);
        for (need, none, console_ok, record_ok) in [
            (Need::Nothing, Ok(()), Ok(()), Ok(())),
            (Need::Confirmation, refused, Ok(()), Ok(())),
            (Need::Record, refused, refused, Ok(())),
        ] {
            assert_eq!(check(None, need), none, "{need:?}");
            assert_eq!(check(console, need), console_ok, "{need:?}");
            assert_eq!(check(record, need), record_ok, "{need:?}");
        }
        for bad in ["", "has space", "\u{e9}"] {
            for need in [Need::Confirmation, Need::Record] {
                assert_eq!(check(Some(testing::record(bad)), need), refused);
            }
        }
        let long = "k".repeat(256);
        assert_eq!(check(Some(testing::record(&long)), Need::Record), refused);
    }

    #[test]
    fn keys_need_a_confirmation_to_write_or_to_gain_a_grant() {
        use t::GrantInputAccess::{Read, ReadWrite};
        assert_eq!(create_key(&[]), Need::Nothing);
        assert_eq!(create_key(&[grant(Read), grant(Read)]), Need::Nothing);
        assert_eq!(
            create_key(&[grant(Read), grant(ReadWrite)]),
            Need::Confirmation
        );
        assert_eq!(update_key(None), Need::Nothing);
        assert_eq!(update_key(Some(&[])), Need::Nothing);
        assert_eq!(update_key(Some(&[grant(Read)])), Need::Confirmation);
        assert_eq!(update_key(Some(&[grant(ReadWrite)])), Need::Confirmation);
        assert_eq!(DELETE_BUCKET, Need::Confirmation);
        assert_eq!(
            (DELETE_TENANT, RESTORE_TENANT),
            (Need::Record, Need::Record)
        );
    }
}
