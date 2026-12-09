//! Automatic advancement of the CLIs' non-destructive initial prompts.
//!
//! Only default options are confirmed (theme, login method, continue). No
//! credential or token is ever typed here — the user's confirmation code is
//! sent explicitly by [`crate::harness::login`].

use mesa_proto::HarnessId;

/// One auto-advance rule. Any lowercase needle in the recent output fires it.
pub struct PromptRule {
    pub needles: &'static [&'static str],
    pub reply: &'static [u8],
}

/// Rules for the initial, safe-to-confirm prompts of each hosted CLI.
pub fn rules_for(id: HarnessId) -> &'static [PromptRule] {
    match id {
        HarnessId::Agy => &[PromptRule {
            needles: &["select login method", "google oauth"],
            reply: b"\r",
        }],
        HarnessId::Claude => &[
            PromptRule {
                needles: &["choose the text style", "dark mode"],
                reply: b"\r",
            },
            PromptRule {
                needles: &["select login method", "claude account with subscription"],
                reply: b"\r",
            },
            PromptRule {
                needles: &["press enter to continue"],
                reply: b"\r",
            },
        ],
    }
}

const TAIL_LIMIT: usize = 4 * 1024;

/// Fires each prompt rule at most once per login session.
pub struct PromptAdvancer {
    rules: &'static [PromptRule],
    fired: Vec<bool>,
    tail: String,
}

impl PromptAdvancer {
    pub fn new(id: HarnessId) -> Self {
        let rules = rules_for(id);
        Self {
            rules,
            fired: vec![false; rules.len()],
            tail: String::new(),
        }
    }

    /// Feed newly cleaned output and return the replies to type into the PTY.
    pub fn push(&mut self, clean: &str) -> Vec<&'static [u8]> {
        self.tail.push_str(&clean.to_lowercase());
        if self.tail.len() > TAIL_LIMIT {
            let mut cut = self.tail.len() - TAIL_LIMIT;
            while !self.tail.is_char_boundary(cut) {
                cut += 1;
            }
            self.tail.drain(..cut);
        }
        let mut replies = Vec::new();
        for (index, rule) in self.rules.iter().enumerate() {
            if self.fired[index] {
                continue;
            }
            if rule.needles.iter().any(|needle| self.tail.contains(needle)) {
                self.fired[index] = true;
                replies.push(rule.reply);
                self.tail.clear();
            }
        }
        replies
    }
}

#[cfg(test)]
mod tests {
    use mesa_proto::HarnessId;

    use super::PromptAdvancer;

    const ENTER: &[u8] = b"\r";

    #[test]
    fn agy_login_prompt_fires_once() {
        let mut advancer = PromptAdvancer::new(HarnessId::Agy);
        let prompt = "Select login method:\n> 1. Google OAuth";
        assert_eq!(advancer.push(prompt), vec![ENTER]);
        assert!(advancer.push(prompt).is_empty());
    }

    #[test]
    fn split_needle_still_fires() {
        let mut advancer = PromptAdvancer::new(HarnessId::Agy);
        assert!(advancer.push("Select login meth").is_empty());
        assert_eq!(advancer.push("od:\n> 1. Google OAuth"), vec![ENTER]);
    }

    #[test]
    fn claude_theme_and_login_prompts_each_fire_once() {
        let mut advancer = PromptAdvancer::new(HarnessId::Claude);
        let theme = "? Choose the text style\n> Dark mode";
        let login = "Select login method:\n> 1. Claude account with subscription";
        assert_eq!(advancer.push(theme), vec![ENTER]);
        assert!(advancer.push(theme).is_empty());
        assert_eq!(advancer.push(login), vec![ENTER]);
        assert!(advancer.push(login).is_empty());
    }

    #[test]
    fn claude_continue_prompt_fires_once() {
        let mut advancer = PromptAdvancer::new(HarnessId::Claude);
        assert_eq!(advancer.push("Press Enter to continue"), vec![ENTER]);
        assert!(advancer.push("Press Enter to continue").is_empty());
    }

    #[test]
    fn unrelated_output_fires_nothing() {
        let mut advancer = PromptAdvancer::new(HarnessId::Claude);
        assert!(advancer.push("npm install complete\n$ ").is_empty());
    }
}
