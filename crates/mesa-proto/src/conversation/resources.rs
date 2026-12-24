//! What Mesa takes of the phone's storage and memory.

use serde::{Deserialize, Serialize};

/// One part of it, such as the models.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResourcePart {
    pub name: String,
    /// More about it, or nothing.
    pub about: String,
    pub bytes: u64,
}

/// What is free now, and what Mesa has in memory. Quick to find out.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResourceStatus {
    pub memory_total: u64,
    pub memory_free: u64,
    pub in_memory: Vec<ResourcePart>,
    /// Something of it is not in use and can be taken out now.
    pub can_free: bool,
    pub storage_total: u64,
    pub storage_free: u64,
}

impl StorageReport {
    /// The part that only building apps needs.
    pub const BUILD_TOOLS: &'static str = "Tools for building apps";
}

/// What Mesa keeps in the phone's storage. Counting takes a moment.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StorageReport {
    pub parts: Vec<ResourcePart>,
    /// What installs left behind. Nothing is lost when it goes.
    pub leftovers: u64,
    /// It is being counted or cleaned.
    pub busy: bool,
    /// How the last clean-up went.
    pub note: String,
}
