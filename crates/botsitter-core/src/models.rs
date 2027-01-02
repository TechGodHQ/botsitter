//! Pure domain models for BotSitter folders and topics.

use serde::{Deserialize, Serialize};

/// Fixed id of the built-in `everything` topic (contract §2.3).
pub const EVERYTHING_TOPIC_ID: &str = "00000000-0000-0000-0000-000000000001";

/// Fixed name of the built-in `everything` topic.
pub const EVERYTHING_TOPIC_NAME: &str = "everything";

/// One folder in the single folder list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Folder {
    /// Folder id (UUID).
    pub id: String,
    /// Folder name, 1–200 characters after trimming.
    pub name: String,
    /// Position in the folder list, `>= 0`; unique per folder.
    pub order: i64,
}

/// The complete folder list, ordered by `order`, then `id`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FolderList {
    /// Folders in display order.
    pub folders: Vec<Folder>,
}

/// A long-lived topic that holds tasks and messages.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Topic {
    /// Topic id (UUID), or the fixed `everything` id.
    pub id: String,
    /// Topic name, 1–200 characters after trimming.
    pub name: String,
    /// Folder the topic is filed in; `None` means unfiled.
    pub folder_id: Option<String>,
    /// When the topic was archived; `None` while active.
    pub archived_at: Option<String>,
    /// Creation timestamp (RFC 3339, UTC).
    pub created_at: String,
    /// Newest activity timestamp (RFC 3339, UTC).
    pub last_activity_at: String,
}

impl Topic {
    /// Whether this is the built-in `everything` topic.
    #[must_use]
    pub fn is_builtin(&self) -> bool {
        self.id == EVERYTHING_TOPIC_ID
    }
}

/// A topic list with `everything` first and the rest ordered by recency.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TopicList {
    /// Topics in display order.
    pub topics: Vec<Topic>,
}

/// Result of a delete operation that removes one entity.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeletedEntity {
    /// Id of the deleted entity.
    pub id: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builtin_topic_constants_match_the_contract() {
        assert_eq!(EVERYTHING_TOPIC_ID, "00000000-0000-0000-0000-000000000001");
        assert_eq!(EVERYTHING_TOPIC_NAME, "everything");
    }

    #[test]
    fn topic_serializes_with_the_declared_field_names() {
        let topic = Topic {
            id: EVERYTHING_TOPIC_ID.to_owned(),
            name: EVERYTHING_TOPIC_NAME.to_owned(),
            folder_id: None,
            archived_at: None,
            created_at: "2027-01-01T00:00:00.000Z".to_owned(),
            last_activity_at: "2027-01-01T00:00:00.000Z".to_owned(),
        };
        assert!(topic.is_builtin());
        let json = serde_json::to_value(&topic).expect("topic serializes");
        assert_eq!(json["id"], EVERYTHING_TOPIC_ID);
        assert_eq!(json["folder_id"], serde_json::Value::Null);
        assert_eq!(json["archived_at"], serde_json::Value::Null);
        assert_eq!(json["name"], "everything");
    }
}
