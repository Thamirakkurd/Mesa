//! Work that an app does beside the drawing: loading, waiting, moving on by itself.

use super::{Leave, Rest, Run};
use crate::android::value::{Args, Val};

/// Work that waits less than this waits so long, so that nothing runs all the time.
const LEAST_MS: u64 = 60;

pub struct Work {
    due: u64,
    /// Who began it. It ends when that one is gone.
    pub owner: Option<u64>,
    pub number: u64,
    what: What,
}

enum What {
    Begin(Val, Option<Val>, Args),
    GoOn(Vec<Rest>),
}

impl Run {
    /// Do something after the drawing.
    pub fn put_off(&mut self, what: Val, owner: Option<u64>) -> u64 {
        self.put_off_with(what, None, Args::default(), owner, 0)
    }

    pub fn put_off_with(
        &mut self,
        what: Val,
        this: Option<Val>,
        args: Args,
        owner: Option<u64>,
        ms: u64,
    ) -> u64 {
        let number = self.next_number();
        self.later.push(Work {
            due: self.clock + ms,
            owner,
            number,
            what: What::Begin(what, this, args),
        });
        number
    }

    /// Do what is due. `true`: there was something.
    pub fn do_later(&mut self) -> bool {
        let all = std::mem::take(&mut self.later);
        let (due, rest): (Vec<Work>, Vec<Work>) =
            all.into_iter().partition(|work| work.due <= self.clock);
        self.later = rest;
        let any = !due.is_empty();
        for work in due {
            self.fresh(true);
            self.ui.working = work.owner;
            let ran = match work.what {
                What::Begin(what, this, args) => self.call_on(&what, this, args),
                What::GoOn(rest) => self.go_on(rest, Val::Unit),
            };
            if let Err(Leave::Pause(pause)) = ran {
                self.later.push(Work {
                    due: self.clock + pause.ms.max(LEAST_MS),
                    owner: work.owner,
                    number: work.number,
                    what: What::GoOn(pause.rest),
                });
            }
        }
        self.ui.working = None;
        any
    }

    /// When the next work is due.
    pub fn next_due(&self) -> Option<u64> {
        let message = self.ui.toast.as_ref().map(|(_, until)| *until);
        self.later.iter().map(|work| work.due).chain(message).min()
    }

    /// Give up work that was begun.
    pub fn stop_work(&mut self, number: u64) {
        self.later.retain(|work| work.number != number);
    }
}
