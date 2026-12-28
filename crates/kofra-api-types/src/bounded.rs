//! Hand-written types for request schemas whose bounds typify does not enforce.

use std::fmt;

use serde::{Deserialize, Deserializer, Serialize, de};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OutOfBounds {
    pub value: u64,
    pub min: u64,
    pub max: u64,
}

impl fmt::Display for OutOfBounds {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{} is out of range, expected {} to {}",
            self.value, self.min, self.max
        )
    }
}

impl std::error::Error for OutOfBounds {}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(transparent)]
pub struct PresignLifetime(u16);

impl PresignLifetime {
    pub const MIN: u16 = 1;
    pub const MAX: u16 = 900;
    pub const DEFAULT_SECONDS: u16 = 900;
    pub const DEFAULT: Self = Self(Self::DEFAULT_SECONDS);

    pub fn new(seconds: u64) -> Result<Self, OutOfBounds> {
        match u16::try_from(seconds) {
            Ok(s) if (Self::MIN..=Self::MAX).contains(&s) => Ok(Self(s)),
            _ => Err(OutOfBounds {
                value: seconds,
                min: Self::MIN.into(),
                max: Self::MAX.into(),
            }),
        }
    }

    pub fn get(self) -> u16 {
        self.0
    }
}

impl Default for PresignLifetime {
    fn default() -> Self {
        Self::DEFAULT
    }
}

impl TryFrom<u64> for PresignLifetime {
    type Error = OutOfBounds;

    fn try_from(seconds: u64) -> Result<Self, Self::Error> {
        Self::new(seconds)
    }
}

impl From<PresignLifetime> for u64 {
    fn from(value: PresignLifetime) -> Self {
        value.0.into()
    }
}

impl<'de> Deserialize<'de> for PresignLifetime {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Self::new(u64::deserialize(deserializer)?).map_err(de::Error::custom)
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(transparent)]
pub struct Grants(Vec<crate::GrantInput>);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GrantsError {
    Count(usize),
    RepeatedBucket(usize),
}

impl fmt::Display for GrantsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Count(n) => write!(f, "{n} grants, expected {} to {}", Grants::MIN, Grants::MAX),
            Self::RepeatedBucket(i) => {
                write!(f, "grant {i} names a bucket that is already listed")
            }
        }
    }
}

impl std::error::Error for GrantsError {}

impl Grants {
    pub const MIN: usize = 1;
    pub const MAX: usize = 32;

    pub fn new(grants: Vec<crate::GrantInput>) -> Result<Self, GrantsError> {
        if !(Self::MIN..=Self::MAX).contains(&grants.len()) {
            return Err(GrantsError::Count(grants.len()));
        }
        for (i, g) in grants.iter().enumerate() {
            if grants[..i].iter().any(|h| h.bucket == g.bucket) {
                return Err(GrantsError::RepeatedBucket(i));
            }
        }
        Ok(Self(grants))
    }

    pub fn as_slice(&self) -> &[crate::GrantInput] {
        &self.0
    }

    pub fn into_vec(self) -> Vec<crate::GrantInput> {
        self.0
    }
}

impl TryFrom<Vec<crate::GrantInput>> for Grants {
    type Error = GrantsError;

    fn try_from(grants: Vec<crate::GrantInput>) -> Result<Self, Self::Error> {
        Self::new(grants)
    }
}

impl<'de> Deserialize<'de> for Grants {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Self::new(Vec::deserialize(deserializer)?).map_err(de::Error::custom)
    }
}

/// ```compile_fail
/// let empty = kofra_api_types::AccessKeyUpdate { name: None, grants: None };
/// ```
#[derive(Debug, Clone, Serialize)]
pub struct AccessKeyUpdate {
    #[serde(skip_serializing_if = "Option::is_none")]
    name: Option<crate::KeyName>,
    #[serde(skip_serializing_if = "Option::is_none")]
    grants: Option<Grants>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EmptyUpdate;

impl fmt::Display for EmptyUpdate {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("an update needs at least one of `name` and `grants`")
    }
}

impl std::error::Error for EmptyUpdate {}

impl AccessKeyUpdate {
    pub const MIN_FIELDS: usize = 1;

    pub fn new(name: Option<crate::KeyName>, grants: Option<Grants>) -> Result<Self, EmptyUpdate> {
        if usize::from(name.is_some()) + usize::from(grants.is_some()) < Self::MIN_FIELDS {
            return Err(EmptyUpdate);
        }
        Ok(Self { name, grants })
    }

    pub fn name(&self) -> Option<&crate::KeyName> {
        self.name.as_ref()
    }

    pub fn grants(&self) -> Option<&Grants> {
        self.grants.as_ref()
    }
}

impl<'de> Deserialize<'de> for AccessKeyUpdate {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        // Only a JSON object: a map visitor, so a sequence is refused (a
        // derived struct would also accept `["name", [grants]]`).
        struct Fields;

        impl<'de> de::Visitor<'de> for Fields {
            type Value = AccessKeyUpdate;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("an object with `name`, `grants` or both")
            }

            fn visit_map<A: de::MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut name = None;
                let mut grants = None;
                while let Some(key) = map.next_key::<std::borrow::Cow<'de, str>>()? {
                    match key.as_ref() {
                        "name" if name.is_none() => name = Some(map.next_value()?),
                        "grants" if grants.is_none() => grants = Some(map.next_value()?),
                        "name" => return Err(de::Error::duplicate_field("name")),
                        "grants" => return Err(de::Error::duplicate_field("grants")),
                        other => return Err(de::Error::unknown_field(other, &["name", "grants"])),
                    }
                }
                AccessKeyUpdate::new(name, grants).map_err(de::Error::custom)
            }
        }

        deserializer.deserialize_map(Fields)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ListError {
    Count { len: usize, min: usize, max: usize },
    Repeated(usize),
}

impl fmt::Display for ListError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Count { len, min, max } => write!(f, "{len} items, expected {min} to {max}"),
            Self::Repeated(i) => write!(f, "item {i} repeats an earlier item"),
        }
    }
}

impl std::error::Error for ListError {}

fn distinct<T: PartialEq>(items: &[T], min: usize, max: usize) -> Result<(), ListError> {
    if !(min..=max).contains(&items.len()) {
        return Err(ListError::Count {
            len: items.len(),
            min,
            max,
        });
    }
    match (1..items.len()).find(|&i| items[..i].contains(&items[i])) {
        Some(i) => Err(ListError::Repeated(i)),
        None => Ok(()),
    }
}

macro_rules! distinct_list {
    ($(#[$doc:meta])* $name:ident, $item:ty) => {
        $(#[$doc])*
        #[derive(Debug, Clone, PartialEq, Eq, Serialize)]
        #[serde(transparent)]
        pub struct $name(Vec<$item>);

        impl $name {
            pub fn new(items: Vec<$item>) -> Result<Self, ListError> {
                distinct(&items, Self::MIN, Self::MAX).map(|()| Self(items))
            }

            pub fn as_slice(&self) -> &[$item] {
                &self.0
            }

            pub fn into_vec(self) -> Vec<$item> {
                self.0
            }
        }

        impl TryFrom<Vec<$item>> for $name {
            type Error = ListError;

            fn try_from(items: Vec<$item>) -> Result<Self, Self::Error> {
                Self::new(items)
            }
        }

        impl<'de> Deserialize<'de> for $name {
            fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
                Self::new(Vec::deserialize(deserializer)?).map_err(de::Error::custom)
            }
        }
    };
}

distinct_list!(TokenScopes, crate::Scope);

impl TokenScopes {
    pub const MIN: usize = 1;
    pub const MAX: usize = 14;
}

distinct_list!(TokenBuckets, crate::BucketName);

impl TokenBuckets {
    pub const MIN: usize = 1;
    pub const MAX: usize = 32;
}

distinct_list!(AllowedIps, crate::IpRange);

impl AllowedIps {
    pub const MIN: usize = 1;
    pub const MAX: usize = 32;
}

/// Reads a field that may be left out and is never null. Goes with `default`.
pub fn deserialize_present<'de, D: Deserializer<'de>, T: Deserialize<'de>>(
    deserializer: D,
) -> Result<Option<T>, D::Error> {
    T::deserialize(deserializer).map(Some)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(transparent)]
pub struct PartNumber(u16);

impl PartNumber {
    pub const MIN: u16 = 1;
    pub const MAX: u16 = 10_000;

    pub fn new(number: u64) -> Result<Self, OutOfBounds> {
        match u16::try_from(number) {
            Ok(n) if (Self::MIN..=Self::MAX).contains(&n) => Ok(Self(n)),
            _ => Err(OutOfBounds {
                value: number,
                min: Self::MIN.into(),
                max: Self::MAX.into(),
            }),
        }
    }

    pub fn get(self) -> u16 {
        self.0
    }
}

impl TryFrom<u64> for PartNumber {
    type Error = OutOfBounds;

    fn try_from(number: u64) -> Result<Self, Self::Error> {
        Self::new(number)
    }
}

impl<'de> Deserialize<'de> for PartNumber {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Self::new(u64::deserialize(deserializer)?).map_err(de::Error::custom)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(transparent)]
pub struct TokenLifetimeDays(u16);

impl TokenLifetimeDays {
    pub const MIN: u16 = 1;
    pub const MAX: u16 = 1000;
    pub const DEFAULT_DAYS: u16 = 90;

    pub fn new(days: u64) -> Result<Self, OutOfBounds> {
        match u16::try_from(days) {
            Ok(d) if (Self::MIN..=Self::MAX).contains(&d) => Ok(Self(d)),
            _ => Err(OutOfBounds {
                value: days,
                min: Self::MIN.into(),
                max: Self::MAX.into(),
            }),
        }
    }

    pub fn get(self) -> u16 {
        self.0
    }
}

impl Default for TokenLifetimeDays {
    fn default() -> Self {
        Self(Self::DEFAULT_DAYS)
    }
}

impl TryFrom<u64> for TokenLifetimeDays {
    type Error = OutOfBounds;

    fn try_from(days: u64) -> Result<Self, Self::Error> {
        Self::new(days)
    }
}

impl From<TokenLifetimeDays> for u64 {
    fn from(value: TokenLifetimeDays) -> Self {
        value.0.into()
    }
}

impl<'de> Deserialize<'de> for TokenLifetimeDays {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Self::new(u64::deserialize(deserializer)?).map_err(de::Error::custom)
    }
}
