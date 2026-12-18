//! Spoken launch requests: "open / launch / start <app>" (Mesa 16, §26).
//!
//! Pure and synchronous. The Android shim supplies the launcher apps it found
//! with a MAIN + LAUNCHER query for the current user. This module decides
//! whether an utterance is a standalone launch, which installed app it names,
//! and whether that match is exact and unique. It never reads a screen, never
//! calls a planner, never builds a URI or shell command, and never guesses.
//! The matching rules are adapted from the freefall reference (MIT, §26); the
//! code here is written for Mesa.

/// Explicit spoken aliases. Each maps one exact package and wins over labels.
pub const ALIASES: &[(&str, &str)] = &[
    ("twitter", "com.twitter.android"),
    ("x", "com.twitter.android"),
];

/// Lead-ins that may precede the verb. Matched ASCII-case-insensitively.
const LEADS: &str = "please|hey mesa|mesa|can you|could you|will you";
/// Courtesy words that may end a request.
const COURTESY: &str = "please|thanks|thank you";
/// Separators between a launch and the rest of a compound request.
const SPLITS: [&str; 6] = [
    " and then ",
    ", and then ",
    " then ",
    ", then ",
    " and ",
    ", ",
];
/// Words that make an app name a task rather than a name.
const TASK_WORDS: &str = "and then in into on onto to with for from at about after before";
const TASK_WORDS_MORE: &str = "until so that if how what why when where which it this";
/// A name that starts with one of these is a phrase, not an app.
const ARTICLES: &str = "a an some this that";
/// Negation anywhere in a launch request refuses it.
const NEGATIONS: &str = "not no never without cannot nothing don't doesn't didn't won't can't";
/// Longest accepted app name, in characters and in words.
const MAX_NAME_CHARS: usize = 60;
const MAX_NAME_WORDS: usize = 6;

/// What an utterance asks for, before any app is looked up.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LaunchRequest {
    /// Not a launch. Ordinary chat or another route takes it.
    NotLaunch,
    /// A standalone launch. `whole` is the text after the verb, `app` is the
    /// name with articles and "app" removed, and `rest` is the part of a
    /// compound request that follows the launch, kept intact.
    Launch {
        whole: String,
        app: String,
        rest: Option<String>,
    },
    /// It looks like a launch but is not safe to run. Nothing is opened.
    Refused(Refusal),
}

/// Why a launch-shaped request was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refusal {
    Negated,
    Quoted,
    Question,
    Uncertain,
}

/// One app from the shim's launcher query. `label` is the label in the device
/// language. `other_labels` holds any other known labels for the app.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstalledApp {
    pub package: String,
    pub label: String,
    pub other_labels: Vec<String>,
    /// A MAIN + LAUNCHER activity exists for this package.
    pub launchable: bool,
    /// The package is not disabled for this user.
    pub enabled: bool,
}

/// How a spoken name matched the installed apps.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Resolution {
    /// Exactly one usable app. The index points into the slice passed in.
    Unique(usize),
    /// Several usable apps match equally. Ask which one.
    Ambiguous(Vec<usize>),
    /// Nothing matches exactly.
    NotInstalled,
    /// The only exact match is disabled or has no launcher.
    Disabled(usize),
}

/// The decision for one utterance, ready for the shim to act on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Planned {
    /// Not a launch.
    NotLaunch,
    /// A launch-shaped request that is not safe to run.
    Refused(Refusal),
    /// Send the launcher intent for `package` once. `rest` is kept for the
    /// rest of a compound request.
    Launch {
        package: String,
        rest: Option<String>,
    },
    /// Duplicate matches. Ask the user which one, using these choices.
    Choose(Vec<String>),
    /// No exact app with this name is installed.
    Missing(String),
    /// The exact app exists but is disabled or cannot be launched.
    Disabled(String),
}

/// Result of asking Android to start the launcher intent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Dispatch {
    /// The intent was handed to the system.
    Sent,
    /// The system blocked the start (for example a background start rule).
    Blocked,
    /// Starting failed for another reason.
    Error,
}

/// What may be said after a launch. Dispatch alone is never success.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    /// The target package is in the foreground.
    Verified,
    /// The intent was sent, but the target is not confirmed in front.
    Dispatched,
    /// Blocked: offer one user action, "Open <app>".
    OfferOpen,
    /// The start failed. Nothing is retried.
    Failed,
}

/// Decide what an utterance asks for, before any app is looked up.
pub fn parse_launch(utterance: &str) -> LaunchRequest {
    let text = normalize(utterance);
    let body = strip_tail(strip_leads(&text));
    let Some(rest) = verb_rest(body) else {
        return LaunchRequest::NotLaunch;
    };
    if rest.is_empty() {
        return LaunchRequest::NotLaunch;
    }
    if has_word(rest, NEGATIONS) {
        return LaunchRequest::Refused(Refusal::Negated);
    }
    if rest.contains('?') {
        return LaunchRequest::Refused(Refusal::Question);
    }
    if has_quote(rest) {
        return LaunchRequest::Refused(Refusal::Quoted);
    }
    let (app_text, tail) = split_compound(rest);
    let Some(app) = clean_name(app_text) else {
        return LaunchRequest::Refused(Refusal::Uncertain);
    };
    LaunchRequest::Launch {
        whole: rest.trim().to_string(),
        app,
        rest: tail.map(str::to_string),
    }
}

/// Decide the whole action for one utterance against the installed apps.
pub fn plan(utterance: &str, apps: &[InstalledApp]) -> Planned {
    let (whole, app, rest) = match parse_launch(utterance) {
        LaunchRequest::NotLaunch => return Planned::NotLaunch,
        LaunchRequest::Refused(reason) => return Planned::Refused(reason),
        LaunchRequest::Launch { whole, app, rest } => (whole, app, rest),
    };
    // An exact whole-phrase match wins, so "Tom and Jerry" or "The Guardian"
    // are not cut short by the article or compound rules.
    if let Resolution::Unique(index) = resolve(&whole, apps) {
        let package = apps[index].package.clone();
        return Planned::Launch {
            package,
            rest: None,
        };
    }
    match resolve(&app, apps) {
        Resolution::Unique(index) => Planned::Launch {
            package: apps[index].package.clone(),
            rest,
        },
        Resolution::Ambiguous(ids) => Planned::Choose(choices(apps, &ids)),
        Resolution::NotInstalled => Planned::Missing(app),
        Resolution::Disabled(index) => Planned::Disabled(apps[index].label.clone()),
    }
}

/// Match a spoken name against the installed apps.
///
/// An explicit alias comes first. Otherwise an identity match (package or
/// label) is preferred over a localized label, and only one usable app at the
/// deciding level counts. There is no substring or partial matching.
pub fn resolve(name: &str, apps: &[InstalledApp]) -> Resolution {
    let query = norm(name);
    if let Some(&(_, package)) = ALIASES.iter().find(|(alias, _)| *alias == query) {
        return match apps.iter().position(|app| app.package == package) {
            Some(index) if usable(&apps[index]) => Resolution::Unique(index),
            Some(index) => Resolution::Disabled(index),
            None => Resolution::NotInstalled,
        };
    }
    let identity = matching(apps, |app| {
        norm(&app.package) == query || norm(&app.label) == query
    });
    let candidates = if identity.is_empty() {
        matching(apps, |app| {
            app.other_labels.iter().any(|label| norm(label) == query)
        })
    } else {
        identity
    };
    if candidates.is_empty() {
        return Resolution::NotInstalled;
    }
    let usable_ids: Vec<usize> = candidates
        .iter()
        .copied()
        .filter(|&index| usable(&apps[index]))
        .collect();
    match usable_ids.len() {
        0 => Resolution::Disabled(candidates[0]),
        1 => Resolution::Unique(usable_ids[0]),
        _ => Resolution::Ambiguous(usable_ids),
    }
}

/// Whether `package` is still launchable. Call this on a fresh query right
/// before the intent is sent, not on a list kept from earlier.
pub fn still_launchable(package: &str, apps: &[InstalledApp]) -> bool {
    apps.iter().any(|app| app.package == package && usable(app))
}

/// The user-facing sentence for a planned decision, or `None` when the
/// decision needs no sentence (a launch, or not a launch at all).
pub fn explain(planned: &Planned) -> Option<String> {
    match planned {
        Planned::NotLaunch | Planned::Launch { .. } => None,
        Planned::Refused(reason) => Some(refusal_text(*reason).to_string()),
        Planned::Choose(names) => Some(format!("Which one do you mean: {}?", names.join(" or "))),
        Planned::Missing(name) => Some(format!("I can't find an app called {name} on this phone.")),
        Planned::Disabled(label) => Some(format!("{label} is turned off, so I can't open it.")),
    }
}

/// The verdict for a launch, from what Android reported and the foreground
/// app read afterwards. Only a foreground match is `Verified`.
pub fn verdict(dispatch: Dispatch, foreground: Option<&str>, package: &str) -> Verdict {
    match dispatch {
        Dispatch::Sent if foreground == Some(package) => Verdict::Verified,
        Dispatch::Sent => Verdict::Dispatched,
        Dispatch::Blocked => Verdict::OfferOpen,
        Dispatch::Error => Verdict::Failed,
    }
}

/// The sentence for a verdict. It never claims success from dispatch alone.
pub fn verdict_text(verdict: Verdict, label: &str) -> String {
    match verdict {
        Verdict::Verified => format!("Opened {label}."),
        Verdict::Dispatched => {
            format!("Sent the open request to {label}, but I can't confirm it is in front.")
        }
        Verdict::OfferOpen => {
            format!("Android blocked opening {label}. Tap Open {label} to try once.")
        }
        Verdict::Failed => format!("I couldn't open {label}. I didn't try again."),
    }
}

fn usable(app: &InstalledApp) -> bool {
    app.launchable && app.enabled
}

fn refusal_text(reason: Refusal) -> &'static str {
    match reason {
        Refusal::Negated => "I only open an app for a clear request, so I didn't open anything.",
        Refusal::Quoted => "Quoted text isn't an app name, so I didn't open anything.",
        Refusal::Question => "That reads as a question, so I didn't open anything.",
        Refusal::Uncertain => "I'm not sure which app you mean, so I didn't open anything.",
    }
}

fn matching(apps: &[InstalledApp], pred: impl Fn(&InstalledApp) -> bool) -> Vec<usize> {
    apps.iter()
        .enumerate()
        .filter(|(_, app)| pred(app))
        .map(|(index, _)| index)
        .collect()
}

/// Choice labels for a duplicate. A label shared by two choices carries the
/// package too, so the user can tell them apart.
fn choices(apps: &[InstalledApp], ids: &[usize]) -> Vec<String> {
    ids.iter()
        .map(|&index| {
            let app = &apps[index];
            let clash = ids
                .iter()
                .any(|&other| other != index && apps[other].label == app.label);
            if clash {
                format!("{} ({})", app.label, app.package)
            } else {
                app.label.clone()
            }
        })
        .collect()
}

/// Collapse whitespace and fold typographic apostrophes, so one form is matched.
fn normalize(utterance: &str) -> String {
    let folded = utterance.replace('\u{2019}', "'");
    folded.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Whitespace-collapsed, lowercase form used for name comparison.
fn norm(text: &str) -> String {
    let joined = text.split_whitespace().collect::<Vec<_>>().join(" ");
    joined.to_lowercase()
}

/// `text` with the first launch verb removed, or `None` when the first word is
/// not one of the verbs. The verb must be first, so a sentence that merely
/// contains "open" is never a launch.
fn verb_rest(text: &str) -> Option<&str> {
    let (first, rest) = text.split_once(' ').unwrap_or((text, ""));
    let is_verb = ["open", "launch", "start"]
        .iter()
        .any(|verb| first.eq_ignore_ascii_case(verb));
    is_verb.then_some(rest.trim_start())
}

/// Remove leading courtesy and address, repeatedly, so "please", "hey Mesa,"
/// and "can you" in any order are all dropped.
fn strip_leads(mut text: &str) -> &str {
    loop {
        let next = LEADS.split('|').find_map(|lead| strip_word_ci(text, lead));
        match next {
            Some(rest) => text = rest.trim_start_matches([' ', ',']),
            None => return text,
        }
    }
}

/// Remove trailing punctuation and courtesy words, repeatedly.
fn strip_tail(text: &str) -> &str {
    let mut current = text;
    loop {
        let trimmed = current.trim_end_matches(['.', '!', ',', ' ']);
        let next = COURTESY
            .split('|')
            .find_map(|word| strip_suffix_word_ci(trimmed, word))
            .unwrap_or(trimmed);
        if next.len() == current.len() {
            return next;
        }
        current = next;
    }
}

/// Split a compound request at the first separator. The launch part comes
/// first, and the rest is returned untouched when a separator was found.
fn split_compound(rest: &str) -> (&str, Option<&str>) {
    let lower = rest.to_ascii_lowercase();
    let cut = SPLITS
        .iter()
        .filter_map(|split| lower.find(split).map(|at| (at, split.len())))
        .min_by_key(|&(at, _)| at);
    match cut {
        Some((at, len)) => {
            let tail = rest[at + len..].trim();
            let tail = (!tail.is_empty()).then_some(tail);
            (rest[..at].trim_end(), tail)
        }
        None => (rest, None),
    }
}

/// Turn the text before a separator into an app name, or `None` when it is
/// not a plausible name: empty, too long, starts with an article, contains a
/// task word, or contains a character a name does not use.
fn clean_name(text: &str) -> Option<String> {
    let mut name = text.trim();
    for article in ["the", "my"] {
        if let Some(rest) = strip_word_ci(name, article) {
            name = rest.trim_start();
            break;
        }
    }
    name = strip_suffix_word_ci(name, "application")
        .or_else(|| strip_suffix_word_ci(name, "app"))
        .unwrap_or(name)
        .trim();
    let words: Vec<&str> = name.split_whitespace().collect();
    if words.is_empty() || words.len() > MAX_NAME_WORDS {
        return None;
    }
    if name.chars().count() > MAX_NAME_CHARS {
        return None;
    }
    if in_list(words[0], ARTICLES) {
        return None;
    }
    if words
        .iter()
        .any(|word| in_list(word, TASK_WORDS) || in_list(word, TASK_WORDS_MORE))
    {
        return None;
    }
    if !name.chars().all(is_name_char) {
        return None;
    }
    Some(name.to_string())
}

fn is_name_char(c: char) -> bool {
    c.is_alphanumeric() || " &+-.'".contains(c)
}

/// Whether any word of `text` is in the space-separated `list`.
fn has_word(text: &str, list: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    lower
        .split(|c: char| !(c.is_alphanumeric() || c == '\''))
        .any(|token| in_list(token, list))
}

fn in_list(word: &str, list: &str) -> bool {
    list.split(' ').any(|item| item.eq_ignore_ascii_case(word))
}

/// Whether `text` holds a quotation mark. A straight or typographic double
/// quote always counts. An apostrophe counts only when it does not sit inside
/// a word, so "Lowe's" is a name and "'Twitter'" is quoted.
fn has_quote(text: &str) -> bool {
    let chars: Vec<char> = text.chars().collect();
    chars.iter().enumerate().any(|(at, &c)| match c {
        '"' | '\u{201C}' | '\u{201D}' | '\u{00AB}' | '\u{00BB}' => true,
        '\'' | '\u{2018}' => {
            let before = at.checked_sub(1).and_then(|prev| chars.get(prev));
            let after = chars.get(at + 1);
            let inside_word = before.is_some_and(|b| b.is_alphanumeric())
                && after.is_some_and(|a| a.is_alphanumeric());
            !inside_word
        }
        _ => false,
    })
}

/// Strip `word` from the start of `text`, ASCII-case-insensitively. The word
/// must end at a space, a comma or the end of the text.
fn strip_word_ci<'a>(text: &'a str, word: &str) -> Option<&'a str> {
    let head = text.get(..word.len())?;
    if !head.eq_ignore_ascii_case(word) {
        return None;
    }
    let rest = text.get(word.len()..)?;
    if rest.is_empty() || rest.starts_with([' ', ',']) {
        Some(rest)
    } else {
        None
    }
}

/// Strip `word` from the end of `text`, ASCII-case-insensitively. The word must
/// start a new word: at the start of the text, or after a space or comma.
fn strip_suffix_word_ci<'a>(text: &'a str, word: &str) -> Option<&'a str> {
    let cut = text.len().checked_sub(word.len())?;
    let tail = text.get(cut..)?;
    if !tail.eq_ignore_ascii_case(word) {
        return None;
    }
    let head = text.get(..cut)?;
    if head.is_empty() || head.ends_with([' ', ',']) {
        Some(head.trim_end_matches([' ', ',']))
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn app(package: &str, label: &str) -> InstalledApp {
        InstalledApp {
            package: package.to_string(),
            label: label.to_string(),
            other_labels: Vec::new(),
            launchable: true,
            enabled: true,
        }
    }

    fn launch(whole: &str, app: &str, rest: Option<&str>) -> LaunchRequest {
        LaunchRequest::Launch {
            whole: whole.to_string(),
            app: app.to_string(),
            rest: rest.map(str::to_string),
        }
    }

    fn app_of(utterance: &str) -> String {
        match parse_launch(utterance) {
            LaunchRequest::Launch { app, .. } => app,
            other => panic!("{utterance:?} should be a launch, got {other:?}"),
        }
    }

    #[test]
    fn standalone_verbs_are_launches() {
        assert_eq!(
            parse_launch("Open Twitter"),
            launch("Twitter", "Twitter", None)
        );
        assert_eq!(app_of("launch Twitter"), "Twitter");
        assert_eq!(app_of("start Twitter"), "Twitter");
    }

    #[test]
    fn courtesy_and_punctuation_are_dropped() {
        assert_eq!(app_of("Please open Twitter."), "Twitter");
        assert_eq!(app_of("Hey Mesa, launch Twitter, thanks!"), "Twitter");
        assert_eq!(app_of("can you open   Twitter please"), "Twitter");
        assert_eq!(app_of("  OPEN   twitter !  "), "twitter");
    }

    #[test]
    fn multiword_names_and_articles() {
        assert_eq!(app_of("start Google Play Store"), "Google Play Store");
        assert_eq!(
            app_of("launch the Google Play Store app"),
            "Google Play Store"
        );
        assert_eq!(app_of("open Lowe's"), "Lowe's");
    }

    #[test]
    fn compound_requests_keep_the_rest_intact() {
        assert_eq!(
            parse_launch("Open Twitter and show me Search"),
            launch(
                "Twitter and show me Search",
                "Twitter",
                Some("show me Search")
            )
        );
        match parse_launch("open Twitter then search for cats") {
            LaunchRequest::Launch { app, rest, .. } => {
                assert_eq!(app, "Twitter");
                assert_eq!(rest.as_deref(), Some("search for cats"));
            }
            other => panic!("expected a launch, got {other:?}"),
        }
    }

    #[test]
    fn non_launches_go_to_chat() {
        for text in [
            "Open",
            "How do I open Twitter",
            "Tell me about open source",
            "Don't open Twitter",
            "",
        ] {
            assert_eq!(parse_launch(text), LaunchRequest::NotLaunch, "{text:?}");
        }
    }

    #[test]
    fn negation_quotes_questions_and_tasks_are_refused() {
        assert_eq!(
            parse_launch("Open Twitter, don't post"),
            LaunchRequest::Refused(Refusal::Negated)
        );
        assert_eq!(
            parse_launch("Open 'Twitter'"),
            LaunchRequest::Refused(Refusal::Quoted)
        );
        assert_eq!(
            parse_launch("Open \"Twitter\""),
            LaunchRequest::Refused(Refusal::Quoted)
        );
        assert_eq!(
            parse_launch("Open Twitter?"),
            LaunchRequest::Refused(Refusal::Question)
        );
        assert_eq!(
            parse_launch("Open a timer"),
            LaunchRequest::Refused(Refusal::Uncertain)
        );
        assert_eq!(
            parse_launch("Open Settings to turn on dark mode"),
            LaunchRequest::Refused(Refusal::Uncertain)
        );
    }

    fn sample_apps() -> Vec<InstalledApp> {
        let mut maps = app("com.example.maps", "Maps");
        maps.other_labels = vec!["خرائط".to_string()];
        vec![app("com.twitter.android", "Twitter"), maps]
    }

    #[test]
    fn alias_x_maps_to_the_twitter_launcher() {
        let apps = sample_apps();
        assert_eq!(resolve("X", &apps), Resolution::Unique(0));
        assert_eq!(resolve("twitter", &apps), Resolution::Unique(0));
    }

    #[test]
    fn disabled_or_missing_alias_is_explained_not_guessed() {
        let mut twitter = app("com.twitter.android", "Twitter");
        twitter.enabled = false;
        assert_eq!(resolve("X", &[twitter]), Resolution::Disabled(0));
        assert_eq!(
            resolve("X", &[app("com.x.other", "X")]),
            Resolution::NotInstalled
        );
    }

    #[test]
    fn localized_label_matches_only_without_an_identity_match() {
        let apps = sample_apps();
        assert_eq!(resolve("خرائط", &apps), Resolution::Unique(1));
        let mut keep = app("com.example.keep", "Keep");
        keep.other_labels = vec!["Notes".to_string()];
        let both = vec![app("com.example.notes", "Notes"), keep];
        assert_eq!(resolve("Notes", &both), Resolution::Unique(0));
    }

    #[test]
    fn duplicates_are_ambiguous_and_disabled_copies_do_not_count() {
        let apps = vec![app("a.one", "Notes"), app("b.two", "Notes")];
        assert_eq!(resolve("notes", &apps), Resolution::Ambiguous(vec![0, 1]));
        let mut off = app("b.two", "Notes");
        off.enabled = false;
        let one_usable = vec![app("a.one", "Notes"), off];
        assert_eq!(resolve("notes", &one_usable), Resolution::Unique(0));
    }

    #[test]
    fn partial_and_substring_names_do_not_match() {
        assert_eq!(resolve("Twit", &sample_apps()), Resolution::NotInstalled);
        let maps = [app("g.maps", "Google Maps")];
        assert_eq!(resolve("Google", &maps), Resolution::NotInstalled);
        assert_eq!(resolve("maps", &maps), Resolution::NotInstalled);
        assert_eq!(resolve("  GOOGLE   maps ", &maps), Resolution::Unique(0));
    }

    #[test]
    fn plan_opens_once_and_keeps_the_rest() {
        assert_eq!(
            plan("Open Twitter and show me Search", &sample_apps()),
            Planned::Launch {
                package: "com.twitter.android".to_string(),
                rest: Some("show me Search".to_string()),
            }
        );
    }

    #[test]
    fn exact_phrase_beats_the_compound_split() {
        let apps = vec![app("com.tom.jerry", "Tom and Jerry")];
        assert_eq!(
            plan("open Tom and Jerry", &apps),
            Planned::Launch {
                package: "com.tom.jerry".to_string(),
                rest: None,
            }
        );
    }

    #[test]
    fn missing_disabled_and_duplicate_apps_are_explained() {
        let apps = sample_apps();
        let missing = plan("open Instagram", &apps);
        assert_eq!(missing, Planned::Missing("Instagram".to_string()));
        assert_eq!(
            explain(&missing).as_deref(),
            Some("I can't find an app called Instagram on this phone.")
        );
        let dupes = vec![app("a.one", "Notes"), app("b.two", "Notes")];
        let choose = plan("open Notes", &dupes);
        let expected = vec!["Notes (a.one)".to_string(), "Notes (b.two)".to_string()];
        assert_eq!(choose, Planned::Choose(expected));
        assert!(explain(&choose).is_some_and(|text| text.starts_with("Which one")));
        let mut off = app("com.example.off", "Clock");
        off.enabled = false;
        assert_eq!(
            plan("open Clock", &[off]),
            Planned::Disabled("Clock".to_string())
        );
    }

    #[test]
    fn refusals_and_chat_produce_no_launch() {
        let apps = sample_apps();
        assert_eq!(
            plan("open Twitter?", &apps),
            Planned::Refused(Refusal::Question)
        );
        assert_eq!(plan("how do I open Twitter", &apps), Planned::NotLaunch);
        assert!(explain(&Planned::NotLaunch).is_none());
    }

    #[test]
    fn revalidation_sees_uninstalled_apps() {
        let mut apps = sample_apps();
        assert!(still_launchable("com.twitter.android", &apps));
        apps.retain(|app| app.package != "com.twitter.android");
        assert!(!still_launchable("com.twitter.android", &apps));
    }

    #[test]
    fn dispatch_is_never_success_on_its_own() {
        let pkg = "com.twitter.android";
        assert_eq!(verdict(Dispatch::Sent, Some(pkg), pkg), Verdict::Verified);
        assert_eq!(verdict(Dispatch::Sent, None, pkg), Verdict::Dispatched);
        assert_eq!(
            verdict(Dispatch::Sent, Some("com.other"), pkg),
            Verdict::Dispatched
        );
        assert_eq!(verdict(Dispatch::Blocked, None, pkg), Verdict::OfferOpen);
        assert_eq!(verdict(Dispatch::Error, None, pkg), Verdict::Failed);
        assert_eq!(
            verdict_text(Verdict::Dispatched, "Twitter"),
            "Sent the open request to Twitter, but I can't confirm it is in front."
        );
    }
}
