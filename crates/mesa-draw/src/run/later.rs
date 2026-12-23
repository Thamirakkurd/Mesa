//! Work that an app does beside, or after a while: a page that has left, a long press.

use std::rc::Rc;

use super::value::{Closure, Kind, Value};
use super::{Leave, Ran, Run, Scope, STEPS};
use crate::ast::{self, Expr, Step};

/// The name of the type of a pause.
pub const PAUSE: &str = "Pause";
/// Work beside the drawing has fewer steps.
const WORK_STEPS: u64 = 60_000;
/// Work that is done again and again pauses at least so long.
const LEAST_MS: u64 = 250;

pub struct Work {
    due: u64,
    what: Rc<Closure>,
    /// It has a pause and goes on after it.
    again: bool,
}

pub fn pause_of(ms: Value) -> Value {
    let kind = Kind {
        name: PAUSE.into(),
        home: u32::MAX,
    };
    let fields = vec![("ms".into(), ms)];
    Value::Struct(Rc::new(kind), Rc::new(fields.into()))
}

impl Run {
    /// Keep work for after the drawing, or for when its first pause is over.
    pub(super) fn put_off(&mut self, what: &Rc<Closure>) {
        let body = what.function.body.as_ref();
        let first = body.and_then(|body| first_pause(body, false));
        let (due, again) = match first {
            Some((ms, again)) => {
                let scope = Scope::inside(&what.scope);
                let ms = self.eval(ms, &scope).ok().and_then(|ms| ms.int());
                let ms = ms.unwrap_or(0).max(0) as u64;
                let least = if again { LEAST_MS } else { 0 };
                (self.clock + ms.max(least), again)
            }
            None => (self.clock, false),
        };
        self.later.push(Work {
            due,
            what: what.clone(),
            again,
        });
    }

    /// Do what is due. `true`: there was something.
    pub(super) fn do_later(&mut self) -> bool {
        let all = std::mem::take(&mut self.later);
        let (due, rest): (Vec<Work>, Vec<Work>) =
            all.into_iter().partition(|work| work.due <= self.clock);
        self.later = rest;
        let any = !due.is_empty();
        for work in due {
            self.steps = STEPS - WORK_STEPS;
            self.pauses = 1;
            let done = self.call_closure(&work.what, Vec::new());
            if work.again && done.is_err() {
                self.put_off(&work.what);
            }
        }
        any
    }

    /// When the next work is due.
    pub fn next_due(&self) -> Option<u64> {
        self.later.iter().map(|work| work.due).min()
    }

    /// The first pause is over when the work begins. At the next one it ends.
    pub(super) fn pause(&mut self) -> Ran {
        if self.pauses == 0 {
            return Err(Leave::Stop);
        }
        self.pauses -= 1;
        Ok(Value::Unit)
    }
}

/// How long the first pause of some work is, and whether it is in a loop.
fn first_pause(expr: &Expr, in_loop: bool) -> Option<(&Expr, bool)> {
    match &expr.kind {
        ast::Kind::Block(steps) => steps.iter().find_map(|step| match step {
            Step::Do(value) | Step::Value(value) => first_pause(value, in_loop),
            Step::Let(binding) => first_pause(binding.value.as_ref()?, in_loop),
            _ => None,
        }),
        ast::Kind::While(_, body) => first_pause(body, true),
        ast::Kind::Method(on, name, _, _) if &**name == "await" => {
            let ast::Kind::Call(function, args) = &on.kind else {
                return None;
            };
            let ast::Kind::Path(path) = &function.kind else {
                return None;
            };
            let words: Vec<&str> = path.words.iter().rev().map(|word| &**word).collect();
            let is_pause = matches!(
                words.as_slice(),
                ["new", "TimeoutFuture", ..] | ["sleep", ..]
            );
            args.first().filter(|_| is_pause).map(|ms| (ms, in_loop))
        }
        _ => None,
    }
}
