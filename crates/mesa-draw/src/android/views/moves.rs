//! Movement. In the drawing everything is at once where it goes to; the page itself moves there.

use super::super::run::{set_part, Leave, Run};
use super::super::value::{Args, Val};
use super::set;

impl Run {
    pub(super) fn move_call(name: &str) -> Option<Val> {
        Some(match name {
            "AnimatorSet" => Val::thing("AnimatorSet", vec![("all", Val::list(Vec::new()))]),
            "ValueAnimator" | "ObjectAnimator" => Val::thing("ValueAnimator", Vec::new()),
            "AlphaAnimation" | "TranslateAnimation" | "ScaleAnimation" | "RotateAnimation"
            | "AnimationSet" => Val::thing("Animation", Vec::new()),
            _ => return None,
        })
    }

    /// `ObjectAnimator.ofFloat(view, "alpha", 0f, 1f)`, `ValueAnimator.ofInt(0, 100)`
    pub(super) fn move_make(&mut self, class: &str, name: &str, args: &Args) -> Option<Val> {
        if !name.starts_with("of") {
            return None;
        }
        let mut values = args.values();
        let mut parts = vec![("animatedFraction", Val::Float(1.0))];
        if class == "ObjectAnimator" && values.len() >= 2 {
            parts.push(("target", values.remove(0)));
            let what = values.remove(0);
            let what = match &what {
                // `View.TRANSLATION_X`
                Val::Lib(path) => {
                    let name = path.rsplit('.').next().unwrap_or("").to_lowercase();
                    let mut words = name.split('_');
                    let first = words.next().unwrap_or("").to_owned();
                    words.fold(first, |all, word| all + &word.to_uppercase())
                }
                other => other.shown().to_string(),
            };
            parts.push(("property", Val::text(what)));
        }
        // `ofObject(evaluator, from, to)`
        if name == "ofObject" && !values.is_empty() {
            values.remove(0);
        }
        parts.push(("values", Val::list(values)));
        Some(Val::thing("ValueAnimator", parts))
    }

    /// `view.animate().alpha(1f)`, `animator.start()`
    pub(crate) fn move_method(
        &mut self,
        on: &Val,
        name: &str,
        args: &Args,
    ) -> Result<Option<Val>, Leave> {
        let Val::Thing(thing) = on else {
            return Ok(None);
        };
        let first = args.first();
        Ok(Some(match (&*thing.kind, name) {
            ("ViewPropertyAnimator", _) => {
                let view = on.part("of").unwrap_or(Val::Null);
                match name {
                    "alpha" | "translationX" | "translationY" | "translationZ" | "scaleX"
                    | "scaleY" | "rotation" | "rotationX" | "rotationY" | "x" | "y" => {
                        set(&view, name, first)
                    }
                    "withStartAction" => {
                        self.call(&first, Args::default())?;
                    }
                    "withEndAction" => {
                        self.put_off(first, None);
                    }
                    "setListener" => {
                        if !first.is_nothing() {
                            self.later_told(&first, "onAnimationEnd", on);
                        }
                    }
                    "setUpdateListener" => {}
                    // What it still had to do is not done any more. Here it was done at once.
                    "cancel" | "start" => return Ok(Some(Val::Unit)),
                    _ => {}
                }
                on.clone()
            }
            ("ValueAnimator", "addUpdateListener") => {
                set_part(thing, "onUpdate", first);
                Val::Unit
            }
            (
                "ValueAnimator" | "AnimatorSet",
                "addListener" | "doOnEnd" | "doOnStart" | "doOnCancel",
            ) => {
                let given = args.named("listener onEnd onStart onCancel onRepeat");
                let who = given.get("onEnd").or(given.get("listener")).cloned();
                match name {
                    "addListener" | "doOnEnd" => {
                        let mut all = on
                            .part("onEnd")
                            .and_then(|all| all.items())
                            .unwrap_or_default();
                        all.extend(who);
                        set_part(thing, "onEnd", Val::list(all));
                    }
                    "doOnStart" => set_part(thing, "onStart", first),
                    _ => {}
                }
                Val::Unit
            }
            ("ValueAnimator", "start") => {
                self.run_animator(on)?;
                Val::Unit
            }
            (
                "AnimatorSet",
                "playTogether" | "playSequentially" | "play" | "with" | "after" | "before",
            ) => {
                let mut all = on
                    .part("all")
                    .and_then(|all| all.items())
                    .unwrap_or_default();
                for one in args.values() {
                    match one.items() {
                        Some(more) if one.part("values").is_none() => all.extend(more),
                        _ => all.push(one),
                    }
                }
                set_part(thing, "all", Val::list(all));
                on.clone()
            }
            ("AnimatorSet", "start") => {
                for one in on
                    .part("all")
                    .and_then(|all| all.items())
                    .unwrap_or_default()
                {
                    self.move_method(&one, "start", &Args::default())?;
                }
                self.ended(on);
                Val::Unit
            }
            ("ValueAnimator" | "AnimatorSet" | "Animation", _) => match name {
                "setFloatValues" | "setIntValues" => {
                    set_part(thing, "values", Val::list(args.values()));
                    Val::Unit
                }
                "cancel"
                | "end"
                | "pause"
                | "resume"
                | "reverse"
                | "removeAllListeners"
                | "removeAllUpdateListeners" => Val::Unit,
                "isRunning" | "isStarted" => Val::Bool(false),
                "getAnimatedValue" => on.part("animatedValue").unwrap_or(Val::Null),
                _ if name.starts_with("set") => on.clone(),
                _ => return Ok(None),
            },
            _ => return Ok(None),
        }))
    }

    pub(crate) fn move_member(&self, on: &Val, name: &str) -> Option<Val> {
        Some(match name {
            "isRunning" | "isStarted" | "isPaused" => Val::Bool(false),
            "animatedValue" => on.part(name).unwrap_or(Val::Float(1.0)),
            "animatedFraction" => Val::Float(1.0),
            _ => on.part(name)?,
        })
    }

    fn run_animator(&mut self, on: &Val) -> Result<(), Leave> {
        let Val::Thing(thing) = on else {
            return Ok(());
        };
        if let Some(who) = on.part("onStart") {
            self.call(&who, Args::of(vec![on.clone()]))?;
        }
        let values = on
            .part("values")
            .and_then(|all| all.items())
            .unwrap_or_default();
        // Something that never ends stays at its beginning.
        let is_endless = on
            .part("repeatCount")
            .and_then(|n| n.int())
            .is_some_and(|n| n < 0);
        let value = if is_endless {
            values.first()
        } else {
            values.last()
        };
        let Some(value) = value.cloned() else {
            return Ok(());
        };
        set_part(thing, "animatedValue", value.clone());
        if let (Some(target), Some(what)) = (on.part("target"), on.part("property")) {
            set(&target, &what.shown(), value);
        }
        if let Some(who) = on.part("onUpdate") {
            self.tell(&who, "onAnimationUpdate", Args::of(vec![on.clone()]))?;
        }
        if !is_endless {
            self.ended(on);
        }
        Ok(())
    }

    fn ended(&mut self, on: &Val) {
        for who in on
            .part("onEnd")
            .and_then(|all| all.items())
            .unwrap_or_default()
        {
            self.later_told(&who, "onAnimationEnd", on);
        }
    }

    /// Tell `who` once everything that goes on now is done.
    fn later_told(&mut self, who: &Val, function: &str, what: &Val) {
        let args = Args::of(vec![what.clone()]);
        let work = match who {
            Val::Object(_) => {
                Val::Reference(std::rc::Rc::new((Some(who.clone()), function.into())))
            }
            _ => who.clone(),
        };
        self.put_off_with(work, None, args, None, 0);
    }
}
