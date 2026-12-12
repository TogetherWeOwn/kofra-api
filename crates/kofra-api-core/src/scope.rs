use std::fmt;

pub use kofra_api_types::Scope;

pub const ALL: [Scope; 14] = [
    Scope::AccountRead,
    Scope::AccountDelete,
    Scope::BucketsRead,
    Scope::BucketsWrite,
    Scope::BucketsDelete,
    Scope::KeysRead,
    Scope::KeysWrite,
    Scope::TokensRead,
    Scope::TokensWrite,
    Scope::UsageRead,
    Scope::EventsRead,
    Scope::AuditRead,
    Scope::ObjectsRead,
    Scope::ObjectsWrite,
];

fn bit(scope: Scope) -> u32 {
    let i = ALL.iter().position(|s| *s == scope).unwrap_or(31);
    1 << i
}

#[derive(Clone, Copy, PartialEq, Eq, Default)]
pub struct ScopeSet(u32);

impl ScopeSet {
    pub const EMPTY: Self = Self(0);

    pub fn all() -> Self {
        Self(ALL.iter().fold(0, |acc, s| acc | bit(*s)))
    }

    pub fn of(scopes: &[Scope]) -> Self {
        Self(scopes.iter().fold(0, |acc, s| acc | bit(*s)))
    }

    pub fn has(self, scope: Scope) -> bool {
        self.0 & bit(scope) != 0
    }

    #[must_use]
    pub fn intersect(self, other: Self) -> Self {
        Self(self.0 & other.0)
    }

    #[must_use]
    pub fn without(self, scope: Scope) -> Self {
        Self(self.0 & !bit(scope))
    }

    #[must_use]
    pub fn with(self, scope: Scope) -> Self {
        Self(self.0 | bit(scope))
    }

    pub fn is_subset(self, other: Self) -> bool {
        self.0 & !other.0 == 0
    }

    pub fn to_vec(self) -> Vec<Scope> {
        ALL.iter().copied().filter(|s| self.has(*s)).collect()
    }

    pub fn names(self) -> Vec<String> {
        self.to_vec().iter().map(ToString::to_string).collect()
    }

    /// The set from scope names; `None` if any name is unknown.
    pub fn parse_names<S: AsRef<str>>(names: &[S]) -> Option<Self> {
        let mut set = Self::EMPTY;
        for n in names {
            let s: Scope = n.as_ref().parse().ok()?;
            set.0 |= bit(s);
        }
        Some(set)
    }
}

impl fmt::Debug for ScopeSet {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_list().entries(self.names()).finish()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    Owner,
    Admin,
    Billing,
    Member,
    Viewer,
}

impl Role {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Owner => "owner",
            Self::Admin => "admin",
            Self::Billing => "billing",
            Self::Member => "member",
            Self::Viewer => "viewer",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "owner" => Self::Owner,
            "admin" => Self::Admin,
            "billing" => Self::Billing,
            "member" => Self::Member,
            "viewer" => Self::Viewer,
            _ => return None,
        })
    }

    pub fn manages_credentials(self) -> bool {
        matches!(self, Self::Owner | Self::Admin)
    }

    pub fn scopes(self) -> ScopeSet {
        use Scope::*;
        let s: &[Scope] = match self {
            Self::Owner => &ALL,
            Self::Admin => &[
                AccountRead,
                BucketsRead,
                BucketsWrite,
                BucketsDelete,
                KeysRead,
                KeysWrite,
                TokensRead,
                TokensWrite,
                UsageRead,
                EventsRead,
                AuditRead,
                ObjectsRead,
                ObjectsWrite,
            ],
            Self::Billing => &[AccountRead, TokensRead, TokensWrite, UsageRead],
            Self::Member => &[
                AccountRead,
                BucketsRead,
                BucketsWrite,
                KeysRead,
                KeysWrite,
                TokensRead,
                TokensWrite,
                UsageRead,
                EventsRead,
                ObjectsRead,
                ObjectsWrite,
            ],
            Self::Viewer => &[
                AccountRead,
                BucketsRead,
                KeysRead,
                TokensRead,
                TokensWrite,
                UsageRead,
                EventsRead,
                ObjectsRead,
            ],
        };
        ScopeSet::of(s)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_matches_the_contract_enum() {
        let spec: serde_json::Value =
            serde_json::from_str(kofra_api_types::OPENAPI_JSON).expect("contract");
        let names: Vec<String> = spec["components"]["schemas"]["Scope"]["enum"]
            .as_array()
            .expect("Scope enum")
            .iter()
            .filter_map(|v| v.as_str().map(str::to_owned))
            .collect();
        let ours: Vec<String> = ALL.iter().map(ToString::to_string).collect();
        assert_eq!(ours, names);
    }

    #[test]
    fn each_role_has_its_scopes_and_no_more() {
        for role in [Role::Admin, Role::Billing, Role::Member, Role::Viewer] {
            assert!(!role.scopes().has(Scope::AccountDelete), "{role:?}");
        }
        for role in [
            Role::Owner,
            Role::Admin,
            Role::Billing,
            Role::Member,
            Role::Viewer,
        ] {
            assert!(role.scopes().has(Scope::TokensWrite), "{role:?}");
            assert_eq!(Role::parse(role.as_str()), Some(role));
        }
        assert!(Role::Owner.scopes() == ScopeSet::all());
        assert_eq!(
            Role::Admin.scopes(),
            ScopeSet::all().without(Scope::AccountDelete)
        );
        for scope in [
            Scope::BucketsRead,
            Scope::BucketsWrite,
            Scope::BucketsDelete,
            Scope::KeysRead,
            Scope::KeysWrite,
            Scope::ObjectsRead,
        ] {
            assert!(!Role::Billing.scopes().has(scope), "{scope:?}");
        }
        for scope in [Scope::BucketsDelete, Scope::AuditRead] {
            assert!(!Role::Member.scopes().has(scope), "{scope:?}");
        }
        let viewer = Role::Viewer.scopes().without(Scope::TokensWrite);
        assert!(
            viewer.names().iter().all(|n| n.ends_with(":read")),
            "{viewer:?}"
        );
    }

    #[test]
    fn sets_intersect_and_compare() {
        let a = ScopeSet::of(&[Scope::BucketsRead, Scope::KeysRead]);
        let b = ScopeSet::of(&[Scope::BucketsRead]);
        assert!(b.is_subset(a));
        assert!(!a.is_subset(b));
        assert_eq!(a.intersect(b), b);
        assert_eq!(
            ScopeSet::parse_names(&["keys:read", "buckets:read"]),
            Some(a)
        );
        assert_eq!(ScopeSet::parse_names(&["keys:admin"]), None);
    }
}
