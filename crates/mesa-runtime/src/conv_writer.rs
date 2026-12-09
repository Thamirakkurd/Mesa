//! Synchronous conversation commands handled by the SQLite writer thread.
//!
//! Every mutation runs on the single writer thread, FIFO-ordered with the
//! Spike 1/2 writer commands, so an `AppSnapshot` requested after a mutation
//! always observes the committed state.

use mesa_core::{
    AppData, ChatMessage, ConversationStore, MessageFinal, MessagePageData, ProjectSummary,
    ProviderConfig, SessionSummary, StoreError, ThinkingLevel,
};
use tokio::sync::oneshot;

use crate::config::{APP_MESSAGE_LIMIT, APP_SESSION_LIMIT, PAGE_LIMIT};

/// History and provider metadata needed to begin one generation turn.
pub struct GenerationContext {
    pub history: Vec<ChatMessage>,
    pub provider: Option<ProviderConfig>,
}

/// Commands drained by the writer thread for the Phase 1 app state.
pub enum ConvCmd {
    CreateSession(SessionSummary),
    RenameSession {
        id: String,
        title: String,
        at_ms: u64,
    },
    UpdateSessionModel {
        id: String,
        provider_id: String,
        model_id: String,
        thinking: ThinkingLevel,
        at_ms: u64,
    },
    DeleteSession {
        id: String,
    },
    SetActiveSession(Option<String>),
    SetActiveProject(Option<String>),
    InsertMessage(ChatMessage),
    MessageProgress {
        id: String,
        content: String,
        thinking: String,
    },
    FinalizeMessage(MessageFinal),
    SaveProviderConfig(ProviderConfig),
    LoadApp {
        reply: oneshot::Sender<Result<AppData, StoreError>>,
    },
    LoadPage {
        session_id: String,
        before_message_id: String,
        reply: oneshot::Sender<Result<MessagePageData, StoreError>>,
    },
    GetSession {
        id: String,
        reply: oneshot::Sender<Result<Option<SessionSummary>, StoreError>>,
    },
    GetActiveProject {
        reply: oneshot::Sender<Result<Option<String>, StoreError>>,
    },
    CreateProject(ProjectSummary),
    SelectProject {
        id: String,
        at_ms: u64,
    },
    DeleteProject {
        id: String,
    },
    LoadGenerationContext {
        session_id: String,
        provider_id: String,
        history_limit: usize,
        reply: oneshot::Sender<Result<GenerationContext, StoreError>>,
    },
}

/// Apply one conversation command. Errors are logged without message content.
pub(crate) fn handle_conv<S: ConversationStore>(store: &mut S, cmd: ConvCmd) {
    match cmd {
        ConvCmd::CreateSession(session) => {
            if let Err(err) = store.create_session(&session) {
                log::error!("conv create session failed: {err}");
            }
        }
        ConvCmd::RenameSession { id, title, at_ms } => {
            if let Err(err) = store.rename_session(&id, &title, at_ms) {
                log::error!("conv rename session failed: {err}");
            }
        }
        ConvCmd::UpdateSessionModel {
            id,
            provider_id,
            model_id,
            thinking,
            at_ms,
        } => {
            if let Err(err) =
                store.update_session_model(&id, &provider_id, &model_id, thinking, at_ms)
            {
                log::error!("conv session model update failed: {err}");
            }
        }
        ConvCmd::DeleteSession { id } => {
            if let Err(err) = store.delete_session(&id) {
                log::error!("conv delete session failed: {err}");
            }
        }
        ConvCmd::SetActiveSession(id) => {
            if let Err(err) = store.set_active_session(id.as_deref()) {
                log::error!("conv active session update failed: {err}");
            }
        }
        ConvCmd::SetActiveProject(id) => {
            if let Err(err) = store.set_active_project(id.as_deref()) {
                log::error!("conv active project update failed: {err}");
            }
        }
        ConvCmd::InsertMessage(message) => {
            if let Err(err) = store.insert_message(&message) {
                log::error!("conv insert message failed: {err}");
            }
        }
        ConvCmd::MessageProgress {
            id,
            content,
            thinking,
        } => {
            if let Err(err) = store.update_message_progress(&id, &content, &thinking) {
                log::error!("conv message progress failed: {err}");
            }
        }
        ConvCmd::FinalizeMessage(final_message) => {
            if let Err(err) = store.finalize_message(&final_message) {
                log::error!("conv message finalize failed: {err}");
            }
        }
        ConvCmd::SaveProviderConfig(config) => {
            if let Err(err) = store.save_provider_config(&config) {
                log::error!("conv provider config save failed: {err}");
            }
        }
        ConvCmd::LoadApp { reply } => load_app(store, reply),
        ConvCmd::LoadPage {
            session_id,
            before_message_id,
            reply,
        } => load_page(store, &session_id, &before_message_id, reply),
        ConvCmd::GetSession { id, reply } => get_session(store, &id, reply),
        ConvCmd::GetActiveProject { reply } => {
            let result = store.active_project_id();
            if reply.send(result).is_err() {
                log::debug!("active project receiver was dropped");
            }
        }
        ConvCmd::CreateProject(project) => {
            if let Err(err) = store.create_project(&project) {
                log::error!("conv create project failed: {err}");
            }
        }
        ConvCmd::SelectProject { id, at_ms } => {
            if let Err(err) = store.set_active_project(Some(&id)) {
                log::error!("conv select project failed: {err}");
            }
            if let Err(err) = store.touch_project(&id, at_ms) {
                log::error!("conv touch project failed: {err}");
            }
        }
        ConvCmd::DeleteProject { id } => {
            if let Err(err) = store.delete_project(&id) {
                log::error!("conv delete project failed: {err}");
            }
        }
        ConvCmd::LoadGenerationContext {
            session_id,
            provider_id,
            history_limit,
            reply,
        } => load_generation(store, &session_id, &provider_id, history_limit, reply),
    }
}

fn load_app<S: ConversationStore>(store: &S, reply: oneshot::Sender<Result<AppData, StoreError>>) {
    let result = store.load_app_data(APP_MESSAGE_LIMIT, APP_SESSION_LIMIT);
    if let Err(err) = &result {
        log::error!("conv app data load failed: {err}");
    }
    if reply.send(result).is_err() {
        log::debug!("app data receiver was dropped");
    }
}

fn load_page<S: ConversationStore>(
    store: &S,
    session_id: &str,
    before_message_id: &str,
    reply: oneshot::Sender<Result<MessagePageData, StoreError>>,
) {
    let result = store.messages_before(session_id, before_message_id, PAGE_LIMIT);
    if let Err(err) = &result {
        log::error!("conv message page load failed: {err}");
    }
    if reply.send(result).is_err() {
        log::debug!("message page receiver was dropped");
    }
}

fn get_session<S: ConversationStore>(
    store: &S,
    id: &str,
    reply: oneshot::Sender<Result<Option<SessionSummary>, StoreError>>,
) {
    let result = store.get_session(id);
    if let Err(err) = &result {
        log::error!("conv session lookup failed: {err}");
    }
    if reply.send(result).is_err() {
        log::debug!("session lookup receiver was dropped");
    }
}

fn load_generation<S: ConversationStore>(
    store: &S,
    session_id: &str,
    provider_id: &str,
    history_limit: usize,
    reply: oneshot::Sender<Result<GenerationContext, StoreError>>,
) {
    let result: Result<GenerationContext, StoreError> = (|| {
        let page = store.latest_messages(session_id, history_limit)?;
        let provider = store.get_provider_config(provider_id)?;
        Ok(GenerationContext {
            history: page.messages,
            provider,
        })
    })();
    if let Err(err) = &result {
        log::error!("conv generation context load failed: {err}");
    }
    if reply.send(result).is_err() {
        log::debug!("generation context receiver was dropped");
    }
}
