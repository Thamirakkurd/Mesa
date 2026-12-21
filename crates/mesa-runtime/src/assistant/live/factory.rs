//! Picks the live backend from the assistant settings.
//!
//! Everything here is a pure decision: which backend, which key, whether the
//! disclosure covers it. The session uses it to refuse a start *before*
//! touching the microphone or the screen, and never sees the key itself -
//! only whether one exists.

use mesa_proto::{AssistantBackendKind, AssistantSettings};

use crate::assistant::live::gemini_duplex::{DuplexConfig, GeminiDuplex};
use crate::assistant::live::gemini_live::GeminiLive;
use crate::assistant::live::openai_realtime::OpenAiRealtime;
use crate::assistant::live::traits::LiveBackend;

/// The provider key a backend needs, and the vendor it discloses.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Requirement {
    /// Key name in the provider store (`"gemini"`, `"openai"`).
    pub key: &'static str,
    /// Vendor shown in the disclosure text.
    pub vendor: &'static str,
}

/// What a backend kind needs before it can connect, if it is a live one.
pub fn requirement(kind: AssistantBackendKind) -> Option<Requirement> {
    let (key, vendor) = match kind {
        AssistantBackendKind::GeminiLive1 | AssistantBackendKind::GeminiLiveDuplex1 => {
            ("gemini", "google")
        }
        AssistantBackendKind::OpenAiRealtime => ("openai", "openai"),
        AssistantBackendKind::Planner => return None,
    };
    Some(Requirement { key, vendor })
}

/// Why a live start cannot proceed. Carries no secret.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LiveRefusal {
    /// No API key for the vendor.
    MissingKey,
    /// The disclosure has not been accepted.
    Undisclosed,
}

impl LiveRefusal {
    /// User-facing text, safe to show and to log.
    pub fn message(&self, kind: AssistantBackendKind) -> String {
        match self {
            Self::MissingKey => {
                let vendor = match kind {
                    AssistantBackendKind::OpenAiRealtime => "OpenAI",
                    _ => "Gemini",
                };
                format!("No key for {vendor}. Add it in Providers & Models.")
            }
            Self::Undisclosed => "Review and accept the assistant disclosure first.".to_owned(),
        }
    }
}

/// Check the preconditions for a live backend.
///
/// `has_key` reports whether the provider store holds a key, so the caller
/// decides how to read it and no key ever enters this module.
pub fn check(
    kind: AssistantBackendKind,
    settings: &AssistantSettings,
    has_key: impl FnOnce(&str) -> bool,
) -> Result<Option<Requirement>, LiveRefusal> {
    let Some(required) = requirement(kind) else {
        return Ok(None);
    };
    if !has_key(required.key) {
        return Err(LiveRefusal::MissingKey);
    }
    let disclosed = settings.disclosure_accepted
        && settings
            .disclosed_providers
            .iter()
            .any(|vendor| vendor == required.vendor);
    if !disclosed {
        return Err(LiveRefusal::Undisclosed);
    }
    Ok(Some(required))
}

/// Build the backend for `kind`.
///
/// The key is handed to the backend here and nowhere else; backends redact
/// their endpoint when reporting it.
pub fn backend(kind: AssistantBackendKind, key: Option<&str>) -> Option<Box<dyn LiveBackend>> {
    let key = key?;
    Some(match kind {
        AssistantBackendKind::GeminiLive1 => Box::new(GeminiLive::new(key)),
        AssistantBackendKind::GeminiLiveDuplex1 => {
            Box::new(GeminiDuplex::new(DuplexConfig::new(key)))
        }
        AssistantBackendKind::OpenAiRealtime => Box::new(OpenAiRealtime::new(key)),
        AssistantBackendKind::Planner => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn disclosed() -> AssistantSettings {
        AssistantSettings {
            disclosure_accepted: true,
            disclosed_providers: vec!["google".to_owned(), "openai".to_owned()],
            ..AssistantSettings::default()
        }
    }

    #[test]
    fn planner_needs_nothing() {
        assert_eq!(requirement(AssistantBackendKind::Planner), None);
        assert_eq!(
            check(
                AssistantBackendKind::Planner,
                &AssistantSettings::default(),
                |_| false
            ),
            Ok(None)
        );
    }

    #[test]
    fn a_missing_key_refuses_before_anything_starts() {
        let refusal = check(AssistantBackendKind::GeminiLive1, &disclosed(), |_| false);
        assert_eq!(refusal, Err(LiveRefusal::MissingKey));
        assert_eq!(
            LiveRefusal::MissingKey.message(AssistantBackendKind::OpenAiRealtime),
            "No key for OpenAI. Add it in Providers & Models."
        );
    }

    #[test]
    fn an_unaccepted_disclosure_refuses() {
        let settings = AssistantSettings {
            disclosure_accepted: true,
            disclosed_providers: vec!["openai".to_owned()],
            ..AssistantSettings::default()
        };
        assert_eq!(
            check(AssistantBackendKind::GeminiLive1, &settings, |_| true),
            Err(LiveRefusal::Undisclosed)
        );
        // The vendor it does disclose still works.
        assert!(check(AssistantBackendKind::OpenAiRealtime, &settings, |_| true).is_ok());
    }

    #[test]
    fn backends_are_only_built_with_a_key() {
        assert!(backend(AssistantBackendKind::OpenAiRealtime, None).is_none());
        assert!(backend(AssistantBackendKind::OpenAiRealtime, Some("k")).is_some());
        assert!(backend(AssistantBackendKind::Planner, Some("k")).is_none());
    }
}
