//! Getting ahead of the user, for models that run on the phone.
//!
//! Reading the screen takes such a model longer than answering, and the user needs a
//! second or two to speak. So the screen is read before there is a task, and as soon as
//! the user pauses, the reply to what was said so far is worked out too. If the words
//! turn out to be the whole task, the first steps are ready the moment they stop.
//!
//! The user can still change their mind. Keep the reply speculative until a complete
//! command arrives, including when all it would do is open an app.

use mesa_core::assistant::compact::{self, CompactScreen};
use mesa_proto::AssistantMode;

use super::{PlannerDevice, PlannerHistoryTurn, PlannerModel, PlannerPrompt, PlannerState};

/// What an idle assistant has at hand.
pub struct Idle<'a> {
    pub mode: AssistantMode,
    pub device: &'a dyn PlannerDevice,
    pub model: &'a dyn PlannerModel,
    /// Used until the device knows the real size.
    pub size: (i32, i32),
}

/// A reply that was worked out before the user had finished.
#[derive(Debug, Clone, PartialEq, Eq)]
struct EarlyReply {
    /// The screen it is about, exactly as the model saw it.
    screen: String,
    words: String,
    text: String,
}

/// What was prepared so far.
#[derive(Debug, Clone, Default)]
pub(super) struct Ahead {
    /// The screen the model has already read.
    read: String,
    reply: Option<EarlyReply>,
}

impl Ahead {
    /// The prepared reply, if it answers exactly this prompt.
    pub(super) fn take_reply(&mut self, prompt: &str) -> Option<String> {
        let reply = self.reply.take()?;
        let task = prompt.strip_prefix(&reply.screen)?;
        (spoken_words(task) == reply.words).then_some(reply.text)
    }
}

/// Speech recognition revises capitals and punctuation at the end. The words count.
fn spoken_words(text: &str) -> String {
    text.split(|c: char| !c.is_alphanumeric() && c != '\'')
        .filter(|word| !word.is_empty())
        .map(str::to_lowercase)
        .collect::<Vec<_>>()
        .join(" ")
}

impl PlannerState {
    async fn screen_now(&self, idle: &Idle<'_>) -> Option<CompactScreen> {
        if !self.on_phone() {
            return None;
        }
        let (activity, elements) = idle.device.read_activity_and_elements().await;
        if elements.is_empty() && activity != super::OWN_SHEET {
            return None;
        }
        let (width, height) = idle.device.screen_size().unwrap_or(idle.size);
        Some(compact::compact_screen(&activity, &elements, width, height).after(&self.last_app))
    }

    /// Let the model read the current screen. An unchanged screen costs nothing.
    pub async fn read_ahead(&mut self, idle: &Idle<'_>) {
        if self.native_gui() {
            const NATIVE_PREFIX: &str = "Please generate the next move according to the UI screenshot, instruction and previous actions.";
            if self.ahead.read == NATIVE_PREFIX {
                return;
            }
            idle.model
                .read_ahead(PlannerPrompt {
                    system: mesa_core::assistant::gui_owl::SYSTEM_PROMPT.to_owned(),
                    history: Vec::new(),
                    user: NATIVE_PREFIX.to_owned(),
                    grammar: None,
                    careful: true,
                })
                .await;
            self.ahead.read = NATIVE_PREFIX.to_owned();
            return;
        }
        let screen = match self.screen_now(idle).await {
            Some(screen) => screen,
            // The long part that never changes can be read without knowing the screen.
            None if self.on_phone() && self.ahead.read.is_empty() => {
                compact::compact_screen(super::OWN_SHEET, &[], idle.size.0, idle.size.1)
                    .after(&self.last_app)
            }
            None => return,
        };
        let user = compact::screen_prefix(&screen, "");
        if user == self.ahead.read {
            return;
        }
        idle.model
            .read_ahead(PlannerPrompt {
                user: user.clone(),
                grammar: None,
                ..on_phone_prompt(idle.mode != AssistantMode::Guide, &screen, "", "", "")
            })
            .await;
        self.ahead.read = user;
    }

    /// Work out the reply to what the user has said so far.
    pub async fn think_ahead(&mut self, idle: &Idle<'_>, words: &str) {
        self.ahead.reply = None;
        if self.native_gui() {
            return;
        }
        let Some(screen) = self.screen_now(idle).await else {
            return;
        };
        let can_act = idle.mode != AssistantMode::Guide;
        let meant = self.spelled_out(words);
        let words = meant.as_deref().unwrap_or(words);
        let earlier = self.earlier_for(words);
        let prefix = compact::screen_prefix(&screen, &earlier);
        let prompt = on_phone_prompt(can_act, &screen, &earlier, words, "");
        // The question as the model sees it, so that the real one can be compared.
        let words = spoken_words(prompt.user.strip_prefix(&prefix).unwrap_or(words));
        let mut text = String::new();
        let mut write = |piece: &str| text.push_str(piece);
        let written = idle
            .model
            .stream_structured(prompt, None, &mut write)
            .await
            .is_ok();
        if written && !text.trim().is_empty() {
            self.ahead.reply = Some(EarlyReply {
                screen: prefix,
                words,
                text,
            });
        }
    }
}

/// One question to an on-phone model. Every caller must build it here: a single
/// different character makes the engine read everything again.
pub(super) fn on_phone_prompt(
    can_act: bool,
    screen: &CompactScreen,
    earlier: &str,
    task: &str,
    progress: &str,
) -> PlannerPrompt {
    PlannerPrompt {
        system: compact::system_prompt(can_act).to_owned(),
        history: compact::examples(can_act)
            .iter()
            .flat_map(|example| {
                let turn = |is_user, text: &str| PlannerHistoryTurn {
                    is_user,
                    text: text.to_owned(),
                };
                [turn(true, example.user), turn(false, example.reply)]
            })
            .collect(),
        user: compact::user_prompt(screen, earlier, task, progress),
        grammar: Some(compact::plan_grammar(screen, can_act, task, progress)),
        careful: false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn prepared() -> Ahead {
        Ahead {
            read: String::new(),
            reply: Some(EarlyReply {
                screen: "Screen: shop\nTask:".to_owned(),
                words: "open the cart".to_owned(),
                text: "tap 3".to_owned(),
            }),
        }
    }

    #[test]
    fn a_prepared_reply_fits_only_the_same_words_on_the_same_screen() {
        let same = "Screen: shop\nTask: Open the cart.";
        assert_eq!(prepared().take_reply(same).as_deref(), Some("tap 3"));
        for other in [
            "Screen: shop\nTask: Open the cart and pay.",
            "Screen: shop\nTask: Open the",
            "Screen: bank\nTask: Open the cart.",
        ] {
            assert_eq!(prepared().take_reply(other), None, "{other}");
        }
        let mut once = prepared();
        once.take_reply(same);
        assert_eq!(once.take_reply(same), None, "it is used once");
    }
}
