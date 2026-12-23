//! How a project was before a turn, so that the turn can be undone.

use std::path::PathBuf;
use std::time::Duration;

use tokio::sync::watch;

/// Longest wait of those who hold up everything else.
const SOON: Duration = Duration::from_secs(20);

/// The state of a project before a turn changes its files.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingCheckpoint {
    pub project_id: String,
    pub project_dir: PathBuf,
    pub pre_ref: String,
}

/// A state that is being taken while the model already reads the question. Whatever
/// changes files waits for it.
#[derive(Debug, Clone)]
pub struct BeforeTurn(watch::Receiver<Option<Option<PendingCheckpoint>>>);

impl BeforeTurn {
    /// Let `work` take the state on a thread of its own.
    pub fn take(work: impl FnOnce() -> Option<PendingCheckpoint> + Send + 'static) -> Self {
        let (tell, taken) = watch::channel(None);
        tokio::task::spawn_blocking(move || {
            let _ = tell.send(Some(work()));
        });
        Self(taken)
    }

    /// Wait until it is taken. `None`: git could not do it.
    pub async fn taken(&self) -> Option<PendingCheckpoint> {
        let mut taken = self.0.clone();
        let found = taken.wait_for(Option::is_some).await.ok()?;
        found.clone().flatten()
    }

    /// Like [`Self::taken`], but give up when git seems to be stuck.
    pub async fn taken_soon(&self) -> Option<PendingCheckpoint> {
        tokio::time::timeout(SOON, self.taken())
            .await
            .ok()
            .flatten()
    }
}

impl PartialEq for BeforeTurn {
    fn eq(&self, other: &Self) -> bool {
        self.0.same_channel(&other.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn everybody_who_waits_gets_the_state() {
        let state = PendingCheckpoint {
            project_id: "p1".to_owned(),
            project_dir: PathBuf::from("/tmp/p1"),
            pre_ref: "abc".to_owned(),
        };
        let taken = state.clone();
        let before = BeforeTurn::take(move || Some(taken));
        assert_eq!(before.taken().await, Some(state.clone()));
        assert_eq!(before.clone().taken().await, Some(state));
        assert_eq!(BeforeTurn::take(|| None).taken().await, None);
        let broken = BeforeTurn::take(|| panic!("git is gone"));
        assert_eq!(broken.taken().await, None);
    }
}
