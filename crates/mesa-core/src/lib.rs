//! Pure synchronous domain engine for Mesa: its store and its rules.
//!
//! This crate deliberately depends on no async runtime and no platform
//! bindings. Every operation is synchronous and deterministic so state can be
//! replayed after a WebView renderer crash without any scheduler involved.

pub mod assistant;
mod clock;
mod conversation;
mod error;
mod export;
mod ids;
pub mod pilot_safety;
mod pricing;
mod proc_event;
mod sqlite;
mod store;
mod text;

pub use clock::now_ms;
pub use conversation::{
    AppData, AppearanceMode, ChatMessage, ConversationStore, ExportData, HarnessModelEntry,
    HarnessPrefRow, McpEnvEntry, McpServerConfig, McpTestResult, McpTransport, MessageFinal,
    MessagePageData, MessageRole, MessageStatus, MessageUsage, ProjectSummary, ProviderConfig,
    SearchHit, SectionSummary, SectionedRunSummary, SectionedSettings, SessionSummary, SkillRow,
    TableRunStatus, TableRunSummary, TableSeatRef, TableSeatStatus, TableSeatSummary,
    ThinkingLevel, ThinkingStep, TurnCheckpointSummary, UsageBucket, UsageEvent, UsageSummary,
    INTERRUPTED_TEXT,
};
pub use error::StoreError;
pub use export::{export_markdown, export_slug};
pub use ids::new_id;
pub use pricing::{
    billing_for, cost_micro, format_usd, rates_for, Billing, RateCard, DEFAULT_RATES,
};
pub use proc_event::{proc_kind_as_str, proc_kind_from_str, ProcEvent, ProcEventKind};
pub use sqlite::search::fts_query;
pub use sqlite::usage::usage_rollup;
pub use sqlite::{verify_sqlite_file, SqliteStore, SCHEMA_VERSION};
pub use store::Store;
pub use text::tail_on_char_boundary;
