//! One command-line assistant: its sign-in step by step, and then what it may do.

use dioxus::prelude::*;
use mesa_proto::{
    format_harness_model_label, ClientBody, HarnessId, HarnessInfo, HarnessKey, HarnessOp,
    HarnessState, LoginStep, DEEPSEEK_DEFAULT_BASE_URL,
};

use crate::bridge;
use crate::model::AppModel;
use crate::ui::kit::icons::{Icon, IconName};
use crate::ui::kit::parts::{Group, GroupNote, Row, RowEnd, RowTone};
use crate::ui::kit::Tile;
use crate::ui::shell::nav::{CliPart, MenuRoute, Nav};

/// What a CLI may do, from the least to the most, like [`HarnessId::permission_modes`].
const RIGHTS: [(&str, &str); 3] = [
    ("Only plan", "It reads and thinks, and changes nothing"),
    ("Change files", "It reads and changes files by itself"),
    ("Everything", "It also runs commands without asking"),
];
/// Without a choice, the engine lets a CLI work alone in a chat.
const OWN_RIGHTS: (&str, &str) = ("CLI default", "Everything, without asking");
/// Signs in front of the chosen row in the menus of the CLIs.
const MARKERS: [char; 6] = ['>', '❯', '›', '▸', '▶', '→'];

fn send(id: HarnessId, op: HarnessOp) {
    bridge::send_body(ClientBody::HarnessCommand { harness: id, op });
}

/// Its version and its state, in a few words.
pub fn about(info: &HarnessInfo) -> String {
    let state = match info.state {
        HarnessState::NotInstalled => "not installed",
        HarnessState::Installing if info.installed => "updating",
        HarnessState::Installing => "installing",
        HarnessState::SignedOut => "not signed in",
        HarnessState::SigningIn if info.question.is_empty() => "signing in",
        HarnessState::SigningIn => "one question",
        HarnessState::Ready => "signed in",
        HarnessState::Unverified => "sign-in not confirmed",
        HarnessState::Error => "something went wrong",
    };
    if info.version.is_empty() {
        let (first, rest) = state.split_at(1);
        return first.to_uppercase() + rest;
    }
    format!("Version {} · {state}", info.version)
}

/// Which of [`RIGHTS`] is chosen.
fn rights_of(info: &HarnessInfo) -> (&'static str, &'static str) {
    let modes = info.id.permission_modes().iter();
    let chosen = modes
        .zip(RIGHTS)
        .find(|(mode, _)| **mode == info.permission_mode);
    chosen.map_or(OWN_RIGHTS, |(_, rights)| rights)
}

/// The name of a model. Short ones as `opus` have no other.
fn model_name(info: &HarnessInfo, slug: &str) -> String {
    if matches!(slug, "" | "default") {
        return "CLI default".to_owned();
    }
    let name = format_harness_model_label(&info.discovered_models, slug);
    let mut letters = name.chars();
    match letters.next() {
        Some(first) if name == slug => first.to_uppercase().chain(letters).collect(),
        _ => name,
    }
}

#[component]
pub fn CliPage(app: Signal<AppModel>, id: HarnessId, part: CliPart) -> Element {
    let blank = || HarnessInfo {
        id,
        ..HarnessInfo::default()
    };
    let info = app.read().harnesses.get(&id).cloned().unwrap_or_else(blank);
    rsx! {
        div { class: "page settings-sheet",
            match part {
                CliPart::Home => rsx! { CliHome { app, info } },
                CliPart::Rights => rsx! { RightsList { info } },
                CliPart::Model => rsx! { ModelList { info } },
                CliPart::Log => rsx! { SetupLog { app, id } },
            }
        }
    }
}

#[component]
fn CliHome(app: Signal<AppModel>, info: HarnessInfo) -> Element {
    let id = info.id;
    // The page looks by itself. There is no button for it.
    use_hook(move || send(id, HarnessOp::Refresh));
    let signing_in = info.state == HarnessState::SigningIn;
    rsx! {
        div { class: "cli-head",
            Tile { icon: IconName::Terminal }
            div { class: "cli-name",
                strong { "{id.name()}" }
                small { "{about(&info)}" }
            }
            if info.state == HarnessState::Ready {
                span { class: "cli-mark", Icon { name: IconName::Check, size: 18 } }
            } else if info.state == HarnessState::Installing {
                Icon { name: IconName::Spinner, size: 22, class: "icon-spin" }
            }
        }
        if signing_in {
            SignIn { info }
        } else {
            CliStart { app, info: info.clone() }
            if info.installed {
                CliRows { info }
            }
        }
    }
}

/// What has to be done before it can be used.
#[component]
fn CliStart(app: Signal<AppModel>, info: HarnessInfo) -> Element {
    let id = info.id;
    let failed = info.state == HarnessState::Error;
    let ready = info.state == HarnessState::Ready;
    if info.state == HarnessState::Installing {
        let log = app.read();
        let last = log.harness_log.iter().rfind(|line| line.id == id);
        let last = last.map_or(info.message.as_str(), |line| line.line.as_str());
        return rsx! { GroupNote { text: last.to_owned() } };
    }
    rsx! {
        if !ready && !info.message.is_empty() {
            GroupNote { text: info.message.clone() }
        }
        if !info.installed || failed {
            if !info.installed && !failed {
                if id == HarnessId::Codex {
                    GroupNote { text: "OpenAI's Codex, with your ChatGPT plan.".to_owned() }
                }
                GroupNote { text: "It runs in Mesa's Ubuntu and needs up to 500 MB.".to_owned() }
            }
            button {
                class: "btn primary cli-start",
                r#type: "button",
                onclick: move |_| send(id, HarnessOp::Install),
                if info.installed { "Install it again" } else { "Install" }
            }
        }
        if info.installed && !ready && id != HarnessId::Deepseek {
            button {
                class: "btn primary cli-start",
                r#type: "button",
                onclick: move |_| send(id, HarnessOp::StartLogin),
                "Sign in with {account(id)}"
            }
        }
        if id == HarnessId::Deepseek {
            DeepSeekKey { saved: ready }
        }
    }
}

/// Whose account it is.
fn account(id: HarnessId) -> &'static str {
    match id {
        HarnessId::Agy => "Google",
        HarnessId::Claude => "Claude",
        HarnessId::Deepseek => "DeepSeek",
        HarnessId::Codex => "ChatGPT",
    }
}

#[component]
fn CliRows(info: HarnessInfo) -> Element {
    let nav = use_context::<Nav>();
    let id = info.id;
    let open = move |part| nav.push(MenuRoute::Cli(id, part));
    let (rights, about_rights) = rights_of(&info);
    let busy = info.state == HarnessState::Installing;
    rsx! {
        Group {
            Row {
                label: "What it may do".to_owned(),
                sub: about_rights.to_owned(),
                value: rights.to_owned(),
                end: RowEnd::Chevron,
                on_tap: move |_| open(CliPart::Rights),
            }
            Row {
                label: "Model".to_owned(),
                sub: "When a chat says Default".to_owned(),
                value: model_name(&info, &info.model_override),
                end: RowEnd::Chevron,
                on_tap: move |_| open(CliPart::Model),
            }
        }
        Group {
            Row {
                label: "Update".to_owned(),
                sub: if info.update_available {
                    "A newer version is there".to_owned()
                } else {
                    "Gets the newest version".to_owned()
                },
                tone: if busy { RowTone::Dim } else { RowTone::Normal },
                on_tap: move |_| send(id, HarnessOp::Update),
            }
            Row {
                label: "Setup log".to_owned(),
                sub: "For when something goes wrong".to_owned(),
                end: RowEnd::Chevron,
                on_tap: move |_| open(CliPart::Log),
            }
            if info.state == HarnessState::Ready {
                Row {
                    label: "Sign out".to_owned(),
                    tone: RowTone::Danger,
                    on_tap: move |_| send(id, HarnessOp::SignOut),
                }
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Turn {
    Done,
    Now,
    Later,
}

/// One step of a sign-in.
#[component]
fn Step(
    number: u8,
    turn: Turn,
    /// Mesa or the CLI does something, and the user waits.
    #[props(default)]
    waits: bool,
    title: String,
    children: Element,
) -> Element {
    let class = match turn {
        Turn::Done => "cli-step done",
        Turn::Now => "cli-step now",
        Turn::Later => "cli-step later",
    };
    rsx! {
        div { class,
            span { class: "cli-number",
                if turn == Turn::Done {
                    Icon { name: IconName::Check, size: 16 }
                } else if waits {
                    Icon { name: IconName::Spinner, size: 18, class: "icon-spin" }
                } else {
                    "{number}"
                }
            }
            div { class: "cli-step-body",
                strong { "{title}" }
                {children}
            }
        }
    }
}

/// Three steps: open the page, bring its code back, wait. Mesa answers what the CLI asks
/// between them, and shows only what it does not know. Some pages need no code: they tell the
/// CLI themselves.
#[component]
fn SignIn(info: HarnessInfo) -> Element {
    let id = info.id;
    let asks = !info.question.is_empty();
    let has_code = id.login_has_code();
    let step = match info.login {
        LoginStep::Starting => LoginStep::Starting,
        // It asks only when it has all it needs from the page, also without a code.
        _ if asks => LoginStep::Checking,
        step => step,
    };
    let turn = |now: bool, done: bool| match (now, done) {
        (true, _) => Turn::Now,
        (_, true) => Turn::Done,
        _ => Turn::Later,
    };
    let opened = matches!(step, LoginStep::Code | LoginStep::Checking);
    let checking = step == LoginStep::Checking;
    let url = info.login_url.clone();
    rsx! {
        div { class: "cli-steps",
            Step {
                number: 1,
                turn: turn(!opened, true),
                waits: step == LoginStep::Starting && !asks,
                title: format!("Sign in with {}", account(id)),
                if step == LoginStep::Starting && asks {
                    Question { id, text: info.question.clone() }
                } else if !opened {
                    p {
                        if step == LoginStep::Starting {
                            "{id.name()} is starting…"
                        } else if !has_code {
                            "Mesa opens {account(id)}'s page. There is nothing to copy."
                        } else {
                            "Mesa opens {account(id)}'s page. At the end it shows a code."
                        }
                    }
                    div { class: "cli-open",
                        button {
                            class: "btn primary",
                            r#type: "button",
                            disabled: url.is_empty(),
                            onclick: move |_| send(id, HarnessOp::OpenLoginUrl),
                            "Open the page"
                        }
                        button {
                            class: "btn",
                            r#type: "button",
                            title: "Copy the address",
                            disabled: url.is_empty(),
                            onclick: move |_| {
                                bridge::copy_text(&url);
                                send(id, HarnessOp::EnterCode);
                            },
                            Icon { name: IconName::Copy, size: 20 }
                        }
                    }
                } else if step == LoginStep::Code {
                    button {
                        class: "cli-again",
                        r#type: "button",
                        onclick: move |_| send(id, HarnessOp::OpenLoginUrl),
                        "Open it again"
                    }
                }
            }
            Step {
                number: 2,
                turn: turn(step == LoginStep::Code, checking),
                waits: step == LoginStep::Code && !has_code,
                title: match (has_code, checking) {
                    (true, true) => "Code sent",
                    (true, false) => "Bring the code back",
                    (false, true) => "Page finished",
                    (false, false) => "Finish it on the page",
                }.to_owned(),
                if step == LoginStep::Code && !has_code {
                    p { "Then come back here. Mesa sees by itself that you are signed in." }
                } else if step == LoginStep::Code {
                    CodeField { id, problem: info.message.clone() }
                } else if checking && asks && has_code {
                    button {
                        class: "cli-again",
                        r#type: "button",
                        onclick: move |_| send(id, HarnessOp::EnterCode),
                        "Enter it again"
                    }
                }
            }
            Step {
                number: 3,
                turn: turn(checking, false),
                waits: checking && !asks,
                title: if checking && asks {
                    format!("{} asks something", id.name())
                } else if checking {
                    "Checking…".to_owned()
                } else {
                    "Ready".to_owned()
                },
                if checking && asks {
                    p { "Mesa answers the usual questions itself. This one it does not know:" }
                    Question { id, text: info.question.clone() }
                }
            }
        }
        button {
            class: "cli-cancel",
            r#type: "button",
            onclick: move |_| send(id, HarnessOp::CancelLogin),
            "Cancel"
        }
    }
}

/// The code of the sign-in page: pasted with one tap, or typed.
#[component]
fn CodeField(id: HarnessId, problem: String) -> Element {
    let mut code = use_signal(String::new);
    let empty = code.read().trim().is_empty();
    let give = move || {
        let typed = code.read().trim().to_owned();
        if typed.is_empty() {
            send(id, HarnessOp::PasteCode);
        } else {
            send(id, HarnessOp::SubmitCode { code: typed });
        }
    };
    rsx! {
        p { "Copy it on {account(id)}'s page, then tap Paste. Mesa sends it by itself." }
        div { class: "cli-code",
            input {
                r#type: "text",
                placeholder: "Code",
                autocomplete: "off",
                autocapitalize: "off",
                spellcheck: "false",
                value: "{code}",
                oninput: move |event| code.set(event.value()),
                onkeydown: move |event| {
                    if event.key() == Key::Enter && !code.peek().trim().is_empty() {
                        give();
                    }
                },
            }
            button {
                class: "btn primary",
                r#type: "button",
                onclick: move |_| give(),
                if empty { "Paste" } else { "Send" }
            }
        }
        if !problem.is_empty() {
            p { class: "cli-problem", role: "alert", "{problem}" }
        }
    }
}

/// Whether the CLI shows a menu, and whether its buttons stand side by side.
fn keys_for(question: &str) -> (bool, bool) {
    let is_menu = question.lines().any(is_chosen);
    let text = question.to_lowercase();
    let sideways = ["←", "→", "tab", "[previous]", "[back]"];
    (is_menu, sideways.iter().any(|sign| text.contains(sign)))
}

fn is_chosen(line: &str) -> bool {
    line.trim_start().starts_with(MARKERS)
}

/// The screen of the CLI, with the keys that it needs.
#[component]
fn Question(id: HarnessId, text: String) -> Element {
    let (is_menu, sideways) = keys_for(&text);
    let key = move |key: HarnessKey, label: &'static str, name: &'static str| {
        rsx! {
            button {
                class: "btn",
                r#type: "button",
                title: name,
                onclick: move |_| send(id, HarnessOp::SendKey(key)),
                "{label}"
            }
        }
    };
    rsx! {
        pre { class: "cli-question",
            for (nth, line) in text.lines().enumerate() {
                span {
                    key: "{nth}",
                    class: if is_chosen(line) { "chosen" },
                    "{line}\n"
                }
            }
        }
        div { class: "cli-keys",
            if is_menu || sideways {
                {key(HarnessKey::Up, "▲", "Up")}
                {key(HarnessKey::Down, "▼", "Down")}
            }
            if sideways {
                {key(HarnessKey::Left, "◀", "Left")}
                {key(HarnessKey::Right, "▶", "Right")}
            }
            {key(HarnessKey::Enter, if is_menu { "Choose" } else { "Enter" }, "Enter")}
        }
    }
}

#[component]
fn RightsList(info: HarnessInfo) -> Element {
    let nav = use_context::<Nav>();
    let id = info.id;
    let modes = [""]
        .into_iter()
        .chain(id.permission_modes().iter().copied());
    let known = id
        .permission_modes()
        .contains(&info.permission_mode.as_str());
    rsx! {
        Group {
            for (mode, (name, about)) in modes.zip([OWN_RIGHTS].into_iter().chain(RIGHTS)) {
                Row {
                    key: "{mode}",
                    label: name.to_owned(),
                    sub: about.to_owned(),
                    end: if mode == info.permission_mode || (mode.is_empty() && !known) {
                        RowEnd::Check
                    } else {
                        RowEnd::None
                    },
                    on_tap: {
                        let model_override = info.model_override.clone();
                        move |_| {
                            send(id, HarnessOp::SetPrefs {
                                permission_mode: mode.to_owned(),
                                model_override: model_override.clone(),
                            });
                            nav.pop_route();
                        }
                    },
                }
            }
        }
    }
}

#[component]
fn ModelList(info: HarnessInfo) -> Element {
    let nav = use_context::<Nav>();
    let mut other = use_signal(String::new);
    let id = info.id;
    let chosen = match info.model_override.trim() {
        "" => "default",
        slug => slug,
    };
    let choose = {
        let permission_mode = info.permission_mode.clone();
        move |slug: &str| {
            let slug = if slug == "default" { "" } else { slug };
            send(
                id,
                HarnessOp::SetPrefs {
                    permission_mode: permission_mode.clone(),
                    model_override: slug.to_owned(),
                },
            );
            nav.pop_route();
        }
    };
    let choose_other = choose.clone();
    rsx! {
        Group {
            for slug in info.picker_models() {
                Row {
                    key: "{slug}",
                    label: model_name(&info, &slug),
                    end: if slug == chosen { RowEnd::Check } else { RowEnd::None },
                    on_tap: {
                        let choose = choose.clone();
                        move |_| choose(&slug)
                    },
                }
            }
        }
        div { class: "cli-code",
            input {
                r#type: "text",
                placeholder: "Another model",
                autocomplete: "off",
                autocapitalize: "off",
                spellcheck: "false",
                value: "{other}",
                oninput: move |event| other.set(event.value()),
            }
            button {
                class: "btn primary",
                r#type: "button",
                disabled: other.read().trim().is_empty(),
                onclick: move |_| choose_other(other.peek().trim()),
                "Use"
            }
        }
    }
}

#[component]
fn SetupLog(app: Signal<AppModel>, id: HarnessId) -> Element {
    let model = app.read();
    let lines = model.harness_log.iter().filter(|line| line.id == id);
    let lines: Vec<&str> = lines.map(|line| line.line.as_str()).collect();
    rsx! {
        if lines.is_empty() {
            p { class: "empty-note", "Nothing yet. It fills when something is installed or signed in." }
        } else {
            pre { class: "cli-log", {lines.join("\n")} }
        }
    }
}

/// The saved key is never shown again, so the field starts empty.
#[component]
fn DeepSeekKey(saved: bool) -> Element {
    let mut key = use_signal(String::new);
    let mut base_url = use_signal(String::new);
    let set = |key: String, base_url: String| {
        send(
            HarnessId::Deepseek,
            HarnessOp::SetDeepseekKey { key, base_url },
        );
    };
    rsx! {
        div { class: "cli-code",
            input {
                r#type: "password",
                autocomplete: "off",
                placeholder: if saved { "A new API key" } else { "DeepSeek API key" },
                value: "{key}",
                oninput: move |event| key.set(event.value()),
            }
            button {
                class: "btn primary",
                r#type: "button",
                // An empty key would remove the saved one.
                disabled: key.read().trim().is_empty(),
                onclick: move |_| {
                    set(key.peek().trim().to_owned(), base_url.peek().trim().to_owned());
                    key.set(String::new());
                },
                "Save"
            }
        }
        div { class: "cli-code",
            input {
                r#type: "text",
                autocomplete: "off",
                autocapitalize: "off",
                spellcheck: "false",
                placeholder: "{DEEPSEEK_DEFAULT_BASE_URL}",
                value: "{base_url}",
                oninput: move |event| base_url.set(event.value()),
            }
        }
        GroupNote { text: "Android's key store keeps the key. The CLI gets it in a file that only it can read.".to_owned() }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_page_says_the_state_in_words() {
        let mut info = HarnessInfo {
            state: HarnessState::SigningIn,
            version: "1.6.3".to_owned(),
            ..HarnessInfo::default()
        };
        assert_eq!(about(&info), "Version 1.6.3 · signing in");
        info.question = "Which one?".to_owned();
        assert_eq!(about(&info), "Version 1.6.3 · one question");
        assert_eq!(about(&HarnessInfo::default()), "Not installed");
    }

    #[test]
    fn rights_and_models_have_names() {
        let info = HarnessInfo {
            id: HarnessId::Claude,
            permission_mode: "bypassPermissions".to_owned(),
            ..HarnessInfo::default()
        };
        assert_eq!(rights_of(&info).0, "Everything");
        assert_eq!(rights_of(&HarnessInfo::default()), OWN_RIGHTS);
        assert_eq!(model_name(&info, ""), "CLI default");
        assert_eq!(model_name(&info, "opus"), "Opus");
    }

    #[test]
    fn a_question_gets_the_keys_it_needs() {
        assert_eq!(keys_for("Keep it:\n> Here\n  There"), (true, false));
        assert_eq!(keys_for("Agree?\n> [Previous]   [Done]"), (true, true));
        assert_eq!(keys_for("Press Enter to retry."), (false, false));
    }
}
