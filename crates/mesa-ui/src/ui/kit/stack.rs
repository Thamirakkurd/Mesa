//! Two visible pages during navigation, one at rest. Parents stay mounted so
//! Back restores the exact scroll position, filter and form state. The outgoing
//! page is inert from the first frame and has no say in the logical route.

use std::cell::RefCell;
use std::rc::Rc;

use dioxus::prelude::*;
use gloo_timers::future::TimeoutFuture;

// Longer than the longest page keyframe. Cleanup also runs if a background
// WebView never delivers animationend.
const SETTLE_MS: u32 = 460;

pub struct Layer<T> {
    pub page: T,
    pub class: &'static str,
    pub active: bool,
}

struct Stack<T> {
    path: Vec<T>,
    exiting: Option<T>,
    generation: u64,
    moving: bool,
}

impl<T: Clone + PartialEq> Stack<T> {
    fn new() -> Self {
        Self {
            path: Vec::new(),
            exiting: None,
            generation: 0,
            moving: false,
        }
    }

    fn navigate(&mut self, path: Vec<T>) {
        if path == self.path {
            return;
        }
        let back = !path.is_empty() && self.path.starts_with(&path);
        self.moving = back || (!self.path.is_empty() && path.starts_with(&self.path));
        self.exiting = if back { self.path.pop() } else { None };
        self.path = path;
        self.generation += 1;
    }

    fn settle(&mut self, generation: u64) {
        if generation == self.generation {
            self.exiting = None;
            self.moving = false;
        }
    }

    fn layers(&self) -> Vec<Layer<T>> {
        let depth = self.path.len();
        let back = self.exiting.is_some();
        self.path
            .iter()
            .chain(&self.exiting)
            .enumerate()
            .map(|(index, page)| {
                let active = index + 1 == depth;
                let class = if index == depth {
                    "stack-exit"
                } else if active && !self.moving {
                    "stack-front"
                } else if active && back {
                    "stack-return"
                } else if active {
                    "stack-open"
                } else if self.moving && !back && index + 2 == depth {
                    "stack-recede"
                } else {
                    "stack-hidden"
                };
                Layer {
                    page: page.clone(),
                    class,
                    active,
                }
            })
            .collect()
    }
}

/// Record route changes synchronously, before Dioxus removes the old page.
/// A second navigation supersedes the first even during a fast double Back.
pub fn use_page_stack<T: Clone + PartialEq + 'static>(path: Vec<T>) -> Vec<Layer<T>> {
    let stack = use_hook(|| Rc::new(RefCell::new(Stack::<T>::new())));
    let mut completed = use_signal(|| 0u64);
    let mut state = stack.borrow_mut();
    state.navigate(path);
    state.settle(completed());
    let generation = state.generation;
    let moving = state.moving;
    use_effect(use_reactive!(|generation| {
        if moving {
            spawn(async move {
                TimeoutFuture::new(SETTLE_MS).await;
                if generation > *completed.peek() {
                    completed.set(generation);
                }
            });
        }
    }));
    state.layers()
}

#[cfg(test)]
mod tests {
    use super::Stack;

    #[test]
    fn push_and_back_animate_both_sides_with_one_active_page() {
        let mut stack = Stack::new();
        stack.navigate(vec!["home"]);
        assert_eq!(stack.layers()[0].class, "stack-front");
        stack.navigate(vec!["home", "settings"]);
        let opening = stack.layers();
        assert_eq!(opening[0].class, "stack-recede");
        assert_eq!(opening[1].class, "stack-open");
        assert!(!opening[0].active && opening[1].active);
        stack.settle(stack.generation);
        assert_eq!(stack.layers()[0].class, "stack-hidden");
        stack.navigate(vec!["home"]);
        let closing = stack.layers();
        assert_eq!(closing[0].class, "stack-return");
        assert_eq!(closing[1].class, "stack-exit");
        assert!(closing[0].active && !closing[1].active);
        stack.settle(stack.generation);
        assert_eq!(stack.layers().len(), 1);
    }

    #[test]
    fn rapid_back_and_forward_cannot_retire_the_new_page() {
        let mut stack = Stack::new();
        stack.navigate(vec![0, 1, 2]);
        stack.navigate(vec![0, 1]);
        let earlier = stack.generation;
        stack.navigate(vec![0]);
        stack.settle(earlier);
        assert_eq!(stack.layers()[1].page, 1);
        stack.navigate(vec![0, 1]);
        let opening = stack.generation;
        stack.navigate(vec![0, 1]);
        assert_eq!(stack.generation, opening);
        assert_eq!(stack.layers().len(), 2);
        assert_eq!(stack.layers()[1].class, "stack-open");
    }

    #[test]
    fn reset_and_review_interruptions_drop_outgoing_content_immediately() {
        let mut stack = Stack::new();
        stack.navigate(vec![0, 1, 2]);
        stack.navigate(vec![0]);
        assert_eq!(stack.layers()[1].page, 2);
        stack.navigate(vec![]);
        assert!(stack.layers().is_empty());
        stack.navigate(vec![0]);
        assert_eq!(stack.layers()[0].class, "stack-front");
    }
}
