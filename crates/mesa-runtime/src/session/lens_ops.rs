//! What the user wants to have done with the words on the screen: translate them, mark
//! some, or ask about them.
//!
//! The work itself is in [`crate::assistant::lens`]. Here is decided which model does it,
//! whether the texts may go there, and what a sentence means while words are marked.

use std::sync::Arc;
use std::time::Duration;

use mesa_core::assistant::compact;
use mesa_core::assistant::lens::{self, Language, Wish, LANGUAGES};
use mesa_core::now_ms;
use mesa_proto::{assistant_vendor_for, HarnessId, HarnessState};
use tokio::sync::oneshot;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

use crate::assistant::lens::{shorten, translate, wait_for_yes, About, Job, Link, News, Question};
use crate::assistant::model::{
    default_harness_model, harness_for_provider, CliPlannerModel, ProviderPlannerModel,
};
use crate::assistant::planner::{PlannerHistoryTurn, PlannerModel};
use crate::assistant::AssistantWorkerEvent;
use crate::provider::{catalog_models, is_local_provider};
use crate::session::assistant_ops::AssistantLifecycleState;

/// How long a question can go on with the words of the one before it.
const GOES_ON: Duration = Duration::from_secs(180);
/// Requests to a service that run at the same time. A CLI answers one after the other.
const AT_ONCE: usize = 4;
/// Time to read the card that asks whether texts may go to a service.
const YES_LIMIT: Duration = Duration::from_secs(60);
/// Languages offered at once.
const OFFERED: usize = 12;
const SUMMARISE: &str = "Summarise this: what it is about and what matters, in two or three \
                         sentences or at most five short points.";

/// What is being done with the words on the screen.
#[derive(Default)]
pub struct Words {
    /// Ends the translation that lies on the page.
    translation: Option<CancellationToken>,
    /// What the user has marked.
    marked: String,
    /// An answer to translate, once the user has chosen a language.
    turning: Option<String>,
    /// The words that were asked about last.
    talk: Option<Talk>,
}

impl Words {
    fn end_translation(&mut self) -> bool {
        let translation = self.translation.take();
        translation.inspect(CancellationToken::cancel).is_some()
    }
}

/// A conversation about some words. It keeps its model, since a CLI takes long to start.
struct Talk {
    words: String,
    turns: Vec<PlannerHistoryTurn>,
    with: Choice,
    model: Arc<dyn PlannerModel>,
    at: Instant,
}

/// The model that works on the words.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Choice {
    provider: String,
    model: String,
}

impl Choice {
    fn new(provider: &str, model: &str) -> Self {
        Self {
            provider: provider.to_owned(),
            model: model.to_owned(),
        }
    }

    fn is_api(&self) -> bool {
        !is_local_provider(&self.provider) && harness_for_provider(&self.provider).is_none()
    }
}

/// The small and fast model of a service, which is enough for short texts. `None`: nobody
/// knows one, so the user's own choice for this service is taken.
fn quick_model(provider: &str, offered: &[String]) -> Option<String> {
    let names: &[&str] = match provider {
        "gemini" => &["flash-lite", "flash"],
        "openai" => &["luna", "nano", "mini"],
        "anthropic" => &["haiku"],
        "deepseek" => &["flash"],
        _ => return None,
    };
    let plain = |id: &&String| {
        !["image", "audio", "live", "tts", "embed", "preview", "exp"]
            .iter()
            .any(|kind| id.contains(kind))
    };
    names.iter().find_map(|name| {
        // The newest has the highest number.
        let found = offered.iter().filter(plain).filter(|id| id.contains(name));
        found.max().cloned()
    })
}

/// Small models know these languages less well than the large ones.
fn is_rare(language: &Language) -> bool {
    matches!(language.id, "ckb" | "kmr" | "kmr-Arab")
}

impl super::Session {
    /// The user holds the power button, or presses the assistant's button on a headset.
    pub(super) async fn open_assistant(&mut self) {
        if !self.assistant.is_running() {
            self.assistant.status.error.clear();
        }
        let planner = self.assistant.settings.backend == mesa_proto::AssistantBackendKind::Planner;
        if !planner {
            if !self.assistant.is_running() {
                let settings = &self.assistant.settings;
                let (mode, backend) = (settings.mode, settings.backend);
                self.start_assistant(mode, backend, String::new()).await;
            }
        } else if !self.assistant.voice_continuous && !self.assistant.is_recording() {
            self.start_planner_voice().await;
        }
        if !self.assistant.is_running() {
            // There is nothing to show it on, and only Mesa's own page can put it right.
            let reason = self.assistant.status.error.clone();
            self.lens_host("assistant_page", &reason);
        }
    }

    fn lens_host(&self, kind: &str, payload: &str) {
        let _ = self.shared.transport.host_request(kind, payload);
    }

    /// A button of the floating assistant that is about the words on the screen.
    pub(super) async fn on_lens_action(&mut self, action: &str) {
        let (name, rest) = action.split_once('\t').unwrap_or((action, ""));
        match name {
            // The languages the phone is set to, for the choice.
            "phone" => {
                self.assistant.phone_languages =
                    rest.split(',').filter_map(Language::of_phone).collect();
            }
            _ if !self.assistant.is_running() => {}
            "translate" => self.grant(Wish::Translate(None), false).await,
            "to" => {
                if let Some(language) = Language::by_id(rest) {
                    self.grant(Wish::Translate(Some(language)), false).await;
                }
            }
            "languages" => self.offer_languages(),
            "select" => self.grant(Wish::Select, false).await,
            "summarise" => self.grant(Wish::Summarise, false).await,
            "original" => self.grant(Wish::Original, false).await,
            "marked" => rest.clone_into(&mut self.assistant.words.marked),
            "speak" => {
                let run_id = self.assistant.active_run_id();
                self.read_aloud(run_id, rest.to_owned());
            }
            "turn" => {
                self.assistant.words.turning = Some(rest.to_owned());
                self.grant(Wish::Translate(None), false).await;
            }
            "ask" => {
                if !rest.trim().is_empty() {
                    let question = rest.trim();
                    self.ask_about_words(question, question).await;
                }
            }
            _ => log::debug!("unknown action for the words on the screen: {name}"),
        }
    }

    /// Whether `text` was about the words on the screen, and is being done.
    pub(super) async fn is_about_words(&mut self, text: &str) -> bool {
        if text.starts_with('/') {
            return false;
        }
        if let Some(wish) = lens::wish(text) {
            self.emit_assistant_transcript("user", text.to_owned(), true)
                .await;
            self.grant(wish, true).await;
            if self.assistant.state == AssistantLifecycleState::Transcribing {
                self.words_done(String::new());
            }
            return true;
        }
        let words = &self.assistant.words;
        let marked = !words.marked.is_empty();
        let goes_on = words
            .talk
            .as_ref()
            .is_some_and(|talk| talk.at.elapsed() < GOES_ON);
        let about =
            !compact::is_command(text) && (marked || (goes_on && compact::is_question(text)));
        if about {
            self.ask_about_words(text, text).await;
        } else {
            // What covers the page to mark words would stand in the way of a task.
            self.end_marking();
        }
        about
    }

    fn end_marking(&mut self) {
        self.assistant.words.marked.clear();
        self.lens_host("lens_select", "");
    }

    /// `said`: the user has said it, and the conversation shows it already.
    async fn grant(&mut self, wish: Wish, said: bool) {
        match wish {
            Wish::Translate(wanted) => {
                let last = Language::by_id(&self.assistant.settings.words_language);
                let Some(to) = wanted.or(last) else {
                    self.offer_languages();
                    return;
                };
                self.remember_language(to).await;
                let turning = self.assistant.words.turning.take();
                if turning.is_none() && self.assistant.words.marked.is_empty() {
                    self.begin_job(Job::Translate(to)).await;
                } else {
                    let question = format!("Translate this into {}.", to.name);
                    let shown = if said {
                        String::new()
                    } else {
                        format!("Translate to {}", to.own)
                    };
                    let Some(words) = turning else {
                        return self.ask_about_words(&question, &shown).await;
                    };
                    self.emit_assistant_transcript("user", shown, true).await;
                    let about = About::Words(words);
                    self.begin_job(Job::Ask { question, about }).await;
                }
            }
            Wish::Original => {
                self.assistant.words.end_translation();
                self.lens_host("lens_hide", "");
            }
            Wish::Summarise => {
                if !said {
                    self.emit_assistant_transcript("user", "Summarise".to_owned(), true)
                        .await;
                }
                let question = SUMMARISE.to_owned();
                let marked = self.assistant.words.marked.clone();
                let about = if marked.is_empty() {
                    About::Screen
                } else {
                    About::Words(marked)
                };
                self.assistant.words.talk = None;
                self.begin_job(Job::Ask { question, about }).await;
            }
            Wish::Select => {
                self.assistant.words.marked.clear();
                if let Some(link) = self.lens_link() {
                    tokio::spawn(link.select());
                }
            }
        }
    }

    /// Ask about what is marked, or go on with the words of the last question.
    /// The conversation shows `shown`, if it does not have it yet.
    async fn ask_about_words(&mut self, question: &str, shown: &str) {
        self.emit_assistant_transcript("user", shown.to_owned(), true)
            .await;
        let words = &self.assistant.words;
        let about = if !words.marked.is_empty() {
            About::Words(words.marked.clone())
        } else {
            let talk = words.talk.as_ref().filter(|talk| !talk.words.is_empty());
            talk.map_or(About::Screen, |talk| About::Words(talk.words.clone()))
        };
        let question = question.to_owned();
        self.begin_job(Job::Ask { question, about }).await;
    }

    async fn remember_language(&mut self, to: &Language) {
        if self.assistant.settings.words_language != to.id {
            let before = self.assistant.settings.clone();
            to.id
                .clone_into(&mut self.assistant.settings.words_language);
            self.keep_assistant_settings(before).await;
        }
    }

    /// Show the languages as buttons: the last one, those of the phone, then the others.
    fn offer_languages(&self) {
        let last = Language::by_id(&self.assistant.settings.words_language);
        let first = last
            .into_iter()
            .chain(self.assistant.phone_languages.iter().copied());
        let mut offered: Vec<&Language> = Vec::new();
        for language in first.chain(LANGUAGES.iter()) {
            if offered.len() < OFFERED && !offered.contains(&language) {
                offered.push(language);
            }
        }
        let lines: Vec<String> = offered
            .iter()
            .map(|language| format!("{}\tlens\tto\t{}", language.own, language.id))
            .collect();
        self.lens_host("assistant_chips", &lines.join("\n"));
    }

    fn lens_link(&self) -> Option<Link> {
        let run = self.assistant.active_run.as_ref()?;
        Some(Link {
            run_id: run.run_id,
            pilot: self.shared.pilot(),
            events: self.assistant_worker_tx.clone(),
            stop: run.cancel.child_token(),
        })
    }

    async fn begin_job(&mut self, job: Job) {
        // A conversation goes on with the model that knows it.
        let known = match &job {
            Job::Ask { about, .. } => self.known_talk(about),
            Job::Translate(_) => None,
        };
        let choice = match known {
            Some(choice) => choice,
            None => match self.words_choice(&job).await {
                Ok(choice) => choice,
                Err(error) => return self.words_done(error),
            },
        };
        let vendor = assistant_vendor_for(&choice.provider).to_owned();
        if !self
            .assistant
            .settings
            .disclosed_providers
            .contains(&vendor)
        {
            return self
                .ask_whether_texts_may_go(vendor, &choice.provider, job)
                .await;
        }
        let Some(mut link) = self.lens_link() else {
            return;
        };
        match job {
            Job::Translate(to) => {
                let model = match self.words_model(&choice, link.stop.clone()).await {
                    Ok(model) => model,
                    Err(error) => return self.words_done(error),
                };
                self.assistant.words.end_translation();
                self.assistant.words.translation = Some(link.stop.clone());
                log::info!(
                    "assistant: translating with {}/{}",
                    choice.provider,
                    choice.model
                );
                let at_once = if choice.is_api() { AT_ONCE } else { 1 };
                tokio::spawn(translate(link, model, to, at_once));
            }
            Job::Ask { question, about } => {
                let run = self.assistant.active_run.as_mut();
                let Some(stop) = run.map(|run| {
                    run.playback.replace(&run.cancel);
                    run.playback.epoch.clone()
                }) else {
                    return;
                };
                link.stop = stop;
                let same = self.known_talk(&about).is_some();
                let talk = self.assistant.words.talk.take().filter(|_| same);
                let (model, earlier) = match talk {
                    Some(talk) => (talk.model, talk.turns),
                    None => match self.words_model(&choice, CancellationToken::new()).await {
                        Ok(model) => (model, Vec::new()),
                        Err(error) => return self.words_done(error),
                    },
                };
                let words = match &about {
                    About::Words(words) => words.clone(),
                    About::Screen => String::new(),
                };
                self.assistant.words.talk = Some(Talk {
                    words,
                    turns: earlier.clone(),
                    with: choice,
                    model: Arc::clone(&model),
                    at: Instant::now(),
                });
                self.assistant.transition(
                    AssistantLifecycleState::Thinking,
                    Some(String::new()),
                    None,
                );
                self.emit_assistant_status().await;
                let work = Question {
                    link,
                    model,
                    question,
                    about,
                    earlier,
                };
                tokio::spawn(work.answer());
            }
        }
    }

    /// The model of the conversation about these very words, if there is one.
    fn known_talk(&self, about: &About) -> Option<Choice> {
        let talk = self.assistant.words.talk.as_ref()?;
        let same = matches!(about, About::Words(words) if *words == talk.words);
        same.then(|| talk.with.clone())
    }

    /// The first time that texts go to a service, the user is asked.
    async fn ask_whether_texts_may_go(&mut self, vendor: String, provider: &str, job: Job) {
        let Some(link) = self.lens_link() else {
            return;
        };
        let name = match harness_for_provider(provider) {
            Some(HarnessId::Agy) => "Antigravity CLI".to_owned(),
            Some(HarnessId::Claude) => "Claude CLI".to_owned(),
            Some(HarnessId::Deepseek) => "DeepSeek CLI".to_owned(),
            None => self.display_name(provider).await,
        };
        let (reply, answer) = oneshot::channel();
        let run_id = link.run_id;
        let card = AssistantWorkerEvent::ConfirmRequested {
            run_id,
            confirm_id: format!("words-{run_id}-{}", now_ms()),
            summary: format!("Send words from your screen to {name}"),
            reason: "Only when you translate or ask. Mesa will not ask again".to_owned(),
            countdown_s: YES_LIMIT.as_secs(),
            reply,
        };
        self.queue(card);
        tokio::spawn(async move {
            if wait_for_yes(answer, YES_LIMIT).await {
                let news = News::Allowed { vendor, job };
                let _ = link
                    .events
                    .send(AssistantWorkerEvent::Lens { run_id, news })
                    .await;
            }
        });
    }

    /// Which model translates and answers. A service comes before a CLI, which needs
    /// seconds to start. On-phone models are left out: they know too few languages.
    async fn words_choice(&self, job: &Job) -> Result<Choice, String> {
        let settings = &self.assistant.settings;
        if !settings.words_provider.is_empty() && !is_local_provider(&settings.words_provider) {
            let provider = &settings.words_provider;
            let model = if settings.words_model.is_empty() {
                self.default_model_for(provider).await?
            } else {
                settings.words_model.clone()
            };
            return Ok(Choice::new(provider, &model));
        }
        let own = self.resolve_assistant_model().await.ok();
        let own = own.map(|(provider, model)| Choice::new(&provider, &model));
        if let Some(own) = own.as_ref().filter(|own| own.is_api()) {
            return Ok(own.clone());
        }
        let apis = self.words_apis(job).await;
        let allowed = |choice: &&Choice| {
            let vendor = assistant_vendor_for(&choice.provider);
            settings
                .disclosed_providers
                .iter()
                .any(|seen| seen == vendor)
        };
        if let Some(api) = apis.iter().find(allowed) {
            return Ok(api.clone());
        }
        if let Some(own) = own.filter(|own| harness_for_provider(&own.provider).is_some()) {
            return Ok(own);
        }
        if let Some(api) = apis.into_iter().next() {
            return Ok(api);
        }
        let signed_in = self
            .harnesses
            .iter()
            .find(|cli| cli.state == HarnessState::Ready);
        let cli = signed_in.map(|cli| match cli.id {
            HarnessId::Agy => ("cli-agy", cli.id),
            HarnessId::Claude => ("cli-claude", cli.id),
            HarnessId::Deepseek => ("cli-deepseek", cli.id),
        });
        cli.map(|(provider, id)| Choice::new(provider, &default_harness_model(id)))
            .ok_or_else(|| {
                "This needs an API key or a signed-in CLI. Add one in Mesa under Providers."
                    .to_owned()
            })
    }

    /// The services that have a key, each with the model to use for `job`.
    async fn words_apis(&self, job: &Job) -> Vec<Choice> {
        let rare = matches!(job, Job::Translate(to) if is_rare(to));
        let providers = self.load_app_data().await.map(|data| data.providers);
        let mut found = Vec::new();
        for config in providers.unwrap_or_default() {
            let id = config.provider_id.as_str();
            let usable = config.enabled
                && !is_local_provider(id)
                && !config.base_url.trim().is_empty()
                && self.shared.has_provider_key(id);
            if !usable {
                continue;
            }
            let quick = (!rare)
                .then(|| {
                    let known = self
                        .remote_models
                        .get(id)
                        .map(|models| models.ids.as_slice());
                    known
                        .and_then(|ids| quick_model(id, ids))
                        .or_else(|| quick_model(id, &catalog_models(id)))
                })
                .flatten();
            let model = quick.unwrap_or_else(|| config.default_model.clone());
            if !model.trim().is_empty() {
                found.push(Choice::new(id, &model));
            }
        }
        found
    }

    async fn words_model(
        &mut self,
        choice: &Choice,
        stop: CancellationToken,
    ) -> Result<Arc<dyn PlannerModel>, String> {
        if let Some(harness) = harness_for_provider(&choice.provider) {
            let launcher = self
                .shared
                .launcher()
                .ok_or_else(|| "The CLI needs Ubuntu, which is not ready".to_owned())?;
            let model = CliPlannerModel::new(harness, launcher, None, choice.model.clone());
            return Ok(Arc::new(model.with_cancel(stop)));
        }
        let (adapter, request) = self
            .request_to(choice.provider.clone(), choice.model.clone())
            .await?;
        let model = ProviderPlannerModel::new(adapter, request).with_cancel(stop);
        Ok(Arc::new(model))
    }

    /// Handle this like news from a worker, once what is being done now is over.
    fn queue(&self, event: AssistantWorkerEvent) {
        if self.assistant_worker_tx.try_send(event).is_err() {
            log::error!("assistant: too much news at once");
        }
    }

    /// Be ready for something else, and say what went wrong, if something did.
    fn words_done(&self, error: String) {
        self.queue(AssistantWorkerEvent::TaskCompleted {
            run_id: self.assistant.active_run_id(),
            task_id: 0,
            summary: String::new(),
            label: String::new(),
            error,
            keeps_ready: true,
            timing: String::new(),
        });
    }

    /// News from the work on the words.
    pub(super) async fn on_lens_news(&mut self, news: News) {
        match news {
            News::Allowed { vendor, job } => {
                self.accept_assistant_disclosure(vec![vendor]).await;
                if matches!(job, Job::Translate(_)) {
                    // The card made it busy, and nobody is waiting for an answer now.
                    self.words_done(String::new());
                }
                self.begin_job(job).await;
            }
            News::Ended { error } => {
                self.assistant.words.end_translation();
                self.lens_host("lens_hide", "");
                self.words_done(error);
            }
            News::Failed { error } => {
                self.assistant.words.talk = None;
                self.words_done(error);
            }
            News::Answered {
                question,
                words,
                answer,
            } => {
                if let Some(talk) = self.assistant.words.talk.as_mut() {
                    talk.words = words;
                    talk.at = Instant::now();
                    for (is_user, text) in [(true, question), (false, answer.clone())] {
                        talk.turns.push(PlannerHistoryTurn { is_user, text });
                    }
                    shorten(&mut talk.turns);
                }
                let run_id = self.assistant.active_run_id();
                self.queue(AssistantWorkerEvent::Reply {
                    run_id,
                    task_id: 0,
                    text: answer,
                    final_turn: true,
                });
                self.words_done(String::new());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn short_texts_go_to_the_small_model() {
        let offered: Vec<String> = [
            "gemini-4-neon",
            "gemini-3.1-flash-lite",
            "gemini-3.5-flash-lite",
            "gemini-3.6-flash-lite-preview",
            "gemini-3.8-flash",
        ]
        .map(str::to_owned)
        .to_vec();
        assert_eq!(
            quick_model("gemini", &offered).as_deref(),
            Some("gemini-3.5-flash-lite")
        );
        assert_eq!(
            quick_model("anthropic", &catalog_models("anthropic")).as_deref(),
            Some("claude-haiku-5-5")
        );
        assert_eq!(
            quick_model("openai", &catalog_models("openai")).as_deref(),
            Some("gpt-6-luna")
        );
        assert_eq!(quick_model("custom", &offered), None);
        assert_eq!(quick_model("gemini", &[]), None);
    }

    #[test]
    fn a_service_is_told_from_a_cli_and_the_phone() {
        assert!(Choice::new("gemini", "x").is_api());
        assert!(!Choice::new("cli-claude", "x").is_api());
        assert!(!Choice::new("local-gguf", "x").is_api());
    }
}
