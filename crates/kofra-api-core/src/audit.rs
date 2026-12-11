use serde::{Serialize, Serializer, ser::SerializeStruct};
use serde_json::Value;

use crate::timefmt;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActorType {
    User,
    Token,
    Agent,
}

impl ActorType {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::User => "user",
            Self::Token => "token",
            Self::Agent => "agent",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    Pending,
    Succeeded,
    Refused,
    Failed,
}

impl Outcome {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Succeeded => "succeeded",
            Self::Refused => "refused",
            Self::Failed => "failed",
        }
    }

    pub fn of_status(status: u16) -> Self {
        match status {
            200..=299 => Self::Succeeded,
            400..=499 => Self::Refused,
            _ => Self::Failed,
        }
    }
}

pub const USER_AGENT_MAX: usize = 256;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuditRecord {
    pub id: String,
    pub workspace_id: String,
    pub created_at_ms: u64,
    pub actor_type: ActorType,
    pub actor_id: Option<String>,
    pub credential_id: Option<String>,
    pub operation: String,
    pub target: Option<String>,
    pub dry_run: bool,
    pub outcome: Outcome,
    pub status: Option<u16>,
    pub code: Option<String>,
    pub request_id: String,
    pub ip: Option<String>,
    pub user_agent: Option<String>,
}

impl AuditRecord {
    pub fn to_json(&self) -> Value {
        serde_json::to_value(AuditEntry(self)).expect("audit entry contains only JSON primitives")
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct AuditListBody {
    #[serde(serialize_with = "serialize_entries")]
    pub(crate) data: Vec<AuditRecord>,
    pub(crate) next_cursor: Option<String>,
}

fn serialize_entries<S: Serializer>(
    rows: &[AuditRecord],
    serializer: S,
) -> Result<S::Ok, S::Error> {
    serializer.collect_seq(rows.iter().map(AuditEntry))
}

struct AuditEntry<'a>(&'a AuditRecord);

impl Serialize for AuditEntry<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let row = self.0;
        let mut entry = serializer.serialize_struct("AuditEntry", 14)?;
        entry.serialize_field("actor_id", &row.actor_id)?;
        entry.serialize_field("actor_type", row.actor_type.as_str())?;
        entry.serialize_field("code", &row.code)?;
        entry.serialize_field("created_at", &timefmt::format(row.created_at_ms))?;
        entry.serialize_field("credential_id", &row.credential_id)?;
        entry.serialize_field("dry_run", &row.dry_run)?;
        entry.serialize_field("id", &row.id)?;
        entry.serialize_field("ip", &row.ip)?;
        entry.serialize_field("operation", &row.operation)?;
        entry.serialize_field("outcome", row.outcome.as_str())?;
        entry.serialize_field("request_id", &row.request_id)?;
        entry.serialize_field("status", &row.status)?;
        entry.serialize_field("target", &row.target)?;
        entry.serialize_field("user_agent", &row.user_agent)?;
        entry.end()
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AuditFilter {
    /// A member (`usr_`) or an API token (`tok_`).
    pub actor: Option<String>,
    pub operation: Option<String>,
    /// At or after, Unix ms.
    pub since_ms: Option<u64>,
    /// Before, Unix ms.
    pub until_ms: Option<u64>,
}

impl AuditFilter {
    pub fn matches(&self, row: &AuditRecord) -> bool {
        let actor_ok = match &self.actor {
            None => true,
            Some(a) if a.starts_with("tok_") => row.credential_id.as_deref() == Some(a.as_str()),
            Some(a) => row.actor_id.as_deref() == Some(a.as_str()),
        };
        actor_ok
            && self.operation.as_ref().is_none_or(|o| row.operation == *o)
            && self.since_ms.is_none_or(|s| row.created_at_ms >= s)
            && self.until_ms.is_none_or(|u| row.created_at_ms < u)
    }
}

pub fn clean_target(target: Option<&str>) -> Option<String> {
    clean_user_agent(target)
}

pub fn clean_user_agent(ua: Option<&str>) -> Option<String> {
    let cleaned: String = ua?
        .chars()
        .filter(|c| !c.is_control())
        .take(USER_AGENT_MAX)
        .collect();
    let trimmed = cleaned.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn user_agents_lose_control_characters_and_length() {
        assert_eq!(
            clean_user_agent(Some("curl/8\u{1b}[31m\u{7}x")),
            Some("curl/8[31mx".to_owned())
        );
        assert_eq!(clean_user_agent(Some(" \u{0} ")), None);
        assert_eq!(
            clean_user_agent(Some(&"a".repeat(1000))).map(|s| s.len()),
            Some(USER_AGENT_MAX)
        );
        assert_eq!(clean_user_agent(None), None);
    }

    #[test]
    fn outcomes_follow_the_status() {
        assert_eq!(Outcome::of_status(201), Outcome::Succeeded);
        assert_eq!(Outcome::of_status(409), Outcome::Refused);
        assert_eq!(Outcome::of_status(503), Outcome::Failed);
    }
}
