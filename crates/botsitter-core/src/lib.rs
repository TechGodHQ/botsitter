//! Pure domain core for BotSitter.
//!
//! This crate owns no transport, opens no sockets and performs no I/O. The
//! generated surfaces and the server crate adapt these models.

use serde::{Deserialize, Serialize};

pub mod models;
pub mod validation;

pub use models::{
    DeletedEntity, Folder, FolderList, Topic, TopicList, EVERYTHING_TOPIC_ID, EVERYTHING_TOPIC_NAME,
};
pub use validation::{normalize_name, valid_idempotency_key};

/// Number of design laws in `.creed/config/context.md`.
pub const DESIGN_LAWS: u8 = 8;

/// Identity and law summary returned by the `botsitter_info` operation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BotsitterInfo {
    /// Service name.
    pub name: String,
    /// Service version answering the request.
    pub version: String,
    /// Number of design laws the service carries.
    pub laws: u8,
    /// Laws 2, 3, 4 and 6: the server makes no outgoing network calls.
    pub outgoing_network_calls: bool,
    /// Persistence backend currently backing the service.
    pub storage: String,
}

impl BotsitterInfo {
    /// Build the canonical info value for `version`.
    #[must_use]
    pub fn current(version: impl Into<String>) -> Self {
        Self {
            name: "botsitter".to_owned(),
            version: version.into(),
            laws: DESIGN_LAWS,
            outgoing_network_calls: false,
            storage: "sqlite".to_owned(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn info_names_the_service_and_the_no_outgoing_calls_guarantee() {
        let info = BotsitterInfo::current("0.1.0");
        assert_eq!(info.name, "botsitter");
        assert_eq!(info.version, "0.1.0");
        assert_eq!(info.laws, DESIGN_LAWS);
        assert!(!info.outgoing_network_calls);
        assert_eq!(info.storage, "sqlite");
    }

    #[test]
    fn info_serializes_with_the_declared_field_names() {
        let info = BotsitterInfo::current("0.1.0");
        let json = serde_json::to_value(&info).expect("info serializes");
        assert_eq!(json["name"], "botsitter");
        assert_eq!(json["laws"], 8);
        assert_eq!(json["outgoing_network_calls"], false);
        assert_eq!(json["storage"], "sqlite");
    }
}
