//! Linux programs: the page that installs, updates and removes them, the pop-up when an AI needs
//! one that is not there, and the Ubuntu below it all.

use dioxus::prelude::*;
use gloo_timers::future::TimeoutFuture;
use js_sys::Date;
use mesa_proto::{
    ClientBody, DevToolInfo, Program, ProgramAsk, ProgramGroup, ProgramWork, Programs, ProgramsOp,
    UbuntuState,
};

use crate::bridge;
use crate::format::{plain_size, relative_time};
use crate::model::AppModel;
use crate::ui::kit::icons::{Icon, IconName};
use crate::ui::kit::parts::{FieldLabel, Group, GroupNote};
use crate::ui::kit::sheet::Sheet;
use crate::ui::kit::Tile;
use crate::ui::shell::nav::{MenuRoute, Nav, View};
use crate::ui::shell::overlay::Overlay;

/// How long the user has to stop typing before Debian is asked.
const TYPING_MS: u32 = 500;
/// Mesa gets this one by itself, and the newest one is among the programs.
const MESAS_OWN: &str = "ffmpeg";

fn ask(op: ProgramsOp) {
    bridge::send_body(ClientBody::Programs(op));
}

/// Look at how it is, for the page and for the row that leads to it.
pub fn look() {
    ask(ProgramsOp::Look);
}

/// Make a 3D model from this picture of the open project. The page shows how far it is.
pub fn make_shape(app: Signal<AppModel>, nav: Nav, rel: String) {
    let project_id = app.peek().active_project_id.clone().unwrap_or_default();
    ask(ProgramsOp::MakeShape { project_id, rel });
    let mut route = nav.route;
    route.set(vec![MenuRoute::Home, MenuRoute::Programs]);
    nav.select(app, View::Menu);
}

/// "3 installed", for the row in the menu.
pub fn summary(app: &AppModel) -> String {
    match app
        .programs
        .list
        .iter()
        .filter(|one| one.is_there())
        .count()
    {
        0 => String::new(),
        count => format!("{count} installed"),
    }
}

fn room(megabytes: u32) -> String {
    plain_size(u64::from(megabytes) * 1_000_000)
}

fn icon(group: ProgramGroup) -> IconName {
    match group {
        ProgramGroup::Pictures => IconName::Image,
        ProgramGroup::Sound => IconName::Note,
        ProgramGroup::Office => IconName::File,
        ProgramGroup::Making => IconName::Cube,
        ProgramGroup::Maps => IconName::Map,
        ProgramGroup::Other => IconName::Pages,
    }
}

/// What goes on with one program, or with Ubuntu.
#[derive(Clone, PartialEq)]
enum Now {
    Nothing,
    Waits,
    Works(ProgramWork),
}

fn now(all: &Programs, id: &str) -> Now {
    match &all.work {
        Some(work) if work.id == id => Now::Works(work.clone()),
        _ if all.waiting.iter().any(|one| one == id) => Now::Waits,
        _ => Now::Nothing,
    }
}

#[component]
pub fn ProgramsPage(app: Signal<AppModel>, overlay: Signal<Overlay>) -> Element {
    use_hook(|| {
        look();
        bridge::send_body(ClientBody::RefreshDevTools);
    });
    let mut words = use_signal(String::new);
    let all = app.read().programs.clone();
    let tools = app.read().dev_tools.clone();
    let mine = all.list.iter().filter(|one| one.is_there());
    let (count, size) = mine.fold((0, 0), |(count, size), one| (count + 1, size + one.size_mb));
    let title = match count {
        0 => "No programs yet".to_owned(),
        1 => format!("1 program, {}", room(size)),
        _ => format!("{count} programs, {}", room(size)),
    };
    let needle = words.read().trim().to_lowercase();
    rsx! {
        div { class: "page programs-page",
            div { class: "programs-top",
                div { class: "programs-top-text",
                    strong { "{title}" }
                    if all.free_bytes > 0 {
                        span { "{plain_size(all.free_bytes)} are free on the phone" }
                    }
                }
                button {
                    class: "btn program-check",
                    r#type: "button",
                    disabled: all.checking,
                    onclick: move |_| ask(ProgramsOp::CheckUpdates),
                    if all.checking { "Checking…" } else { "Check updates" }
                }
            }
            input {
                class: "menu-filter",
                r#type: "search",
                aria_label: "Find any program",
                placeholder: "Find any program",
                value: "{words}",
                oninput: move |event| {
                    let typed = event.value();
                    words.set(typed.clone());
                    spawn(async move {
                        TimeoutFuture::new(TYPING_MS).await;
                        if *words.peek() == typed {
                            ask(ProgramsOp::Find(typed));
                        }
                    });
                },
            }
            if !all.problem.is_empty() {
                p { class: "kit-note warn", role: "alert", "{all.problem}" }
            }
            if !all.checking && !all.check_note.is_empty() {
                p { class: "kit-note", role: "status", "{all.check_note}" }
            }
            if needle.is_empty() {
                {everything(app, overlay, &all, tools)}
            } else {
                {found(app, overlay, &all, &needle)}
            }
        }
    }
}

fn everything(
    app: Signal<AppModel>,
    overlay: Signal<Overlay>,
    all: &Programs,
    tools: Vec<DevToolInfo>,
) -> Element {
    let is_mine = |one: &&Program| one.is_there() || now(all, &one.id) != Now::Nothing;
    let (mine, others): (Vec<&Program>, Vec<&Program>) = all.list.iter().partition(is_mine);
    let groups = ProgramGroup::ALL.map(|group| {
        let rows = others.iter().filter(|one| one.group == group);
        (group.name(), rows.copied().collect::<Vec<_>>())
    });
    let tools: Vec<DevToolInfo> = tools
        .into_iter()
        .filter(|one| one.id != MESAS_OWN)
        .collect();
    let is_first = mine.is_empty();
    let parts = std::iter::once(("On the phone", mine)).chain(groups);
    rsx! {
        if !all.ubuntu.version.is_empty() {
            Group {
                UbuntuRow { app, overlay, state: all.ubuntu.clone(), now: now(all, ProgramWork::UBUNTU) }
            }
        }
        if is_first {
            GroupNote {
                text: "Real programs of Linux, always the newest ones. The AIs work with them, and ask you when one is missing."
                    .to_owned(),
            }
        }
        for (title , rows) in parts {
            if !rows.is_empty() {
                FieldLabel { text: title.to_owned() }
                Group {
                    for one in rows {
                        ProgramRow {
                            key: "{one.id}",
                            app,
                            overlay,
                            program: one.clone(),
                            now: now(all, &one.id),
                        }
                    }
                }
            }
        }
        if !tools.is_empty() {
            FieldLabel { text: "For code".to_owned() }
            Group {
                for tool in tools {
                    ToolRow { key: "{tool.id}", tool }
                }
            }
        }
    }
}

/// A Debian hit can name a catalog entry by its package (e.g. mesa-bob).
/// Show the catalog row with its installed version and current actions.
fn search_results<'a>(all: &'a Programs, needle: &str) -> (Vec<&'a Program>, Vec<&'a Program>) {
    let fits = |one: &&Program| {
        let text = format!("{} {} {}", one.id, one.name, one.about);
        text.to_lowercase().contains(needle)
            || all
                .found
                .iter()
                .any(|hit| hit.id == one.id && hit.name.contains(needle))
    };
    let known: Vec<&Program> = all.list.iter().filter(fits).collect();
    let is_new = |one: &&Program| !all.list.iter().any(|known| known.id == one.id);
    let others: Vec<&Program> = all.found.iter().filter(is_new).collect();
    (known, others)
}

/// What fits the words: first what the page knows, then all of Debian.
fn found(app: Signal<AppModel>, overlay: Signal<Overlay>, all: &Programs, needle: &str) -> Element {
    let (known, others) = search_results(all, needle);
    let has_any = all.list.iter().any(Program::is_there);
    let is_empty = known.is_empty() && others.is_empty();
    let parts = [("Programs", known), ("All of Debian", others)];
    rsx! {
        for (title , rows) in parts {
            if !rows.is_empty() {
                FieldLabel { text: title.to_owned() }
                Group {
                    for one in rows {
                        ProgramRow {
                            key: "{one.id}",
                            app,
                            overlay,
                            program: one.clone(),
                            now: now(all, &one.id),
                        }
                    }
                }
            }
        }
        if !has_any {
            GroupNote {
                text: "Thousands more can be found here once a first program is installed.".to_owned(),
            }
        } else if is_empty {
            GroupNote { text: "Nothing is found.".to_owned() }
        }
    }
}

/// Open the sheet of one program, or of Ubuntu.
fn open(mut app: Signal<AppModel>, mut overlay: Signal<Overlay>, id: &str) {
    app.write().program_open = id.to_owned();
    overlay.set(Overlay::Program);
}

/// A row that opens the sheet, with a button that does the next thing at once.
#[component]
fn OpenRow(
    icon: IconName,
    name: String,
    sub: String,
    now: Now,
    id: String,
    /// What the button says; empty when there is nothing to do.
    action: &'static str,
    /// The button is the one to press.
    #[props(default)]
    is_main: bool,
    on_open: EventHandler<()>,
    on_action: EventHandler<()>,
) -> Element {
    let (sub, percent) = match &now {
        Now::Nothing => (sub, None),
        Now::Waits => ("Waits for its turn".to_owned(), None),
        Now::Works(work) if work.percent == 0 => (format!("{}…", work.what), Some(0)),
        Now::Works(work) => (
            format!("{}…  {} %", work.what, work.percent),
            Some(work.percent),
        ),
    };
    let is_busy = now != Now::Nothing;
    rsx! {
        div { class: "kit-row static program-row",
            button {
                class: "program-open",
                r#type: "button",
                onclick: move |_| on_open.call(()),
                Tile { icon }
                span { class: "kit-row-text",
                    span { class: "kit-row-label", "{name}" }
                    span { class: "kit-row-sub", "{sub}" }
                    if let Some(percent) = percent {
                        span { class: "program-bar",
                            span { style: "width: {percent}%" }
                        }
                    }
                }
            }
            if is_busy {
                button {
                    class: "btn program-do",
                    r#type: "button",
                    onclick: move |_| ask(ProgramsOp::Stop(id.clone())),
                    "Stop"
                }
            } else if !action.is_empty() {
                button {
                    class: if is_main { "btn primary program-do" } else { "btn program-do" },
                    r#type: "button",
                    onclick: move |_| on_action.call(()),
                    "{action}"
                }
            } else {
                span { class: "kit-row-end", Icon { name: IconName::ChevronRight, size: 16 } }
            }
        }
    }
}

/// What people call the version: `7:9.1-3+b1` is 9.1.
fn short(version: &str) -> &str {
    let version = version.split_once(':').map_or(version, |(_, rest)| rest);
    let end = version.find(['-', '+', '~']).unwrap_or(version.len());
    &version[..end]
}

/// Keep full package numbers when shortening them would hide the update.
fn version_labels(program: &Program) -> (&str, &str) {
    let current = short(&program.version);
    let newest = short(&program.newest);
    if program.has_update() && !mesa_proto::compare_versions(newest, current).is_gt() {
        (&program.version, &program.newest)
    } else {
        (current, newest)
    }
}

#[component]
fn ProgramRow(
    app: Signal<AppModel>,
    overlay: Signal<Overlay>,
    program: Program,
    now: Now,
) -> Element {
    let (id, wanted) = (program.id.clone(), program.id.clone());
    let has_update = program.has_update();
    let (version, newest) = version_labels(&program);
    let sub = match program.is_there() {
        true => {
            let new = has_update.then(|| format!(" · {newest} is new"));
            let new = new.unwrap_or_default();
            format!("{version} · {}{new}", room(program.size_mb))
        }
        false if newest.is_empty() => program.about.clone(),
        // A version never stands alone in a line.
        false => format!("{}\u{a0}· {}", program.about, newest),
    };
    let action = match (program.is_there(), has_update) {
        (false, _) => "Install",
        (true, true) => "Update",
        (true, false) => "",
    };
    rsx! {
        OpenRow {
            icon: icon(program.group),
            name: program.name,
            sub,
            now,
            id: program.id,
            action,
            is_main: has_update,
            on_open: move |()| open(app, overlay, &id),
            on_action: move |()| ask(ProgramsOp::Install(wanted.clone())),
        }
    }
}

#[component]
fn UbuntuRow(
    app: Signal<AppModel>,
    overlay: Signal<Overlay>,
    state: UbuntuState,
    now: Now,
) -> Element {
    let has_next = !state.next.is_empty();
    let sub = match has_next {
        true => format!("{} is there", state.next),
        false => updated(&state),
    };
    let action = ubuntu_action(&state);
    rsx! {
        OpenRow {
            icon: IconName::Terminal,
            name: format!("Ubuntu {}", state.version),
            sub,
            now,
            id: ProgramWork::UBUNTU.to_owned(),
            action,
            is_main: has_next,
            on_open: move |()| open(app, overlay, ProgramWork::UBUNTU),
            on_action: move |()| open(app, overlay, ProgramWork::UBUNTU),
        }
    }
}

/// Only show the Update button on the Ubuntu row when a newer Ubuntu release is available.
fn ubuntu_action(state: &UbuntuState) -> &'static str {
    if state.next.is_empty() {
        ""
    } else {
        "Update"
    }
}

/// When all in Ubuntu was brought up to date.
fn updated(state: &UbuntuState) -> String {
    match state.updated_at {
        0 => "Where the chats and the terminal work".to_owned(),
        at => match relative_time(Date::now() as u64, at).as_str() {
            "now" => "Up to date".to_owned(),
            age => format!("Brought up to date {age} ago"),
        },
    }
}

/// One tool for code in Ubuntu, with its version.
#[component]
fn ToolRow(tool: DevToolInfo) -> Element {
    let version = concise_version(&tool.version);
    let sub = match (tool.busy, tool.installed) {
        (true, _) => "Working…".to_owned(),
        (false, true) if !version.is_empty() => version,
        (false, true) => "On the phone".to_owned(),
        (false, false) => tool.description.clone(),
    };
    let id = tool.id.clone();
    rsx! {
        div { class: "kit-row static",
            Tile { icon: IconName::Code }
            span { class: "kit-row-text",
                span { class: "kit-row-label", "{tool.name}" }
                span { class: "kit-row-sub", "{sub}" }
            }
            button {
                class: "btn program-do",
                r#type: "button",
                disabled: tool.busy,
                onclick: move |_| bridge::send_body(ClientBody::InstallDevTool { id: id.clone() }),
                if tool.installed { "Update" } else { "Install" }
            }
        }
    }
}

/// First version-like token of a probe string (`gh version 2.45.0` → `2.45.0`).
fn concise_version(raw: &str) -> String {
    raw.split_whitespace()
        .find(|token| token.chars().any(|ch| ch.is_ascii_digit()))
        .map(|token| token.trim_matches(|ch: char| !ch.is_ascii_digit() && ch != '.'))
        .unwrap_or_else(|| raw.trim())
        .chars()
        .take(24)
        .collect()
}

/// One program, or Ubuntu: what is known about it, and all that can be done with it.
#[component]
pub fn ProgramSheet(app: Signal<AppModel>, mut overlay: Signal<Overlay>) -> Element {
    let all = app.read().programs.clone();
    let id = app.read().program_open.clone();
    let mut close = move || overlay.set(Overlay::None);
    if id == ProgramWork::UBUNTU {
        return rsx! {
            Sheet {
                title: "Ubuntu".to_owned(),
                on_close: move |()| close(),
                UbuntuParts { now: now(&all, &id), state: all.ubuntu, on_done: move |()| close() }
            }
        };
    }
    let program = all.list.iter().chain(&all.found).find(|one| one.id == id);
    let Some(program) = program.cloned() else {
        return rsx! {};
    };
    let is_busy = now(&all, &id) != Now::Nothing;
    let (is_there, has_update) = (program.is_there(), program.has_update());
    let mut act = move |op: ProgramsOp| {
        ask(op);
        close();
    };
    let (install, remove, stop) = (id.clone(), id.clone(), id);
    rsx! {
        Sheet {
            title: program.name.clone(),
            on_close: move |()| close(),
            Hero { icon: icon(program.group), text: program.about.clone() }
            Facts { program }
            div { class: "program-buttons",
                if is_busy {
                    button {
                        class: "btn",
                        r#type: "button",
                        onclick: move |_| act(ProgramsOp::Stop(stop.clone())),
                        "Stop"
                    }
                } else {
                    if is_there {
                        button {
                            class: "btn",
                            r#type: "button",
                            onclick: move |_| act(ProgramsOp::Remove(remove.clone())),
                            "Remove"
                        }
                    }
                    if !is_there || has_update {
                        button {
                            class: "btn primary",
                            r#type: "button",
                            onclick: move |_| act(ProgramsOp::Install(install.clone())),
                            if is_there { "Update" } else { "Install" }
                        }
                    }
                }
            }
        }
    }
}

/// The picture on top of a sheet, and what it is about.
#[component]
fn Hero(icon: IconName, text: String) -> Element {
    rsx! {
        div { class: "program-hero",
            span { class: "tile", Icon { name: icon, size: 34 } }
            if !text.is_empty() {
                p { "{text}" }
            }
        }
    }
}

/// Its version and its size, before and after it is installed.
#[component]
fn Facts(program: Program) -> Element {
    let mut facts = Vec::new();
    let (version, newest) = version_labels(&program);
    if program.is_there() {
        facts.push(("Version", version.to_owned()));
        if program.has_update() {
            facts.push(("Newest", newest.to_owned()));
        }
        facts.push(("On the phone", room(program.size_mb)));
        if !program.chip.is_empty() {
            facts.push(("Graphics chip", program.chip.clone()));
        }
    } else {
        if !newest.is_empty() {
            facts.push(("Version", newest.to_owned()));
        }
        if program.download_mb > 0 {
            facts.push(("Download", format!("about {}", room(program.download_mb))));
        }
        if program.size_mb > 0 {
            facts.push(("On the phone", format!("about {}", room(program.size_mb))));
        }
    }
    rsx! {
        Group {
            for (name , value) in facts {
                Fact { key: "{name}", name, value }
            }
        }
    }
}

#[component]
fn Fact(name: &'static str, value: String) -> Element {
    rsx! {
        div { class: "kit-row static",
            span { class: "kit-row-text",
                span { class: "kit-row-label", "{name}" }
            }
            span { class: "kit-row-value", "{value}" }
        }
    }
}

#[component]
fn UbuntuParts(state: UbuntuState, now: Now, on_done: EventHandler<()>) -> Element {
    let mut is_sure = use_signal(|| false);
    let act = move |op: ProgramsOp| {
        ask(op);
        on_done.call(());
    };
    let (next, before) = (state.next.clone(), state.before.clone());
    let line = match state.updated_at {
        0 => "Not yet".to_owned(),
        at => match relative_time(Date::now() as u64, at).as_str() {
            "now" => "Just now".to_owned(),
            age => format!("{age} ago"),
        },
    };
    let is_free = now == Now::Nothing;
    rsx! {
        Hero {
            icon: IconName::Terminal,
            text: "The Linux in which the chats, the AIs and the terminal work".to_owned(),
        }
        Group {
            Fact { name: "Version", value: state.version.clone() }
            Fact { name: "Brought up to date", value: line }
        }
        div { class: "program-buttons",
            if is_free {
                button {
                    class: "btn",
                    r#type: "button",
                    onclick: move |_| act(ProgramsOp::UpdateUbuntu),
                    "Update all in it"
                }
            } else {
                button {
                    class: "btn",
                    r#type: "button",
                    onclick: move |_| act(ProgramsOp::Stop(ProgramWork::UBUNTU.to_owned())),
                    "Stop"
                }
            }
        }
        if !next.is_empty() && is_free {
            FieldLabel { text: format!("Ubuntu {next} is there") }
            GroupNote {
                text: "Mesa sets it up beside this one, with your sign-ins, settings and tools, and uses it only when all works in it. Your projects stay where they are. It takes a while, and no AI and no terminal can work meanwhile. This Ubuntu is kept, so you can go back."
                    .to_owned(),
            }
            div { class: "program-buttons",
                button {
                    class: "btn primary",
                    r#type: "button",
                    onclick: move |_| act(ProgramsOp::MoveUbuntu),
                    "Move to {next}"
                }
            }
        }
        if !before.is_empty() && is_free {
            FieldLabel {
                text: match state.before_mb {
                    0 => format!("Ubuntu {before} is kept"),
                    size => format!("Ubuntu {before} is kept, {}", room(size)),
                },
            }
            GroupNote {
                text: "You can change over to it at any time. What you have changed in one of them stays there. When you do not need it any more, delete it."
                    .to_owned(),
            }
            div { class: "program-buttons",
                button {
                    class: "btn",
                    r#type: "button",
                    onclick: move |_| act(ProgramsOp::MoveBack),
                    "Use {before}"
                }
                button {
                    class: "btn danger",
                    r#type: "button",
                    onclick: move |_| match is_sure() {
                        true => act(ProgramsOp::RemoveBefore),
                        false => is_sure.set(true),
                    },
                    if is_sure() { "Yes, delete it" } else { "Delete it" }
                }
            }
        }
    }
}

/// An AI needs a program that is not on the phone.
#[component]
pub fn ProgramPopUp(app: Signal<AppModel>) -> Element {
    let Some(ProgramAsk { number, program }) = app.read().programs.ask.clone() else {
        return rsx! {};
    };
    rsx! {
        Sheet {
            title: format!("Install {}?", program.name),
            on_close: move |()| answer(app, number, false),
            Hero {
                icon: icon(program.group),
                text: "It is needed now, and it is not on the phone yet.".to_owned(),
            }
            Facts { program }
            div { class: "program-buttons",
                button {
                    class: "btn",
                    r#type: "button",
                    onclick: move |_| answer(app, number, false),
                    "Not now"
                }
                button {
                    class: "btn primary",
                    r#type: "button",
                    onclick: move |_| answer(app, number, true),
                    "Install"
                }
            }
            p { class: "kit-note program-after", "After that it goes on by itself." }
        }
    }
}

fn answer(mut app: Signal<AppModel>, number: u32, install: bool) {
    app.write().programs.ask = None;
    ask(ProgramsOp::Answer { number, install });
}

/// Android's Back closes the pop-up. Returns whether there was one.
pub fn close_pop_up(app: Signal<AppModel>) -> bool {
    let number = app.peek().programs.ask.as_ref().map(|ask| ask.number);
    if let Some(number) = number {
        answer(app, number, false);
    }
    number.is_some()
}

#[cfg(test)]
mod tests {
    use super::{concise_version, now, search_results, short, ubuntu_action, version_labels, Now};
    use mesa_proto::{Program, ProgramWork, Programs, UbuntuState};

    #[test]
    fn versions_as_people_say_them() {
        for (full, said) in [
            ("5.3.1+dfsg-1", "5.3.1"),
            ("7:9.1-3+b1", "9.1"),
            ("4:26.8.4.1-1", "26.8.4.1"),
            ("2021.01-14", "2021.01"),
            ("6", "6"),
        ] {
            assert_eq!(short(full), said);
        }
    }

    #[test]
    fn labels_reveal_a_revision_update_but_keep_normal_versions_short() {
        let mut program = Program {
            version: "7:9.1-3+b1".into(),
            newest: "7:9.1-3+b2".into(),
            ..Program::default()
        };
        assert!(program.has_update());
        assert_eq!(version_labels(&program), ("7:9.1-3+b1", "7:9.1-3+b2"));
        program.newest = "7:9.2-1".into();
        assert_eq!(version_labels(&program), ("9.1", "9.2"));
    }

    #[test]
    fn a_package_hit_shows_the_installed_catalog_program_only_once() {
        let mut all = Programs::default();
        all.list.push(Program {
            id: "bob".into(),
            name: "Bob".into(),
            version: "1.3.1".into(),
            ..Program::default()
        });
        all.found.push(Program {
            id: "bob".into(),
            name: "mesa-bob".into(),
            ..Program::default()
        });
        for needle in ["bob", "mesa-bob"] {
            let (known, others) = search_results(&all, needle);
            assert_eq!(known, [&all.list[0]]);
            assert!(known[0].is_there());
            assert!(others.is_empty());
        }
        all.found.push(Program {
            id: "bobby".into(),
            name: "bobby".into(),
            ..Program::default()
        });
        let (_, others) = search_results(&all, "bob");
        assert_eq!(others, [&all.found[1]]);
    }

    #[test]
    fn a_version_is_found_in_what_a_tool_says() {
        assert_eq!(concise_version("gh version 2.45.0 (2024)"), "2.45.0");
        assert_eq!(concise_version("v22.1.0"), "22.1.0");
        assert_eq!(concise_version(""), "");
    }

    #[test]
    fn ubuntu_row_only_shows_update_when_newer_release_exists() {
        let latest = UbuntuState {
            version: "26.04.1".to_owned(),
            ..UbuntuState::default()
        };
        assert_eq!(ubuntu_action(&latest), "");

        let older = UbuntuState {
            version: "24.04.3".to_owned(),
            next: "26.04".to_owned(),
            ..UbuntuState::default()
        };
        assert_eq!(ubuntu_action(&older), "Update");
    }

    #[test]
    fn a_program_works_waits_or_rests() {
        let work = ProgramWork {
            id: "blender".to_owned(),
            what: "Installing".to_owned(),
            percent: 4,
        };
        let all = Programs {
            work: Some(work.clone()),
            waiting: vec!["gimp".to_owned()],
            ..Programs::default()
        };
        assert!(now(&all, "blender") == Now::Works(work));
        assert!(now(&all, "gimp") == Now::Waits);
        assert!(now(&all, "krita") == Now::Nothing);
    }
}
