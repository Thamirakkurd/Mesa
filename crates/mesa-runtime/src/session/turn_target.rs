//! Immutable identity of the workspace a turn was composed for.
//!
//! A queued or steering turn is bound, at the moment the user submits it, to
//! the session, project id, project root and (when one is live) Draft UI
//! activation it was written for. Nothing here touches the filesystem or the
//! actor: [`TargetWorld`] is a plain snapshot of what is true *now*, and
//! [`validate`] compares the two. A mismatch is never repaired by picking
//! another workspace; the caller pauses the queue instead.

/// One live Draft UI activation. `activation` increases every time a draft is
/// started, so closing and re-opening a draft for the same project is a
/// different binding.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DraftBinding {
    pub(crate) project_id: String,
    /// Workspace-relative guest root, e.g. `.mesa-drafts/<root>`.
    pub(crate) guest_root: String,
    pub(crate) activation: u64,
}

/// What kind of workspace a turn runs in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TargetKind {
    /// No project: no checkpoints, no workspace mount for CLIs.
    General,
    /// A real project directory (checkpoints and auto-commit apply).
    Project,
    /// An isolated Draft UI copy of a project (never checkpoints the real one).
    Draft,
}

/// The workspace one turn is bound to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TurnTarget {
    pub(crate) session_id: String,
    pub(crate) project_id: Option<String>,
    /// Directory name of the real project relative to the workspace root.
    pub(crate) root_path: Option<String>,
    pub(crate) draft: Option<DraftBinding>,
}

impl TurnTarget {
    pub(crate) fn kind(&self) -> TargetKind {
        if self.draft.is_some() {
            TargetKind::Draft
        } else if self.project_id.is_some() {
            TargetKind::Project
        } else {
            TargetKind::General
        }
    }

    /// Real project directory name used for attachment guest paths; empty for
    /// General.
    pub(crate) fn attachment_root(&self) -> &str {
        self.root_path.as_deref().unwrap_or("")
    }

    /// Guest working directory below `/workspace`, or `None` for General.
    pub(crate) fn guest_cwd(&self) -> Option<String> {
        if let Some(draft) = &self.draft {
            return Some(format!("/workspace/{}", draft.guest_root));
        }
        self.root_path
            .as_ref()
            .map(|root| format!("/workspace/{root}"))
    }

    /// Workspace-relative root the API tool loop is confined to.
    pub(crate) fn tool_root(&self) -> Option<String> {
        if let Some(draft) = &self.draft {
            return Some(draft.guest_root.clone());
        }
        self.root_path
            .as_ref()
            .map(|root| root.trim().trim_matches('/').to_owned())
    }

    /// Only a turn in a real project may checkpoint or auto-commit it.
    pub(crate) fn may_checkpoint(&self) -> bool {
        self.kind() == TargetKind::Project
    }
}

/// What the database says about the session a turn names.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) enum SessionState {
    /// The turn names no session: an intentional new chat.
    #[default]
    New,
    /// The session row exists; `project_id` is the project it was stored with
    /// (`None` for a General chat).
    Exists { project_id: Option<String> },
    /// A non-empty session id with no row (deleted or never created).
    Missing,
}

/// Snapshot of the live workspace state a target is validated against.
#[derive(Debug, Clone, Default)]
pub(crate) struct TargetWorld {
    pub(crate) session: SessionState,
    /// A database lookup (session, active project or project list) failed, so
    /// nothing in this snapshot can be trusted. Never read as "General" or
    /// "missing".
    pub(crate) lookup_failed: bool,
    pub(crate) active_project_id: Option<String>,
    /// `(project id, root directory name)` of every existing project.
    pub(crate) projects: Vec<(String, String)>,
    /// The live (non-idle) draft, if any.
    pub(crate) draft: Option<DraftBinding>,
}

impl TargetWorld {
    fn root_of(&self, project_id: &str) -> Option<&str> {
        self.projects
            .iter()
            .find(|(id, _)| id == project_id)
            .map(|(_, root)| root.as_str())
    }
}

/// Why a bound turn can no longer run where it was composed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Mismatch {
    SessionDeleted,
    /// The stored chat belongs to a different project (or to General) than
    /// the workspace the turn is bound to / the active one.
    SessionOtherProject,
    /// A database lookup failed; the target could not be verified.
    LookupFailed,
    ProjectDeleted,
    ProjectSwitched,
    ProjectMoved,
    DraftClosed,
    DraftReplaced,
    DraftStarted,
}

impl Mismatch {
    /// User-facing reason shown next to Resume / Cancel.
    pub(crate) fn message(&self) -> &'static str {
        match self {
            Self::SessionDeleted => "Queue paused: that chat was deleted.",
            Self::SessionOtherProject => {
                "Queue paused: that chat belongs to a different project. Switch back and Resume."
            }
            Self::LookupFailed => "Queue paused: could not verify the chat or project. Try Resume.",
            Self::ProjectDeleted => "Queue paused: that project was deleted.",
            Self::ProjectSwitched => "Queue paused: you switched projects. Switch back and Resume.",
            Self::ProjectMoved => "Queue paused: the project folder changed.",
            Self::DraftClosed => "Queue paused: the draft it was written for is closed.",
            Self::DraftReplaced => "Queue paused: the draft was replaced by a newer one.",
            Self::DraftStarted => "Queue paused: a draft was started for this project.",
        }
    }
}

impl Mismatch {
    /// User-facing reason a *new* send was refused (nothing was queued).
    pub(crate) fn send_message(&self) -> &'static str {
        match self {
            Self::SessionDeleted => "Not sent: that chat no longer exists.",
            Self::SessionOtherProject => {
                "Not sent: that chat belongs to a different project. Switch to its project first."
            }
            Self::LookupFailed => "Not sent: could not verify the chat or project. Try again.",
            Self::ProjectDeleted => {
                "Not sent: the active project no longer exists. Pick a project or General."
            }
            Self::ProjectSwitched
            | Self::ProjectMoved
            | Self::DraftClosed
            | Self::DraftReplaced
            | Self::DraftStarted => "Not sent: the workspace changed. Try again.",
        }
    }
}

/// Check a named session against the project a turn runs in. A turn that
/// names no session (`session_id` empty) is an intentional new chat and is
/// created later in `project`.
fn check_session(
    session_id: &str,
    state: &SessionState,
    project: Option<&str>,
) -> Result<(), Mismatch> {
    if session_id.is_empty() {
        return Ok(());
    }
    match state {
        SessionState::Exists { project_id } if project_id.as_deref() == project => Ok(()),
        SessionState::Exists { .. } => Err(Mismatch::SessionOtherProject),
        SessionState::New | SessionState::Missing => Err(Mismatch::SessionDeleted),
    }
}

/// Bind a new turn to the workspace that is live right now.
///
/// A named session must exist and be stored with the active project (or with
/// no project while General is active); anything else is refused rather than
/// run in whichever workspace happens to be selected.
pub(crate) fn capture(session_id: &str, world: &TargetWorld) -> Result<TurnTarget, Mismatch> {
    if world.lookup_failed {
        return Err(Mismatch::LookupFailed);
    }
    let Some(project_id) = world.active_project_id.clone() else {
        check_session(session_id, &world.session, None)?;
        return Ok(TurnTarget {
            session_id: session_id.to_owned(),
            project_id: None,
            root_path: None,
            draft: None,
        });
    };
    let root = world
        .root_of(&project_id)
        .ok_or(Mismatch::ProjectDeleted)?
        .to_owned();
    check_session(session_id, &world.session, Some(&project_id))?;
    let draft = world
        .draft
        .clone()
        .filter(|draft| draft.project_id == project_id);
    Ok(TurnTarget {
        session_id: session_id.to_owned(),
        project_id: Some(project_id),
        root_path: Some(root),
        draft,
    })
}

/// Check that `bound` still names the live workspace, without touching it.
pub(crate) fn validate(bound: &TurnTarget, world: &TargetWorld) -> Result<(), Mismatch> {
    if world.lookup_failed {
        return Err(Mismatch::LookupFailed);
    }
    if !bound.session_id.is_empty() && !matches!(world.session, SessionState::Exists { .. }) {
        return Err(Mismatch::SessionDeleted);
    }
    // The workspace is judged first so a project switch reports as such; the
    // stored chat's owner is checked last.
    validate_workspace(bound, world)?;
    check_session(
        &bound.session_id,
        &world.session,
        bound.project_id.as_deref(),
    )
}

fn validate_workspace(bound: &TurnTarget, world: &TargetWorld) -> Result<(), Mismatch> {
    let Some(project_id) = bound.project_id.as_deref() else {
        return if world.active_project_id.is_some() {
            Err(Mismatch::ProjectSwitched)
        } else {
            Ok(())
        };
    };
    let Some(root) = world.root_of(project_id) else {
        return Err(Mismatch::ProjectDeleted);
    };
    if world.active_project_id.as_deref() != Some(project_id) {
        return Err(Mismatch::ProjectSwitched);
    }
    if bound.root_path.as_deref() != Some(root) {
        return Err(Mismatch::ProjectMoved);
    }
    let live = world
        .draft
        .as_ref()
        .filter(|draft| draft.project_id == project_id);
    match (&bound.draft, live) {
        (None, None) => Ok(()),
        (None, Some(_)) => Err(Mismatch::DraftStarted),
        (Some(_), None) => Err(Mismatch::DraftClosed),
        (Some(bound), Some(live)) if bound == live => Ok(()),
        (Some(_), Some(_)) => Err(Mismatch::DraftReplaced),
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub(crate) fn draft(activation: u64) -> DraftBinding {
        DraftBinding {
            project_id: "p-a".to_owned(),
            guest_root: ".mesa-drafts/alpha".to_owned(),
            activation,
        }
    }

    pub(crate) fn world(active: Option<&str>, draft: Option<DraftBinding>) -> TargetWorld {
        TargetWorld {
            session: SessionState::Exists {
                project_id: active.map(str::to_owned),
            },
            lookup_failed: false,
            active_project_id: active.map(str::to_owned),
            projects: vec![
                ("p-a".to_owned(), "alpha".to_owned()),
                ("p-b".to_owned(), "beta".to_owned()),
            ],
            draft,
        }
    }

    #[test]
    fn general_projects_and_drafts_are_distinct_kinds() {
        let general = capture("s", &world(None, None)).expect("general");
        let project = capture("s", &world(Some("p-a"), None)).expect("project");
        let drafted = capture("s", &world(Some("p-a"), Some(draft(1)))).expect("draft");
        assert_eq!(general.kind(), TargetKind::General);
        assert_eq!(project.kind(), TargetKind::Project);
        assert_eq!(drafted.kind(), TargetKind::Draft);
        assert_eq!(general.guest_cwd(), None);
        assert_eq!(project.guest_cwd().as_deref(), Some("/workspace/alpha"));
        assert_eq!(
            drafted.guest_cwd().as_deref(),
            Some("/workspace/.mesa-drafts/alpha")
        );
        assert_eq!(drafted.attachment_root(), "alpha");
    }

    #[test]
    fn only_a_real_project_may_checkpoint() {
        let general = capture("s", &world(None, None)).expect("general");
        let project = capture("s", &world(Some("p-a"), None)).expect("project");
        let drafted = capture("s", &world(Some("p-a"), Some(draft(1)))).expect("draft");
        assert!(!general.may_checkpoint());
        assert!(project.may_checkpoint());
        assert!(!drafted.may_checkpoint());
    }

    #[test]
    fn a_draft_of_another_project_does_not_bind_this_one() {
        let mut other = draft(1);
        other.project_id = "p-b".to_owned();
        let target = capture("s", &world(Some("p-a"), Some(other))).expect("project");
        assert_eq!(target.kind(), TargetKind::Project);
    }

    #[test]
    fn capture_never_falls_back_when_the_active_project_is_missing() {
        assert_eq!(
            capture("s", &world(Some("p-gone"), None)),
            Err(Mismatch::ProjectDeleted)
        );
    }

    #[test]
    fn validation_catches_every_way_the_workspace_can_change() {
        let bound_a = capture("s", &world(Some("p-a"), None)).expect("a");
        assert_eq!(validate(&bound_a, &world(Some("p-a"), None)), Ok(()));
        assert_eq!(
            validate(&bound_a, &world(Some("p-b"), None)),
            Err(Mismatch::ProjectSwitched)
        );
        assert_eq!(
            validate(&bound_a, &world(None, None)),
            Err(Mismatch::ProjectSwitched)
        );
        let mut gone = world(Some("p-a"), None);
        gone.projects.retain(|(id, _)| id != "p-a");
        assert_eq!(validate(&bound_a, &gone), Err(Mismatch::ProjectDeleted));
        let mut moved = world(Some("p-a"), None);
        moved.projects[0].1 = "alpha-2".to_owned();
        assert_eq!(validate(&bound_a, &moved), Err(Mismatch::ProjectMoved));
        let mut deleted = world(Some("p-a"), None);
        deleted.session = SessionState::Missing;
        assert_eq!(validate(&bound_a, &deleted), Err(Mismatch::SessionDeleted));
        assert_eq!(
            validate(&bound_a, &world(Some("p-a"), Some(draft(1)))),
            Err(Mismatch::DraftStarted)
        );
    }

    #[test]
    fn general_turns_pause_when_a_project_becomes_active() {
        let general = capture("s", &world(None, None)).expect("general");
        assert_eq!(validate(&general, &world(None, None)), Ok(()));
        assert_eq!(
            validate(&general, &world(Some("p-a"), None)),
            Err(Mismatch::ProjectSwitched)
        );
    }

    #[test]
    fn draft_turns_distinguish_closed_and_replaced_drafts() {
        let bound = capture("s", &world(Some("p-a"), Some(draft(3)))).expect("draft");
        assert_eq!(
            validate(&bound, &world(Some("p-a"), Some(draft(3)))),
            Ok(())
        );
        assert_eq!(
            validate(&bound, &world(Some("p-a"), Some(draft(4)))),
            Err(Mismatch::DraftReplaced)
        );
        assert_eq!(
            validate(&bound, &world(Some("p-a"), None)),
            Err(Mismatch::DraftClosed)
        );
    }

    #[test]
    fn a_chat_stored_in_another_project_is_refused_not_adopted() {
        // Project A's chat while B is active.
        let mut in_b = world(Some("p-b"), None);
        in_b.session = SessionState::Exists {
            project_id: Some("p-a".to_owned()),
        };
        assert_eq!(capture("s", &in_b), Err(Mismatch::SessionOtherProject));
        // A General chat while a project is active, and the reverse.
        in_b.session = SessionState::Exists { project_id: None };
        assert_eq!(capture("s", &in_b), Err(Mismatch::SessionOtherProject));
        let mut general = world(None, None);
        general.session = SessionState::Exists {
            project_id: Some("p-a".to_owned()),
        };
        assert_eq!(capture("s", &general), Err(Mismatch::SessionOtherProject));
        // A bound target also checks the stored project, not just existence.
        let bound = capture("s", &world(Some("p-a"), None)).expect("a");
        let mut moved = world(Some("p-a"), None);
        moved.session = SessionState::Exists {
            project_id: Some("p-b".to_owned()),
        };
        assert_eq!(validate(&bound, &moved), Err(Mismatch::SessionOtherProject));
    }

    #[test]
    fn missing_sessions_and_failed_lookups_are_distinct_and_fatal() {
        let mut missing = world(Some("p-a"), None);
        missing.session = SessionState::Missing;
        assert_eq!(capture("s", &missing), Err(Mismatch::SessionDeleted));
        let mut failed = world(None, None);
        failed.lookup_failed = true;
        assert_eq!(capture("s", &failed), Err(Mismatch::LookupFailed));
        assert_eq!(capture("", &failed), Err(Mismatch::LookupFailed));
        let bound = capture("s", &world(None, None)).expect("general");
        assert_eq!(validate(&bound, &failed), Err(Mismatch::LookupFailed));
    }

    #[test]
    fn a_general_chat_is_valid_only_while_general_is_active() {
        let general = capture("s", &world(None, None)).expect("general chat");
        assert_eq!(general.kind(), TargetKind::General);
        assert_eq!(validate(&general, &world(None, None)), Ok(()));
    }

    #[test]
    fn a_session_less_target_does_not_require_an_existing_session() {
        let mut fresh = world(None, None);
        fresh.session = SessionState::New;
        let target = capture("", &fresh).expect("fresh");
        assert_eq!(validate(&target, &fresh), Ok(()));
    }
}
