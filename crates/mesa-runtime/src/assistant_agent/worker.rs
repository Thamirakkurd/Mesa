//! The agent session task and its host adapter (Mesa 17).
//!
//! One task owns one [`Agent`] for the life of a session. It takes goals one at a
//! time, runs each as a turn, and reports to the actor through a sink. A session
//! outlives the command surface that started it: the surface can close, and the
//! next surface continues the same memory. The session ends on Stop, after an
//! idle wait with no follow-up, or at its total limit.

use std::sync::Arc;
use std::time::Duration;

use mesa_core::assistant_agent::{IDLE_LIMIT_MS, SESSION_LIMIT_MS};
use mesa_core::now_ms;
use tokio::sync::mpsc::UnboundedReceiver;
use tokio::sync::oneshot;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

use super::exec::Agent;
use super::{AgentHost, AgentModel, ConsentAsk, Fut, Opened, TurnEnd};

/// How long the person has to answer a consent question.
const CONSENT_WAIT: Duration = Duration::from_secs(90);
/// How long one app launch may take to come back with a verdict.
const OPEN_WAIT: Duration = Duration::from_secs(25);
/// How long a delegated coding task may run.
const DELEGATE_WAIT: Duration = Duration::from_secs(20 * 60);

/// What the session tells the actor. Each carries its own way to answer back.
pub enum AgentEvent {
    Status(String),
    Say(String),
    NeedScreen,
    Consent {
        ask: ConsentAsk,
        reply: oneshot::Sender<bool>,
    },
    Open {
        name: String,
        reply: oneshot::Sender<Result<Opened, String>>,
    },
    Delegate {
        task: String,
        reply: oneshot::Sender<Result<String, String>>,
    },
    TurnDone(TurnEnd),
    Ended(String),
}

/// Where a session's events go.
pub type Sink = Arc<dyn Fn(AgentEvent) + Send + Sync>;

/// What the actor tells the session between turns.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AgentCmd {
    Goal(String),
    Resume,
}

/// The [`AgentHost`] that reports through a sink and waits for the actor's answer.
pub struct SinkHost {
    sink: Sink,
}

impl SinkHost {
    pub fn new(sink: Sink) -> Self {
        Self { sink }
    }
}

impl AgentHost for SinkHost {
    fn status(&self, line: &str) {
        (self.sink)(AgentEvent::Status(line.to_owned()));
    }

    fn say(&self, text: &str) {
        (self.sink)(AgentEvent::Say(text.to_owned()));
    }

    fn need_screen(&self) {
        (self.sink)(AgentEvent::NeedScreen);
    }

    fn now_ms(&self) -> u64 {
        now_ms()
    }

    fn open<'a>(&'a self, name: &'a str) -> Fut<'a, Result<Opened, String>> {
        Box::pin(async move {
            let (reply, answer) = oneshot::channel();
            (self.sink)(AgentEvent::Open {
                name: name.to_owned(),
                reply,
            });
            match tokio::time::timeout(OPEN_WAIT, answer).await {
                Ok(Ok(result)) => result,
                _ => Err(
                    "I did not get an answer to the open request, so I stopped there.".to_owned(),
                ),
            }
        })
    }

    fn consent<'a>(&'a self, ask: &'a ConsentAsk) -> Fut<'a, bool> {
        Box::pin(async move {
            let (reply, answer) = oneshot::channel();
            (self.sink)(AgentEvent::Consent {
                ask: ask.clone(),
                reply,
            });
            matches!(
                tokio::time::timeout(CONSENT_WAIT, answer).await,
                Ok(Ok(true))
            )
        })
    }

    fn delegate<'a>(
        &'a self,
        task: &'a str,
        cancel: &'a CancellationToken,
    ) -> Fut<'a, Result<String, String>> {
        Box::pin(async move {
            let (reply, answer) = oneshot::channel();
            (self.sink)(AgentEvent::Delegate {
                task: task.to_owned(),
                reply,
            });
            tokio::select! {
                biased;
                () = cancel.cancelled() => Err("Stopped.".to_owned()),
                result = tokio::time::timeout(DELEGATE_WAIT, answer) => match result {
                    Ok(Ok(result)) => result,
                    _ => Err("The project work did not report back.".to_owned()),
                },
            }
        })
    }
}

/// Run one session until Stop, an idle wait or its total limit. Exactly one
/// [`AgentEvent::Ended`] is sent.
pub async fn run_session(
    mut agent: Agent,
    model: Arc<dyn AgentModel>,
    mut commands: UnboundedReceiver<AgentCmd>,
    cancel: CancellationToken,
    sink: Sink,
) {
    let started = Instant::now();
    let idle = Duration::from_millis(IDLE_LIMIT_MS);
    let total = Duration::from_millis(SESSION_LIMIT_MS);
    let reason = loop {
        if started.elapsed() >= total {
            break "That was a long session, so I ended it. Ask again any time.";
        }
        let command = tokio::select! {
            biased;
            () = cancel.cancelled() => break "Stopped.",
            command = commands.recv() => command,
            () = tokio::time::sleep(idle) => break "",
        };
        match command {
            None => break "",
            Some(AgentCmd::Resume) => agent.resume(),
            Some(AgentCmd::Goal(text)) => {
                let end = agent.run_turn(model.as_ref(), &text, &cancel).await;
                if cancel.is_cancelled() {
                    break "Stopped.";
                }
                sink(AgentEvent::TurnDone(end));
            }
        }
    };
    sink(AgentEvent::Ended(reason.to_owned()));
}
