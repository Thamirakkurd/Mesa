//! What a model can say to the desk.

use serde::Deserialize;
use serde_json::{json, Value};
use tokio::sync::{mpsc, oneshot};

use super::desk::{NewTask, NewTrigger, Place};

const SET_TRIGGER: &str = "set_trigger";
const START_TASK: &str = "start_task";
const LIST_TASKS: &str = "list_tasks";
const STOP_TASK: &str = "stop_task";

/// One of the tools: name, description and schema.
pub struct Tool {
    pub name: &'static str,
    pub description: &'static str,
    pub parameters: Value,
}

pub fn is_tool(name: &str) -> bool {
    [SET_TRIGGER, START_TASK, LIST_TASKS, STOP_TASK].contains(&name)
}

/// Every word of it is sent with every question, so there are few.
pub fn tools() -> [Tool; 4] {
    let text = |about: &str| json!({ "type": "string", "description": about });
    let number = |about: &str| json!({ "type": "integer", "minimum": 1, "description": about });
    let object = |properties: Value, required: &[&str]| {
        json!({
            "type": "object",
            "properties": properties,
            "required": required,
            "additionalProperties": false,
        })
    };
    [
        Tool {
            name: SET_TRIGGER,
            description: "Wake yourself up later in this chat, even when Mesa is closed: after some minutes, at a time, again and again, or when a check succeeds. It is your decision; use it when it helps the user more than an answer now. Every time you wake up costs tokens, a check costs none.",
            parameters: object(
                json!({
                    "name": text("A few words for the user, such as \"Look at the checks\"."),
                    "what": text("What you do when you wake up. You see this chat then, too."),
                    "in_minutes": number("Once, after so many minutes."),
                    "at": text("The user's clock: \"08:00\" or \"2026-12-31 08:00\"."),
                    "every_minutes": number("Again and again. 1440 is every day."),
                    "check": text("A shell command that Mesa runs in the project by itself, every 2 minutes or as every_minutes says. You wake up once it ends with exit code 0, and see what it printed."),
                    "until": text("With check: what it waits for, for the user, such as \"when GitHub is done\"."),
                    "lasts_days": number("When it ends by itself. 7 days, or 1 with a check. Longer only if the user wants it."),
                }),
                &["name", "what"],
            ),
        },
        Tool {
            name: START_TASK,
            description: "Give work to a second you that works in a chat of its own while this one goes on. It has the same project and tools, but does not see this chat. It is your decision; use it for work that takes long and does not touch the files that you change. It costs tokens like you do.",
            parameters: object(
                json!({
                    "name": text("A few words for the user, such as \"Translate the texts\"."),
                    "what": text("The whole work, with all that it has to know."),
                    "wake_me": {
                        "type": "boolean",
                        "description": "Wakes you up here when it is done, with its answer. Otherwise the user sees that it is done, and list_tasks shows you its answer.",
                    },
                }),
                &["name", "what"],
            ),
        },
        Tool {
            name: LIST_TASKS,
            description: "Your triggers and tasks of this chat, with what tasks have answered.",
            parameters: object(json!({}), &[]),
        },
        Tool {
            name: STOP_TASK,
            description: "Stop a trigger or a task.",
            parameters: object(json!({ "id": text("As in list_tasks.") }), &["id"]),
        },
    ]
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeskCall {
    SetTrigger(NewTrigger),
    StartTask(NewTask),
    List,
    Stop(String),
}

#[derive(Deserialize)]
struct StopArguments {
    id: String,
}

impl DeskCall {
    pub fn read(name: &str, arguments: &Value) -> Result<Self, String> {
        // Models write `null` where they mean nothing.
        let mut arguments = arguments.clone();
        if let Some(all) = arguments.as_object_mut() {
            all.retain(|_, value| !value.is_null());
        }
        let wrong = |err: serde_json::Error| err.to_string();
        Ok(match name {
            SET_TRIGGER => Self::SetTrigger(serde_json::from_value(arguments).map_err(wrong)?),
            START_TASK => Self::StartTask(serde_json::from_value(arguments).map_err(wrong)?),
            LIST_TASKS => Self::List,
            STOP_TASK => {
                let stop: StopArguments = serde_json::from_value(arguments).map_err(wrong)?;
                Self::Stop(stop.id)
            }
            _ => return Err(format!("unknown tool '{name}'")),
        })
    }
}

/// A question to the session, which looks after the desk.
#[derive(Debug)]
pub struct DeskAsk {
    pub place: Place,
    pub call: DeskCall,
    pub reply: oneshot::Sender<Result<String, String>>,
}

/// Where such questions go.
#[derive(Debug, Clone)]
pub struct DeskPort(mpsc::UnboundedSender<DeskAsk>);

impl DeskPort {
    pub fn new() -> (Self, mpsc::UnboundedReceiver<DeskAsk>) {
        let (tx, rx) = mpsc::unbounded_channel();
        (Self(tx), rx)
    }

    pub fn link(&self, place: Place) -> DeskLink {
        DeskLink {
            port: self.clone(),
            place,
        }
    }
}

/// The desk, seen from one answer.
#[derive(Debug, Clone)]
pub struct DeskLink {
    port: DeskPort,
    place: Place,
}

impl PartialEq for DeskLink {
    fn eq(&self, other: &Self) -> bool {
        self.place == other.place
    }
}

impl DeskLink {
    pub fn is_in_a_chat(&self) -> bool {
        !self.place.session_id.is_empty()
    }

    pub async fn call(&self, name: &str, arguments: &Value) -> Result<String, String> {
        let call = DeskCall::read(name, arguments)?;
        let (reply, answer) = oneshot::channel();
        let ask = DeskAsk {
            place: self.place.clone(),
            call,
            reply,
        };
        let gone = || "Mesa is closing".to_owned();
        self.port.0.send(ask).map_err(|_| gone())?;
        answer.await.map_err(|_| gone())?
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn calls_are_read_and_mistakes_explained() {
        let call = DeskCall::read(
            "set_trigger",
            &json!({ "name": "Look", "what": "at it", "in_minutes": 5, "check": null }),
        );
        let Ok(DeskCall::SetTrigger(new)) = call else {
            panic!("{call:?}");
        };
        assert_eq!((new.in_minutes, new.check), (Some(5), None));
        let wrong = DeskCall::read("set_trigger", &json!({ "name": "Look", "when": "soon" }));
        assert!(wrong.expect_err("refused").contains("when"));
        assert!(DeskCall::read("stop_task", &json!({})).is_err());
        assert!(tools().iter().all(|tool| is_tool(tool.name)));
        assert!(!is_tool("run_command"));
    }
}
