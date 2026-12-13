//! Pure synchronous Phase 5 Draft UI domain logic: framework detection,
//! change classification, and the zero-token Kotlin UI translator.

pub mod classify;
pub mod detect;
pub mod kotlin;

pub use classify::{classify_changes, DraftAction};
pub use detect::{detect_framework, DetectionResult};
pub use kotlin::{translate_project, TranslatedBundle};
