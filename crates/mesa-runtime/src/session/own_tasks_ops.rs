//! Looks after what models have set up by themselves: wakes them when it is time, runs their
//! checks and gives tasks a chat of their own.

use std::collections::HashSet;
use std::time::Duration;

use mesa_core::now_ms;
use mesa_proto::{
    is_harness_provider, DaemonBody, MessageRole, MessageStatus, OwnTask, OwnTaskKind,
    OwnTaskState, OwnTasksOp, SessionSummary, OWN_TASK, WOKE_UP,
};
use tokio::sync::oneshot;

use super::tools_ops::guest_output_in;
use super::{AuxEvent, Session};
use crate::conv_writer::ConvCmd;
use crate::harness::strip_ansi;
use crate::own_tasks::mcp::CHAT_ENV;
use crate::own_tasks::{clock, Desk, DeskAsk, DeskCall, DeskLink, NewTask, NewTrigger, Place};

const KEY: &str = "own_tasks";
/// What the notices and answers of Android about it carry.
pub(super) const SCOPE: &str = "own_tasks";
const CHECK_LIMIT: Duration = Duration::from_secs(90);
/// So much a model reads of what a check has printed or a task has answered.
const MOST_WORDS: usize = 4000;
/// The last line of a check. Android may take the exit code away.
const SUCCEEDED: &str = "@@MESA_CHECK_OK";

#[derive(Default)]
pub(super) struct OwnTasksState {
    pub(super) desk: Desk,
    /// The keys of the services are there. Nothing begins before.
    is_ready: bool,
    /// Checks that run now.
    checking: HashSet<String>,
    /// When the phone will wake Mesa.
    alarm_ms: u64,
}

impl Session {
    pub(super) async fn load_own_tasks(&mut self) {
        let (reply, receiver) = oneshot::channel();
        self.conv(ConvCmd::GetMeta {
            key: KEY.to_owned(),
            reply,
        });
        let Ok(Ok(Some(text))) = receiver.await else {
            return;
        };
        match serde_json::from_str(&text) {
            Ok(desk) => self.own_tasks.desk = desk,
            Err(err) => log::error!("the triggers and tasks could not be read: {err}"),
        }
        // What worked when Mesa ended does not work any more.
        for row in &mut self.own_tasks.desk.all.rows {
            if let (OwnTaskKind::Task(run), OwnTaskState::Running) = (&mut row.kind, &row.state) {
                run.ended_ms = now_ms();
                row.state = OwnTaskState::Failed("Mesa was closed".to_owned());
            }
        }
    }

    /// Android says that Mesa is awake and has the keys of the services.
    pub(super) async fn on_own_tasks_ready(&mut self) {
        self.own_tasks.is_ready = true;
        // A backup brings triggers that this phone does not know yet.
        self.set_alarm();
        self.on_own_tasks_tick().await;
    }

    /// Keep it, show it, and let the phone know when to wake Mesa.
    async fn own_tasks_changed(&mut self) {
        let state = &mut self.own_tasks;
        state.desk.tidy();
        match serde_json::to_string(&state.desk) {
            Ok(text) => self.conv(ConvCmd::SetMeta {
                key: KEY.to_owned(),
                value: Some(text),
            }),
            Err(err) => log::error!("the triggers and tasks could not be kept: {err}"),
        }
        self.set_alarm();
        self.emit_own_tasks().await;
    }

    pub(super) async fn emit_own_tasks(&self) {
        let all = self.own_tasks.desk.all.clone();
        self.emit(DaemonBody::OwnTasks(all)).await;
    }

    fn set_alarm(&mut self) {
        let next = self.own_tasks.desk.next_ms().unwrap_or(0);
        if next != self.own_tasks.alarm_ms {
            self.own_tasks.alarm_ms = next;
            let asked = self
                .shared
                .transport
                .host_request("wake_at", &next.to_string());
            if let Err(err) = asked {
                log::warn!("the phone was not asked to wake Mesa: {err}");
            }
        }
    }

    // ---- what models ask for ----

    pub(super) async fn on_desk_ask(&mut self, ask: DeskAsk) {
        let place = self.place_of(ask.place);
        let answer = match ask.call {
            DeskCall::SetTrigger(new) => self.set_trigger(new, &place).await,
            DeskCall::StartTask(new) => self.start_task(new, &place).await,
            DeskCall::List => Ok(self.list_own_tasks(&place).await),
            DeskCall::Stop(id) => {
                let is_own = |row: &&OwnTask| row.session_id == place.session_id;
                match self.own_tasks.desk.get(&id).filter(is_own).is_some() {
                    true => match self.stop_own_task(&id).await {
                        true => Ok("Stopped.".to_owned()),
                        false => Ok("It was over already.".to_owned()),
                    },
                    false => Err(format!("there is no {id}. See list_tasks")),
                }
            }
        };
        let _ = ask.reply.send(answer);
    }

    /// A CLI knows its chat only. The answer that it gives now is the place.
    fn place_of(&self, mut place: Place) -> Place {
        if place.message_id.is_empty() {
            let mut now = self.gens.iter();
            let answer = now.find(|(_, gen)| gen.session_id == place.session_id);
            place.message_id = answer.map(|(id, _)| id.clone()).unwrap_or_default();
        }
        place
    }

    async fn set_trigger(&mut self, new: NewTrigger, place: &Place) -> Result<String, String> {
        if self.get_session(&place.session_id).await.is_none() {
            return Err("this works only in a chat of Mesa".to_owned());
        }
        if new.check.is_some() && !self.may_run_commands(&place.session_id).await {
            return Err("a check runs a command, and this chat can't run any".to_owned());
        }
        let row = self.own_tasks.desk.set_trigger(new, place, now_ms())?;
        self.own_tasks_changed().await;
        let OwnTaskKind::Trigger(trigger) = &row.kind else {
            return Err("it is no trigger".to_owned());
        };
        let next = clock::say(trigger.next_ms);
        let when = match (trigger.check.is_empty(), trigger.every_min) {
            (true, 0) => format!("You wake up at {next}."),
            (true, every) => format!(
                "You wake up at {next} and then every {every} minutes, until {}.",
                clock::say(trigger.ends_ms)
            ),
            (false, every) => format!(
                "Mesa runs the check at {next} and then every {every} minutes. You wake up when it succeeds, at the latest at {}.",
                clock::say(trigger.ends_ms)
            ),
        };
        Ok(format!("Set as {}. {when} The user sees it.", row.id))
    }

    async fn start_task(&mut self, new: NewTask, place: &Place) -> Result<String, String> {
        let Some(chat) = self.get_session(&place.session_id).await else {
            return Err("this works only in a chat of Mesa".to_owned());
        };
        let runs_in = mesa_core::new_id("ses");
        let row = self
            .own_tasks
            .desk
            .start_task(new, place, runs_in.clone())?;
        let now = now_ms();
        self.conv(ConvCmd::CreateSession(SessionSummary {
            id: runs_in,
            title: row.name.clone(),
            created_at_ms: now,
            updated_at_ms: now,
            ..chat
        }));
        self.send_app_snapshot().await;
        let may = self.own_tasks.desk.count_one(now);
        if !may {
            if let Some(row) = self.own_tasks.desk.get_mut(&row.id) {
                row.state = OwnTaskState::Held;
            }
        }
        self.own_tasks_changed().await;
        self.go_on_with_own_tasks();
        Ok(match may {
            true => format!("Started as {}. The user sees it.", row.id),
            false => format!(
                "{} waits: today's limit of the user is reached. The user can let it begin.",
                row.id
            ),
        })
    }

    async fn list_own_tasks(&self, place: &Place) -> String {
        let desk = &self.own_tasks.desk;
        let own = desk.all.rows.iter();
        let own: Vec<&OwnTask> = own
            .filter(|row| row.session_id == place.session_id)
            .collect();
        let mut lines = vec![format!("It is {}.", clock::say(now_ms()))];
        if own.is_empty() {
            lines.push("This chat has no triggers and no tasks.".to_owned());
        }
        for row in own {
            let (id, name) = (&row.id, &row.name);
            match &row.kind {
                OwnTaskKind::Trigger(trigger) => {
                    let next = clock::say(trigger.next_ms);
                    lines.push(format!("{id}: trigger \"{name}\", next at {next}"));
                }
                OwnTaskKind::Task(run) => {
                    lines.push(format!(
                        "{id}: task \"{name}\", {}",
                        state_words(&row.state)
                    ));
                    if row.state == OwnTaskState::Done {
                        let words = self.last_words(&run.runs_in).await;
                        lines.push(format!("It answered:\n{words}"));
                    }
                }
            }
        }
        lines.join("\n")
    }

    /// What the newest answer in a chat says.
    async fn last_words(&self, session_id: &str) -> String {
        let context = self.load_generation_context(session_id, "").await;
        let mut answers = context.history.iter().rev();
        let last = answers.find(|turn| turn.role == MessageRole::Assistant);
        last.map(|turn| shorten(&turn.content)).unwrap_or_default()
    }

    // ---- what the user does ----

    pub(super) async fn on_own_tasks_command(&mut self, op: OwnTasksOp) {
        let desk = &mut self.own_tasks.desk;
        match op {
            OwnTasksOp::Stop { id } => {
                self.stop_own_task(&id).await;
                return;
            }
            OwnTasksOp::RunNow { id } => {
                let Some(row) = desk
                    .get_mut(&id)
                    .filter(|row| matches!(row.state, OwnTaskState::Waiting | OwnTaskState::Held))
                else {
                    return;
                };
                row.state = OwnTaskState::Waiting;
                let row = row.clone();
                if let OwnTaskKind::Trigger(_) = row.kind {
                    desk.woke(&id, now_ms());
                    self.wake(&row, "The user asked for it now.").await;
                }
            }
            OwnTasksOp::Allow(allowed) => {
                desk.all.allowed = allowed;
                self.own_tasks_changed().await;
                self.go_on_with_own_tasks();
                // The CLIs learn about the tools from their settings.
                self.sync_mcp_configs().await;
                return;
            }
            OwnTasksOp::PerDay(most) => {
                desk.all.per_day = most.clamp(1, 500);
                if desk.all.used_today < desk.all.per_day {
                    for row in &mut desk.all.rows {
                        if row.state == OwnTaskState::Held {
                            row.state = OwnTaskState::Waiting;
                        }
                    }
                }
            }
        }
        self.own_tasks_changed().await;
        self.go_on_with_own_tasks();
    }

    /// `false`: it was over already.
    async fn stop_own_task(&mut self, id: &str) -> bool {
        let Some(row) = self.own_tasks.desk.stop(id, now_ms()) else {
            return false;
        };
        if let (OwnTaskKind::Task(run), OwnTaskState::Running) = (&row.kind, &row.state) {
            self.on_cancel_generation(&run.runs_in);
        }
        self.own_tasks_changed().await;
        self.go_on_with_own_tasks();
        true
    }

    /// A chat was deleted.
    pub(super) async fn forget_own_tasks_of(&mut self, session_id: &str) {
        let desk = &self.own_tasks.desk;
        let tasks = desk.all.rows.iter().filter_map(|row| match &row.kind {
            OwnTaskKind::Task(run) if row.session_id == session_id && row.is_open() => {
                Some(run.runs_in.clone())
            }
            _ => None,
        });
        for chat in tasks.collect::<Vec<_>>() {
            self.on_cancel_generation(&chat);
        }
        if self.own_tasks.desk.forget_chat(session_id) {
            self.own_tasks_changed().await;
        }
    }

    // ---- when it is time ----

    /// Begin what may begin, but not in the middle of what goes on now.
    fn go_on_with_own_tasks(&self) {
        let _ = self.aux_tx.send(AuxEvent::OwnTasksGoOn);
    }

    pub(super) async fn on_own_tasks_tick(&mut self) {
        if !self.own_tasks.is_ready || self.own_tasks.desk.all.rows.is_empty() {
            return;
        }
        let now = now_ms();
        let mut changed = self.own_tasks.desk.new_day(now);
        for row in self.own_tasks.desk.due(now) {
            let OwnTaskKind::Trigger(trigger) = &row.kind else {
                continue;
            };
            if !trigger.check.is_empty() {
                self.run_check(&row, &trigger.check).await;
                continue;
            }
            changed = true;
            if self.may_wake(&row, now).await {
                self.own_tasks.desk.woke(&row.id, now);
                self.wake(&row, "").await;
            }
        }
        if changed {
            self.own_tasks_changed().await;
        }
        self.begin_tasks().await;
    }

    /// Count it for today, or hold it back and tell the user.
    async fn may_wake(&mut self, row: &OwnTask, now: u64) -> bool {
        if self.own_tasks.desk.count_one(now) {
            return true;
        }
        if let Some(row) = self.own_tasks.desk.get_mut(&row.id) {
            row.state = OwnTaskState::Held;
        }
        let title = format!("{} waits", row.name);
        let text = "Today's limit for triggers and tasks is reached. In the menu under Tasks and triggers you can let it run.";
        self.notify_about(&row.session_id, &title, text);
        false
    }

    /// Go on in the chat as if the user had written.
    async fn wake(&mut self, row: &OwnTask, news: &str) {
        let Some(chat) = self.get_session(&row.session_id).await else {
            self.own_tasks.desk.forget_chat(&row.session_id);
            return;
        };
        let mut text = format!("{WOKE_UP}{}]\n{}", row.name, row.what);
        if !news.is_empty() {
            text = format!("{text}\n\n{news}");
        }
        // Whoever looks at another chat should know why something happens.
        if !self.is_open_chat(&chat.id).await && self.shared.host_status().ui_foreground {
            let words = format!("{} goes on: {}", chat.title, row.name);
            self.emit_notice(SCOPE, true, words).await;
        }
        self.say_for_the_user(chat, text).await;
    }

    pub(super) async fn say_for_the_user(&mut self, chat: SessionSummary, text: String) {
        // What the user has picked for the next question stays with it.
        let picked = std::mem::take(&mut self.pending_turn_attachments);
        self.on_send_user_message_with_arm(
            chat.id,
            text,
            chat.provider_id,
            chat.model_id,
            chat.thinking_level,
            false,
        )
        .await;
        self.pending_turn_attachments = picked;
    }

    async fn begin_tasks(&mut self) {
        if !self.own_tasks.is_ready {
            return;
        }
        while let Some(row) = self.own_tasks.desk.next_task() {
            let OwnTaskKind::Task(run) = &row.kind else {
                return;
            };
            let chat = self.get_session(&run.runs_in).await;
            if let Some(row) = self.own_tasks.desk.get_mut(&row.id) {
                row.state = match chat {
                    Some(_) => OwnTaskState::Running,
                    None => OwnTaskState::Failed("Its chat was deleted".to_owned()),
                };
                if let OwnTaskKind::Task(run) = &mut row.kind {
                    run.began_ms = now_ms();
                }
            }
            self.own_tasks_changed().await;
            if let Some(chat) = chat {
                let text = format!("{OWN_TASK}{}]\n{}", row.name, row.what);
                self.say_for_the_user(chat, text).await;
            }
        }
    }

    /// An answer is over. When it was that of a task, so is the task.
    pub(super) async fn own_task_ended(
        &mut self,
        session_id: &str,
        status: MessageStatus,
        problem: Option<&str>,
    ) {
        let goes_on = self
            .queued
            .get(session_id)
            .is_some_and(|rows| !rows.is_empty());
        let Some(row) = self.own_tasks.desk.runs_in(session_id) else {
            return;
        };
        if goes_on || row.state != OwnTaskState::Running {
            return;
        }
        let id = row.id.clone();
        let mut wakes = false;
        if let Some(row) = self.own_tasks.desk.get_mut(&id) {
            row.state = match status {
                MessageStatus::Complete => OwnTaskState::Done,
                MessageStatus::Cancelled => OwnTaskState::Stopped,
                _ => OwnTaskState::Failed(problem.unwrap_or("It broke off").to_owned()),
            };
            if let OwnTaskKind::Task(run) = &mut row.kind {
                run.ended_ms = now_ms();
                // Whoever stopped it knows.
                wakes = run.wakes && row.state != OwnTaskState::Stopped;
            }
        }
        self.own_tasks_changed().await;
        if wakes {
            let _ = self.aux_tx.send(AuxEvent::OwnTaskWakes(id));
        }
        self.go_on_with_own_tasks();
    }

    /// The model that started a task goes on with its answer.
    pub(super) async fn on_own_task_wakes(&mut self, id: &str) {
        let Some(row) = self.own_tasks.desk.get(id).cloned() else {
            return;
        };
        let OwnTaskKind::Task(run) = &row.kind else {
            return;
        };
        if !self.own_tasks.desk.all.allowed {
            return;
        }
        if !self.own_tasks.desk.count_one(now_ms()) {
            let title = format!("{} is over", row.name);
            let text =
                "Its chat was not told, because today's limit for triggers and tasks is reached.";
            self.notify_about(&row.session_id, &title, text);
            return;
        }
        let words = self.last_words(&run.runs_in).await;
        let back = OwnTask {
            what: format!("Your task {id} is over: {}.", state_words(&row.state)),
            ..row.clone()
        };
        self.wake(&back, &format!("Its answer:\n{words}")).await;
        self.own_tasks_changed().await;
    }

    // ---- checks ----

    async fn run_check(&mut self, row: &OwnTask, check: &str) {
        let launcher = self.shared.launcher();
        let Some(launcher) = launcher.filter(|_| self.own_tasks.checking.insert(row.id.clone()))
        else {
            return;
        };
        let project = self.project_of_chat(&row.session_id).await;
        let folder = project.map(|project| project.root_path);
        let folder = folder.filter(|folder| !folder.trim_matches('/').is_empty());
        let workspace = folder.as_ref().map(|_| self.shared.workspace_root());
        let cwd = folder.map_or("/root".to_owned(), |folder| {
            format!("/workspace/{}", folder.trim_matches('/'))
        });
        let token = self
            .shared
            .provider_key("git_pat")
            .filter(|key| !key.is_empty());
        let env = crate::git::github_env(token.as_deref());
        let script = format!("exec 2>&1\n(\n{check}\n) && echo {SUCCEEDED}");
        let (tx, id) = (self.aux_tx.clone(), row.id.clone());
        tokio::spawn(async move {
            let printed =
                guest_output_in(&launcher, &script, CHECK_LIMIT, workspace, &cwd, env).await;
            let printed = printed.map(|(out, _)| String::from_utf8_lossy(&out).into_owned());
            let mut printed = strip_ansi(&printed.unwrap_or_default());
            if let Some(token) = token {
                printed = printed.replace(&token, "***");
            }
            let _ = tx.send(AuxEvent::OwnCheck { id, printed });
        });
    }

    pub(super) async fn on_own_check(&mut self, id: String, printed: String) {
        self.own_tasks.checking.remove(&id);
        let Some(row) = self.own_tasks.desk.get(&id).cloned() else {
            return;
        };
        // It was held back or switched off in the meantime.
        if row.state != OwnTaskState::Waiting || !self.own_tasks.desk.all.allowed {
            return;
        }
        let now = now_ms();
        let printed = printed.trim_end();
        match printed.strip_suffix(SUCCEEDED) {
            Some(words) => {
                if self.may_wake(&row, now).await {
                    self.own_tasks.desk.woke(&id, now);
                    let news = format!("Its check has succeeded. It printed:\n{}", shorten(words));
                    self.wake(&row, &news).await;
                }
            }
            None if self.own_tasks.desk.not_yet(&id, now) => {
                // The page shows no single checks, so only the alarm has to know.
                self.set_alarm();
                return;
            }
            None => {
                if self.own_tasks.desk.count_one(now) {
                    let news = format!(
                        "Its check has not succeeded until now, and its time is over. It printed last:\n{}",
                        shorten(printed)
                    );
                    self.wake(&row, &news).await;
                }
            }
        }
        self.own_tasks_changed().await;
    }

    // ---- the way from a model to its desk ----

    /// Nothing for a task: it has a chat that ends with it.
    fn may_use_desk(&self, session_id: &str) -> bool {
        let desk = &self.own_tasks.desk;
        desk.all.allowed && desk.runs_in(session_id).is_none()
    }

    /// The tools for a model that is called through its API.
    pub(super) fn desk_link(&self, session_id: &str, message_id: &str) -> Option<DeskLink> {
        let place = Place {
            session_id: session_id.to_owned(),
            message_id: message_id.to_owned(),
        };
        let may = self.may_use_desk(session_id);
        may.then(|| self.shared.desk().link(place))
    }

    /// What a CLI has to know to find its way back to its chat.
    pub(super) fn own_tasks_env(&self, session_id: &str) -> Option<(String, String)> {
        let may = self.may_use_desk(session_id);
        may.then(|| (CHAT_ENV.to_owned(), session_id.to_owned()))
    }

    /// A check must give a model nothing that it does not have in this chat anyway.
    async fn may_run_commands(&self, session_id: &str) -> bool {
        let may_only_read = self.section.settings.enabled && self.section.settings.read_only;
        let chat = self.get_session(session_id).await;
        let is_cli = chat.is_some_and(|chat| is_harness_provider(&chat.provider_id));
        !may_only_read && (is_cli || self.project_of_chat(session_id).await.is_some())
    }
}

fn state_words(state: &OwnTaskState) -> String {
    match state {
        OwnTaskState::Waiting => "waits for its turn".to_owned(),
        OwnTaskState::Held => "waits for the user, today's limit is reached".to_owned(),
        OwnTaskState::Running => "works".to_owned(),
        OwnTaskState::Done => "done".to_owned(),
        OwnTaskState::Stopped => "stopped".to_owned(),
        OwnTaskState::Failed(why) => format!("failed: {why}"),
    }
}

/// The end counts most, in a log and in an answer.
fn shorten(text: &str) -> String {
    let text = text.trim();
    let length = text.chars().count();
    match length > MOST_WORDS {
        true => {
            let end: String = text.chars().skip(length - MOST_WORDS).collect();
            format!("…{end}")
        }
        false => text.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn long_words_keep_their_end() {
        assert_eq!(shorten("  all good \n"), "all good");
        let long = format!("{}the end", "x".repeat(2 * MOST_WORDS));
        let short = shorten(&long);
        assert!(short.starts_with('…') && short.ends_with("the end"));
        assert_eq!(short.chars().count(), MOST_WORDS + 1);
    }
}
