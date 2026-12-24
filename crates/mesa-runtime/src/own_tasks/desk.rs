//! The list of triggers and tasks, and its rules. Nothing here waits or runs: the session does.

use mesa_core::new_id;
use mesa_proto::{OwnRun, OwnTask, OwnTaskKind, OwnTaskState, OwnTasks, Trigger};
use serde::{Deserialize, Serialize};

use super::clock::{self, MINUTE};

/// Tasks that work at the same time. More of them take turns.
const AT_ONCE: usize = 2;
/// What one chat may have open.
const MOST_OF_A_CHAT: usize = 10;
/// Tasks that are over stay in the list, the newest ones.
const KEPT: usize = 20;
/// Every how many minutes a model may wake up again and again. A check costs no tokens.
const SHORTEST: u32 = 10;
const CHECKS_EVERY: u32 = 2;
const LASTS_DAYS: u32 = 7;
const CHECK_LASTS_DAYS: u32 = 1;
const DAY: u64 = 24 * 60 * MINUTE;

/// The answer in which a model asks for something.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Place {
    pub session_id: String,
    pub message_id: String,
}

/// A trigger as a model describes it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct NewTrigger {
    pub name: String,
    pub what: String,
    pub in_minutes: Option<u32>,
    pub at: Option<String>,
    pub every_minutes: Option<u32>,
    pub check: Option<String>,
    pub until: Option<String>,
    pub lasts_days: Option<u32>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct NewTask {
    pub name: String,
    pub what: String,
    pub wake_me: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Desk {
    pub all: OwnTasks,
    /// The day that `used_today` counts for.
    day: String,
}

impl Desk {
    pub fn set_trigger(
        &mut self,
        new: NewTrigger,
        place: &Place,
        now: u64,
    ) -> Result<OwnTask, String> {
        self.may_add(&new.name, &new.what, place)?;
        let check = words(new.check);
        let every = match (new.every_minutes, check.is_empty()) {
            (Some(every), true) if every < SHORTEST => {
                return Err(format!(
                    "every_minutes is at least {SHORTEST}. To wait for something, give a check: it costs no tokens"
                ))
            }
            (Some(every), _) => every.max(1),
            (None, true) => 0,
            (None, false) => CHECKS_EVERY,
        };
        let next_ms = match (&new.at, new.in_minutes) {
            (Some(at), _) => {
                clock::read(at, now).ok_or("at is a time such as 08:00 or 2026-12-31 08:00")?
            }
            (None, Some(minutes)) => now + u64::from(minutes.max(1)) * MINUTE,
            (None, None) if every > 0 => now + u64::from(every) * MINUTE,
            (None, None) => {
                return Err("say when: in_minutes, at, every_minutes or check".to_owned())
            }
        };
        if next_ms <= now {
            return Err(format!("that is over, it is {} now", clock::say(now)));
        }
        let default = if check.is_empty() {
            LASTS_DAYS
        } else {
            CHECK_LASTS_DAYS
        };
        let lasts = u64::from(new.lasts_days.unwrap_or(default).clamp(1, 366)) * DAY;
        // Seven days of "every morning" are seven mornings, not eight.
        let first_day = (u64::from(every) * MINUTE).min(DAY);
        let trigger = Trigger {
            next_ms,
            every_min: every,
            ends_ms: next_ms + lasts - first_day,
            check,
            until: words(new.until),
        };
        Ok(self.add(
            "trg",
            &new.name,
            &new.what,
            place,
            OwnTaskKind::Trigger(trigger),
        ))
    }

    /// `runs_in` is the new chat for it.
    pub fn start_task(
        &mut self,
        new: NewTask,
        place: &Place,
        runs_in: String,
    ) -> Result<OwnTask, String> {
        self.may_add(&new.name, &new.what, place)?;
        let run = OwnRun {
            runs_in,
            wakes: new.wake_me,
            ..OwnRun::default()
        };
        Ok(self.add("tsk", &new.name, &new.what, place, OwnTaskKind::Task(run)))
    }

    fn may_add(&self, name: &str, what: &str, place: &Place) -> Result<(), String> {
        if !self.all.allowed {
            return Err("the user has switched this off".to_owned());
        }
        if name.trim().is_empty() || what.trim().is_empty() {
            return Err("name and what must not be empty".to_owned());
        }
        if self.runs_in(&place.session_id).is_some() {
            return Err(
                "a task can't start others or wake up. Say in your answer what is left to do"
                    .to_owned(),
            );
        }
        let of_chat = self
            .all
            .rows
            .iter()
            .filter(|row| row.session_id == place.session_id);
        if of_chat.filter(|row| row.is_open()).count() >= MOST_OF_A_CHAT {
            return Err(format!(
                "this chat has {MOST_OF_A_CHAT} already. Stop one first"
            ));
        }
        Ok(())
    }

    fn add(
        &mut self,
        id: &str,
        name: &str,
        what: &str,
        place: &Place,
        kind: OwnTaskKind,
    ) -> OwnTask {
        let row = OwnTask {
            id: new_id(id),
            // It stands in one line, and in the mark before what a model reads.
            name: name
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
                .replace(['[', ']'], ""),
            what: what.trim().to_owned(),
            session_id: place.session_id.clone(),
            message_id: place.message_id.clone(),
            kind,
            state: OwnTaskState::Waiting,
        };
        self.all.rows.push(row.clone());
        row
    }

    pub fn get(&self, id: &str) -> Option<&OwnTask> {
        self.all.rows.iter().find(|row| row.id == id)
    }

    pub fn get_mut(&mut self, id: &str) -> Option<&mut OwnTask> {
        self.all.rows.iter_mut().find(|row| row.id == id)
    }

    /// The task that works in this chat, or has worked there.
    pub fn runs_in(&self, session_id: &str) -> Option<&OwnTask> {
        let is_it = |row: &&OwnTask| matches!(&row.kind, OwnTaskKind::Task(run) if run.runs_in == session_id);
        self.all.rows.iter().find(is_it)
    }

    /// The task that works in this chat will wake up the chat that started it, so that one will
    /// speak of it.
    pub fn is_told_elsewhere(&self, session_id: &str) -> bool {
        let is_open = self.all.allowed && self.all.used_today < self.all.per_day;
        let row = self.runs_in(session_id).filter(|_| is_open);
        row.is_some_and(|row| {
            row.state == OwnTaskState::Running
                && matches!(&row.kind, OwnTaskKind::Task(run) if run.wakes)
        })
    }

    /// Triggers whose time has come.
    pub fn due(&self, now: u64) -> Vec<OwnTask> {
        let is_due = |row: &&OwnTask| {
            self.all.allowed
                && row.state == OwnTaskState::Waiting
                && matches!(&row.kind, OwnTaskKind::Trigger(trigger) if trigger.next_ms <= now)
        };
        self.all.rows.iter().filter(is_due).cloned().collect()
    }

    /// When the phone has to be awake next.
    pub fn next_ms(&self) -> Option<u64> {
        let waiting = self
            .all
            .rows
            .iter()
            .filter(|row| self.all.allowed && row.state == OwnTaskState::Waiting);
        let times = waiting.filter_map(|row| match &row.kind {
            OwnTaskKind::Trigger(trigger) => Some(trigger.next_ms),
            OwnTaskKind::Task(_) => None,
        });
        times.min()
    }

    /// Count one more for today. `false`: the limit is reached.
    pub fn count_one(&mut self, now: u64) -> bool {
        self.new_day(now);
        if self.all.used_today >= self.all.per_day {
            return false;
        }
        self.all.used_today += 1;
        true
    }

    /// A new day begins with a new count, and what was held back may go on.
    /// Says whether something has changed.
    pub fn new_day(&mut self, now: u64) -> bool {
        let today = clock::day(now);
        if self.day == today {
            return false;
        }
        self.day = today;
        self.all.used_today = 0;
        for row in &mut self.all.rows {
            if row.state == OwnTaskState::Held {
                row.state = OwnTaskState::Waiting;
            }
        }
        true
    }

    /// The model was woken: a trigger that comes only once is over. A check has done its work,
    /// unless it was asked to come again.
    pub fn woke(&mut self, id: &str, now: u64) {
        self.go_on(id, now, false);
    }

    /// Its check did not succeed yet. `false`: its time is over.
    pub fn not_yet(&mut self, id: &str, now: u64) -> bool {
        self.go_on(id, now, true)
    }

    fn go_on(&mut self, id: &str, now: u64, is_early: bool) -> bool {
        let Some(row) = self.get_mut(id) else {
            return false;
        };
        let OwnTaskKind::Trigger(trigger) = &mut row.kind else {
            return false;
        };
        let comes_again = trigger.every_min > 0 && (is_early || trigger.check.is_empty());
        trigger.next_ms = clock::next(trigger.next_ms, trigger.every_min, now);
        row.state = OwnTaskState::Waiting;
        let goes_on = comes_again && trigger.next_ms <= trigger.ends_ms;
        if !goes_on {
            self.all.rows.retain(|row| row.id != id);
        }
        goes_on
    }

    /// The next task that may begin now.
    pub fn next_task(&self) -> Option<OwnTask> {
        let tasks = || {
            let rows = self.all.rows.iter();
            rows.filter(|row| matches!(row.kind, OwnTaskKind::Task(_)))
        };
        let running = tasks()
            .filter(|row| row.state == OwnTaskState::Running)
            .count();
        let mut waiting = tasks().filter(|row| row.state == OwnTaskState::Waiting);
        let may_begin = self.all.allowed && running < AT_ONCE;
        waiting.next().filter(|_| may_begin).cloned()
    }

    /// Stop one. A trigger goes, a task stays in the list.
    pub fn stop(&mut self, id: &str, now: u64) -> Option<OwnTask> {
        let row = self.get_mut(id).filter(|row| row.is_open())?;
        let before = row.clone();
        match &mut row.kind {
            OwnTaskKind::Task(run) => {
                run.ended_ms = now;
                row.state = OwnTaskState::Stopped;
            }
            OwnTaskKind::Trigger(_) => self.all.rows.retain(|row| row.id != id),
        }
        Some(before)
    }

    /// A chat is gone, and with it what belongs to it.
    pub fn forget_chat(&mut self, session_id: &str) -> bool {
        let before = self.all.rows.len();
        self.all.rows.retain(|row| {
            let runs_there =
                matches!(&row.kind, OwnTaskKind::Task(run) if run.runs_in == session_id);
            row.session_id != session_id && !runs_there
        });
        before != self.all.rows.len()
    }

    /// Old tasks that are over leave the list. Their chats stay.
    pub fn tidy(&mut self) {
        let over = self.all.rows.iter().filter(|row| !row.is_open()).count();
        let mut extra = over.saturating_sub(KEPT);
        self.all.rows.retain(|row| {
            let goes = !row.is_open() && extra > 0;
            extra -= usize::from(goes);
            !goes
        });
    }
}

fn words(text: Option<String>) -> String {
    text.map(|text| text.trim().to_owned()).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    const HOUR: u64 = 60 * MINUTE;

    fn place() -> Place {
        Place {
            session_id: "ses_1".to_owned(),
            message_id: "msg_1".to_owned(),
        }
    }

    fn trigger() -> NewTrigger {
        NewTrigger {
            name: "Look [again]".to_owned(),
            what: "Look at the checks".to_owned(),
            ..NewTrigger::default()
        }
    }

    fn task(name: &str) -> NewTask {
        NewTask {
            name: name.to_owned(),
            what: "Translate".to_owned(),
            wake_me: false,
        }
    }

    fn now() -> u64 {
        clock::read("2026-12-24 08:00", 0).expect("a time")
    }

    #[test]
    fn a_trigger_comes_once_or_again() {
        let mut desk = Desk::default();
        let now = now();
        let once = NewTrigger {
            in_minutes: Some(20),
            ..trigger()
        };
        let once = desk.set_trigger(once, &place(), now).expect("set");
        assert_eq!(once.name, "Look again");
        let daily = NewTrigger {
            at: Some("09:00".to_owned()),
            every_minutes: Some(1440),
            ..trigger()
        };
        let daily = desk.set_trigger(daily, &place(), now).expect("set");
        assert_eq!(desk.next_ms(), Some(now + 20 * MINUTE));
        assert!(desk.due(now).is_empty());
        // Switched off by the user: all of it waits, and the phone may sleep.
        desk.all.allowed = false;
        assert!(desk.due(now + 21 * MINUTE).is_empty());
        assert_eq!(desk.next_ms(), None);
        desk.all.allowed = true;
        assert_eq!(desk.due(now + 21 * MINUTE).len(), 1);
        desk.woke(&once.id, now + 21 * MINUTE);
        assert!(desk.get(&once.id).is_none());
        // Every day for a week, and then it is over.
        let mut days = 0;
        while desk.get(&daily.id).is_some() {
            let next = desk.next_ms().expect("a time");
            desk.woke(&daily.id, next);
            days += 1;
        }
        assert_eq!(days, 7);
    }

    #[test]
    fn a_check_goes_on_until_it_succeeds_or_its_time_is_over() {
        let mut desk = Desk::default();
        let now = now();
        let new = NewTrigger {
            check: Some("test -f done".to_owned()),
            ..trigger()
        };
        let row = desk.set_trigger(new, &place(), now).expect("set");
        assert_eq!(desk.next_ms(), Some(now + 2 * MINUTE));
        assert!(desk.not_yet(&row.id, now + 2 * MINUTE));
        assert_eq!(desk.next_ms(), Some(now + 4 * MINUTE));
        assert!(!desk.not_yet(&row.id, now + 25 * HOUR), "a day is over");
        assert!(desk.get(&row.id).is_none());
        let new = NewTrigger {
            check: Some("true".to_owned()),
            ..trigger()
        };
        let row = desk.set_trigger(new, &place(), now).expect("set");
        desk.woke(&row.id, now + 2 * MINUTE);
        assert!(desk.get(&row.id).is_none(), "it has done its work");
    }

    #[test]
    fn what_makes_no_sense_is_refused_with_a_reason() {
        let mut desk = Desk::default();
        let now = now();
        let mut refused =
            |new: NewTrigger| desk.set_trigger(new, &place(), now).expect_err("refused");
        assert!(refused(trigger()).contains("say when"));
        assert!(refused(NewTrigger {
            every_minutes: Some(1),
            ..trigger()
        })
        .contains("at least 10"));
        assert!(refused(NewTrigger {
            at: Some("soon".to_owned()),
            ..trigger()
        })
        .contains("08:00"));
        assert!(refused(NewTrigger {
            at: Some("2020-01-01 08:00".to_owned()),
            ..trigger()
        })
        .contains("over"));
        assert!(refused(NewTrigger {
            name: " ".to_owned(),
            ..trigger()
        })
        .contains("empty"));
        desk.all.allowed = false;
        let error = desk.start_task(task("a"), &place(), "ses_2".to_owned());
        assert!(error.expect_err("refused").contains("switched"));
    }

    #[test]
    fn two_tasks_work_at_once_and_none_starts_others() {
        let mut desk = Desk::default();
        for name in ["a", "b", "c"] {
            let new = NewTask {
                wake_me: name != "b",
                ..task(name)
            };
            desk.start_task(new, &place(), format!("ses_{name}"))
                .expect("started");
        }
        for _ in 0..2 {
            let next = desk.next_task().expect("a place");
            desk.get_mut(&next.id).expect("there").state = OwnTaskState::Running;
        }
        assert!(desk.next_task().is_none());
        assert!(desk.is_told_elsewhere("ses_a"));
        assert!(!desk.is_told_elsewhere("ses_b"), "nobody asked for it");
        assert!(!desk.is_told_elsewhere("ses_c"), "it has not begun");
        let inner = Place {
            session_id: "ses_a".to_owned(),
            ..place()
        };
        assert!(desk
            .start_task(task("d"), &inner, "ses_d".to_owned())
            .is_err());
        let first = desk.runs_in("ses_a").expect("there").id.clone();
        assert!(desk.stop(&first, 5).is_some());
        assert!(desk.stop(&first, 6).is_none(), "it is over already");
        assert_eq!(desk.next_task().map(|row| row.name).as_deref(), Some("c"));
        assert!(desk.forget_chat("ses_1"));
        assert!(desk.all.rows.is_empty());
    }

    #[test]
    fn a_day_has_a_limit_and_the_next_one_begins_anew() {
        let mut desk = Desk::default();
        desk.all.per_day = 2;
        let now = now();
        assert!(desk.count_one(now) && desk.count_one(now));
        assert!(!desk.count_one(now + HOUR));
        let held = NewTrigger {
            in_minutes: Some(1),
            ..trigger()
        };
        let held = desk.set_trigger(held, &place(), now).expect("set").id;
        desk.get_mut(&held).expect("there").state = OwnTaskState::Held;
        assert!(desk.due(now + HOUR).is_empty());
        assert!(desk.new_day(now + 24 * HOUR));
        assert_eq!(desk.due(now + 24 * HOUR).len(), 1);
        assert!(desk.count_one(now + 24 * HOUR));
    }
}
