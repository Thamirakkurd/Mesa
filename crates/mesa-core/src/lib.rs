//! Pure synchronous domain engine for Mesa: store, event log and spike domain.
//!
//! This crate deliberately depends on no async runtime and no platform
//! bindings. Every operation is synchronous and deterministic so state can be
//! replayed after a WebView renderer crash without any scheduler involved.

pub mod assistant_agent;
pub mod assistant_launch;
mod backend;
mod clock;
mod conversation;
mod error;
mod export;
mod ids;
pub mod pilot_live_session;
pub mod pilot_safety;
pub mod pilot_speech;
mod pricing;
mod proc_event;
mod run;
mod sqlite;
mod store;
pub mod ui_draft;

pub use backend::{AgentBackend, AgentEvent, BackendError, EventStream, RunHandle, RunRequest};
pub use clock::now_ms;
pub use conversation::{
    push_excerpt, truncate_excerpt, AppData, AppearanceMode, ChatMessage, ConversationStore,
    ExcerptLimits, ExportData, HarnessModelEntry, HarnessPrefRow, McpEnvEntry, McpServerConfig,
    McpTestResult, McpTransport, MessageFinal, MessagePageData, MessageRole, MessageStatus,
    MessageUsage, OlderContext, ProjectSummary, ProviderConfig, ReplayIteration, ReplayMessage,
    ReplayPage, SearchHit, SectionSummary, SectionedRunSummary, SectionedSettings, SessionSummary,
    SkillRow, TableRunStatus, TableRunSummary, TableSeatRef, TableSeatStatus, TableSeatSummary,
    ThinkingLevel, ThinkingStep, TurnCheckpointSummary, UsageBucket, UsageEvent, UsageSummary,
    INTERRUPTED_TEXT,
};
pub use error::StoreError;
pub use export::{export_markdown, export_slug};
pub use ids::new_id;
pub use pricing::{
    billing_for, cost_micro, final_billing, format_usd, price_is_known, rates_for, Billing,
    RateCard, DEFAULT_RATES,
};
pub use proc_event::{proc_kind_as_str, proc_kind_from_str, ProcEvent, ProcEventKind};
pub use run::{can_transition, status_as_str, status_from_str, RunId, RunStatus, Transition};
pub use sqlite::search::fts_query;
pub use sqlite::usage::usage_rollup;
pub use sqlite::{tail_on_char_boundary, verify_sqlite_file, SqliteStore, SCHEMA_VERSION};
pub use store::{Store, SNAPSHOT_MAX_RUNS, SNAPSHOT_TEXT_TAIL_BYTES};
