//! What one tool call was about, in words a person can read: its name ("Read Player.kt"),
//! a second line ("ui/player · 275 lines") and its details, without any JSON.

use mesa_proto::ToolCallDelta;
use serde_json::{Map, Value};

use crate::ui::kit::icons::IconName;

/// Longest command or search text shown in a title.
const TITLE_CHARS: usize = 60;
/// Longest second line.
const NOTE_CHARS: usize = 72;
/// So many folders of a path say where a file is.
const FOLDERS: usize = 3;
/// A longer value gets a box of its own among the details.
const SHORT_VALUE: usize = 60;

/// mesa-pilot tool names, shown with the phone glyph.
const PILOT_TOOLS: [&str; 14] = [
    "tap",
    "long_press",
    "swipe",
    "draw_path",
    "run_actions",
    "wait_for_stable",
    "type_text",
    "press_key",
    "ui_snapshot",
    "capture_burst",
    "launch_app",
    "wait_for_ui",
    "install_apk",
    "return_to_mesa",
];

const PATH: [&str; 7] = [
    "path",
    "filepath",
    "absolutepath",
    "targetfile",
    "directorypath",
    "file",
    "rel",
];
const COMMAND: [&str; 3] = ["command", "cmd", "commandline"];
const QUERY: [&str; 3] = ["pattern", "query", "glob"];
const PLACE: [&str; 5] = [
    "path",
    "searchpath",
    "searchdirectory",
    "directorypath",
    "include",
];
const PLAN: [&str; 3] = ["steps", "todos", "plan"];

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Command,
    Read,
    List,
    Search,
    Find,
    Write,
    Edit,
    Plan,
    Web,
    Page,
    Helper,
    Question,
    Frames,
    Phone,
    Other,
}

impl Kind {
    pub fn of(name: &str) -> Self {
        match name {
            "run_command" | "Bash" => Self::Command,
            "read_file" | "Read" | "view_file" => Self::Read,
            "list_dir" | "LS" => Self::List,
            "grep_search" | "Grep" => Self::Search,
            "Glob" | "find_by_name" => Self::Find,
            "write_file" | "Write" | "write_to_file" => Self::Write,
            "edit_file" | "Edit" | "replace_file_content" | "multi_replace_file_content" => {
                Self::Edit
            }
            "update_steps" | "TodoWrite" | "update_plan" => Self::Plan,
            "TaskCreate" | "TaskUpdate" | "TaskList" | "TaskGet" => Self::Plan,
            "WebSearch" | "search_web" => Self::Web,
            "WebFetch" | "read_url_content" => Self::Page,
            "Agent" | "Task" => Self::Helper,
            "AskUserQuestion" => Self::Question,
            "video_frames" => Self::Frames,
            name if PILOT_TOOLS.contains(&name) => Self::Phone,
            _ => Self::Other,
        }
    }

    pub fn icon(self) -> IconName {
        match self {
            Self::Command => IconName::Prompt,
            Self::Read => IconName::File,
            Self::List => IconName::Folder,
            Self::Search | Self::Find | Self::Web | Self::Page => IconName::Search,
            Self::Write | Self::Edit => IconName::Edit,
            Self::Plan => IconName::Layers,
            Self::Helper => IconName::Sparkle,
            Self::Question => IconName::Chat,
            Self::Frames => IconName::Image,
            Self::Phone => IconName::Phone,
            Self::Other => IconName::Code,
        }
    }
}

/// The first words of the titles, for a finished step and for one that is going on.
const DOING: [(&str, &str); 10] = [
    ("Ran", "Running"),
    ("Read", "Reading"),
    ("Listed", "Listing"),
    ("Searched", "Searching"),
    ("Looked", "Looking"),
    ("Wrote", "Writing"),
    ("Edited", "Editing"),
    ("Planned", "Planning"),
    ("Updated", "Updating"),
    ("Asked", "Asking"),
];

/// How far one entry of the agent's own plan is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Progress {
    Done,
    Now,
    Later,
}

/// Claude's newer versions keep their plan one entry at a time.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TaskChange {
    New {
        id: String,
        text: String,
        doing: Option<String>,
    },
    Changed {
        id: String,
        text: Option<String>,
        progress: Option<Progress>,
    },
    Gone {
        id: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Body {
    /// A path, a command or text from a file.
    Code(String),
    Words(String),
    Plan(Vec<(Progress, String)>),
}

/// One labelled part of a step's details.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Fact {
    pub label: String,
    pub body: Body,
}

/// A tool call out of its wrapping, with its arguments read.
pub struct Step {
    pub kind: Kind,
    name: String,
    args: Map<String, Value>,
    /// Arguments that are no JSON object, as they came.
    raw: String,
    result: Option<String>,
    failed: bool,
}

impl Step {
    pub fn of(call: &ToolCallDelta) -> Self {
        let mut name = call.name.clone();
        let mut result = call.result.clone();
        let mut args = match serde_json::from_str(&call.arguments) {
            Ok(Value::Object(args)) => args,
            _ => Map::new(),
        };
        // Some agents put the call into another one: a tool of an MCP server, or the
        // report of the step with what came back.
        if let Some(inner) = object(&args, "Arguments").or_else(|| object(&args, "parameters")) {
            let wrapped = ["ToolName", "tool_name", "name"]
                .iter()
                .find_map(|key| args.get(*key).and_then(Value::as_str))
                .map(str::trim)
                .filter(|inner| !inner.is_empty());
            if let Some(wrapped) = wrapped {
                name = wrapped.to_owned();
                let output = args.get("output").and_then(Value::as_str);
                if let (Some(text), Some(output)) = (&mut result, output) {
                    if text.trim().is_empty() {
                        *text = output.to_owned();
                    }
                }
                args = inner;
            }
        }
        let mut raw = if args.is_empty() && call.arguments.trim() != "{}" {
            call.arguments.trim().to_owned()
        } else {
            String::new()
        };
        let kind = Kind::of(&name);
        // Some agents say only the one thing that matters: the path, or the command.
        let main = match kind {
            Kind::Command => Some("command"),
            Kind::Search | Kind::Find | Kind::Web => Some("query"),
            Kind::Read | Kind::List | Kind::Write | Kind::Edit
                if !raw.contains(char::is_whitespace) =>
            {
                Some("path")
            }
            _ => None,
        };
        let sentence = !raw.is_empty() && !raw.starts_with(['{', '[', '"']);
        if let Some(main) = main.filter(|_| sentence) {
            args.insert(main.to_owned(), Value::String(std::mem::take(&mut raw)));
        }
        Self {
            kind,
            name,
            args,
            raw,
            result,
            failed: call.failed,
        }
    }

    /// The value of the first of these arguments. Agents spell them `file_path` or `FilePath`.
    fn arg(&self, keys: &[&str]) -> Option<&Value> {
        keys.iter().find_map(|key| {
            let found = self.args.iter().find(|(name, _)| plain(name) == *key);
            found.map(|(_, value)| value)
        })
    }

    fn text(&self, keys: &[&str]) -> Option<&str> {
        let text = self.arg(keys)?.as_str()?.trim();
        (!text.is_empty()).then_some(text)
    }

    /// What this step does to one entry of the plan.
    pub fn task(&self) -> Option<TaskChange> {
        if self.failed {
            return None;
        }
        let text = self.text(&["subject"]).map(str::to_owned);
        match self.name.as_str() {
            "TaskCreate" => {
                // Only the answer tells the number: "Task #3 created successfully: …".
                let answer = self.result.as_deref()?.split_once('#')?.1;
                let id: String = answer.chars().take_while(char::is_ascii_digit).collect();
                Some(TaskChange::New {
                    id,
                    text: text?,
                    doing: self.text(&["activeform"]).map(str::to_owned),
                })
            }
            "TaskUpdate" => {
                let id = self.text(&["taskid"])?.to_owned();
                let progress = match self.text(&["status"]) {
                    Some("deleted") => return Some(TaskChange::Gone { id }),
                    Some("completed") => Some(Progress::Done),
                    Some("in_progress") => Some(Progress::Now),
                    Some("pending") => Some(Progress::Later),
                    _ => None,
                };
                Some(TaskChange::Changed { id, text, progress })
            }
            _ => None,
        }
    }

    /// The whole plan, if this step says it.
    pub fn plan(&self) -> Vec<(Progress, String)> {
        let entries = self.arg(&PLAN).and_then(Value::as_array);
        let entry = |entry: &Value| {
            let text = ["title", "content", "step", "description"]
                .iter()
                .find_map(|key| entry.get(*key).and_then(Value::as_str))
                .or_else(|| entry.as_str())?;
            let progress = match entry.get("status").and_then(Value::as_str) {
                Some("done" | "completed" | "complete") => Progress::Done,
                Some("in_progress" | "active" | "running") => Progress::Now,
                _ => Progress::Later,
            };
            Some((progress, text.to_owned()))
        };
        entries.map_or_else(Vec::new, |all| all.iter().filter_map(entry).collect())
    }

    /// What was done, in a few words. Never panics on malformed arguments.
    pub fn title(&self) -> String {
        let path = self.text(&PATH).map(file_name);
        let about = |verb: &str, other: &str| {
            path.map_or_else(|| other.to_owned(), |name| format!("{verb} {name}"))
        };
        let query = self.text(&QUERY).map(|text| clip(text, TITLE_CHARS));
        match self.kind {
            Kind::Command => match self.text(&COMMAND) {
                Some(command) => format!("Ran {}", clip(main_command(command), TITLE_CHARS)),
                None => "Ran a command".to_owned(),
            },
            Kind::Read => about("Read", "Read a file"),
            Kind::List => about("Listed", "Listed files"),
            Kind::Search => query.map_or_else(
                || "Searched files".to_owned(),
                |query| format!("Searched for “{query}”"),
            ),
            Kind::Find => query.map_or_else(
                || "Looked for files".to_owned(),
                |query| format!("Looked for {query}"),
            ),
            Kind::Write => about("Wrote", "Wrote a file"),
            Kind::Edit => about("Edited", "Edited a file"),
            Kind::Plan => match self.text(&["subject"]) {
                Some(subject) if self.name == "TaskCreate" => format!("Planned “{subject}”"),
                _ => "Updated the plan".to_owned(),
            },
            Kind::Web => query.map_or_else(
                || "Searched the web".to_owned(),
                |query| format!("Searched the web for “{query}”"),
            ),
            Kind::Page => match self.text(&["url"]).map(site_of) {
                Some(site) => format!("Read {site}"),
                None => "Read a web page".to_owned(),
            },
            Kind::Helper => "Asked a helper".to_owned(),
            Kind::Question => "Asked you".to_owned(),
            Kind::Frames => "Looked at video frames".to_owned(),
            Kind::Phone | Kind::Other => match plain(&self.name).as_str() {
                "enterplanmode" => "Planned again".to_owned(),
                "exitplanmode" => "Finished the plan".to_owned(),
                _ => sentence_case(&self.name),
            },
        }
    }

    /// The title of a step that is not finished yet: "Editing kawa.py".
    pub fn doing(&self) -> String {
        // Antigravity's Orchestrator is two models: one plans, and hands over to one that works.
        match plain(&self.name).as_str() {
            "enterplanmode" => return "Planning".to_owned(),
            "exitplanmode" => return "Starting on the plan".to_owned(),
            _ => {}
        }
        let title = self.title();
        let now = match (self.kind, title.split_once(' ')) {
            (Kind::Phone | Kind::Other, _) | (_, None) => None,
            (_, Some((done, rest))) => {
                let verb = DOING.iter().find(|(past, _)| *past == done);
                verb.map(|(_, now)| format!("{now} {rest}"))
            }
        };
        now.unwrap_or(title)
    }

    /// Where it was, how much, or how it went. Empty if there is nothing to say.
    pub fn note(&self) -> String {
        let result = self.result.as_deref().unwrap_or_default();
        if self.failed {
            return clip(result, NOTE_CHARS);
        }
        let folder = |path: Option<&str>| path.map(folder_of).unwrap_or_default();
        let parts = match self.kind {
            Kind::Read | Kind::Write | Kind::Edit | Kind::List => {
                vec![folder(self.text(&PATH)), size_in(result)]
            }
            Kind::Command => {
                let last = result.lines().rev().find(|line| !line.trim().is_empty());
                vec![clip(last.unwrap_or_default(), NOTE_CHARS)]
            }
            Kind::Search | Kind::Find => {
                let place = self.text(&PLACE).map(|path| last_folders(path, FOLDERS));
                vec![place.unwrap_or_default(), size_in(result)]
            }
            Kind::Plan => {
                let plan = self.plan();
                let done = plan.iter().filter(|(at, _)| *at == Progress::Done).count();
                let now = plan.iter().find(|(at, _)| *at == Progress::Now);
                let count = match plan.len() {
                    0 => String::new(),
                    all => format!("{done} of {all} done"),
                };
                vec![count, now.map(|(_, text)| text.clone()).unwrap_or_default()]
            }
            Kind::Web => Vec::new(),
            Kind::Page => vec![clip(self.text(&["url"]).unwrap_or_default(), NOTE_CHARS)],
            Kind::Helper => {
                let task = self
                    .text(&["description"])
                    .or_else(|| self.text(&["prompt"]));
                vec![clip(task.unwrap_or_default(), NOTE_CHARS)]
            }
            Kind::Question => {
                let asked = self.arg(&["questions"]).and_then(|all| all.get(0));
                let asked = asked.and_then(|first| first.get("question"));
                vec![clip(
                    asked.and_then(Value::as_str).unwrap_or_default(),
                    NOTE_CHARS,
                )]
            }
            Kind::Phone | Kind::Frames | Kind::Other => {
                let text = self.args.values().find_map(Value::as_str);
                vec![clip(text.unwrap_or_default(), NOTE_CHARS)]
            }
        };
        let said: Vec<String> = parts.into_iter().filter(|part| !part.is_empty()).collect();
        said.join(" · ")
    }

    /// Everything about it, for the page of this step.
    pub fn facts(&self) -> Vec<Fact> {
        let mut facts = Vec::new();
        let mut settings = Vec::new();
        let plan = self.plan();
        if !plan.is_empty() {
            facts.push(Fact::new("The plan", Body::Plan(plan)));
        }
        for (name, value) in &self.args {
            let key = plain(name);
            let key = key.as_str();
            let text = match value {
                Value::Null => continue,
                Value::String(text) if text.trim().is_empty() => continue,
                Value::String(text) => text.clone(),
                Value::Array(_) if PLAN.contains(&key) => continue,
                Value::Array(_) | Value::Object(_) => {
                    serde_json::to_string_pretty(value).unwrap_or_default()
                }
                Value::Bool(yes) => if *yes { "yes" } else { "no" }.to_owned(),
                Value::Number(number) => number.to_string(),
            };
            let first = COMMAND.contains(&key) || PATH.contains(&key) && self.kind != Kind::Search;
            if first {
                let label = match self.kind {
                    Kind::Command => "Command",
                    Kind::List => "Folder",
                    _ => "File",
                };
                facts.insert(0, Fact::new(label, Body::Code(text)));
            } else if text.contains('\n') || text.chars().count() > SHORT_VALUE {
                facts.push(Fact::new(&label_of(name), Body::Code(text)));
            } else {
                settings.push(format!("{}: {text}", label_of(name)));
            }
        }
        if !settings.is_empty() {
            facts.push(Fact::new("Details", Body::Words(settings.join("\n"))));
        }
        if !self.raw.is_empty() {
            facts.push(Fact::new("Details", Body::Code(self.raw.clone())));
        }
        facts
    }

    /// What came back. `None` while it still runs, and empty if it says nothing.
    pub fn result(&self) -> Option<&str> {
        let text = self.result.as_deref()?.trim();
        let nothing = self.kind == Kind::Plan && !self.failed && text.eq_ignore_ascii_case("ok");
        Some(if nothing { "" } else { text })
    }
}

impl Fact {
    fn new(label: &str, body: Body) -> Self {
        Self {
            label: label.to_owned(),
            body,
        }
    }
}

fn object(args: &Map<String, Value>, key: &str) -> Option<Map<String, Value>> {
    let value = args.get(key).or_else(|| args.get(&key.to_lowercase()))?;
    match value {
        Value::Object(inner) => Some(inner.clone()),
        Value::String(text) => match serde_json::from_str(text) {
            Ok(Value::Object(inner)) => Some(inner),
            _ => None,
        },
        _ => None,
    }
}

/// `file_path` and `FilePath` are both `filepath`.
fn plain(name: &str) -> String {
    name.chars()
        .filter(char::is_ascii_alphanumeric)
        .collect::<String>()
        .to_ascii_lowercase()
}

/// `old_string` is what was there "Before", `StartLine` is the "Start line".
fn label_of(name: &str) -> String {
    match plain(name).as_str() {
        "oldstring" | "targetcontent" => return "Before".to_owned(),
        "newstring" | "replacementcontent" => return "After".to_owned(),
        "content" | "codecontent" | "filecontent" => return "Text".to_owned(),
        "cwd" | "workdir" | "searchpath" | "searchdirectory" => return "In".to_owned(),
        _ => {}
    }
    let mut words = String::new();
    for letter in name.chars() {
        if letter.is_uppercase() && words.ends_with(|last: char| last.is_lowercase()) {
            words.push(' ');
        }
        words.extend(letter.to_lowercase());
    }
    sentence_case(&words)
}

/// `read_file` → `Read file`.
pub fn sentence_case(name: &str) -> String {
    let spaced = name.replace(['_', '-'], " ");
    let mut chars = spaced.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => String::new(),
    }
}

/// The first line that says something, cut to `max` characters.
fn clip(text: &str, max: usize) -> String {
    let line = text.lines().map(str::trim).find(|line| !line.is_empty());
    let line = line.unwrap_or_default();
    if line.chars().count() > max {
        let head: String = line.chars().take(max).collect();
        format!("{}…", head.trim_end())
    } else {
        line.to_owned()
    }
}

/// What a command is really about: `cd /workspace/app && ./gradlew build` ran
/// `./gradlew build`. Notes, settings and the ends of lines before it say nothing.
fn main_command(command: &str) -> &str {
    let mut rest = command.trim();
    while let Some(next) = after_setting(rest) {
        rest = next;
    }
    if rest.is_empty() {
        command.trim()
    } else {
        rest
    }
}

/// The command without its first part, if that only prepares something.
fn after_setting(command: &str) -> Option<&str> {
    if let Some(rest) = command.strip_prefix('\\') {
        return rest.starts_with(['\n', '\r']).then(|| rest.trim_start());
    }
    if command.starts_with('#') {
        return Some(command.split_once('\n')?.1.trim_start());
    }
    let word = command.split([' ', '\n', ';']).next().unwrap_or_default();
    let is_setting = matches!(word, "cd" | "export" | "set");
    let (name, _) = word.split_once('=').unwrap_or(("", ""));
    let is_name = |c: char| c.is_ascii_alphanumeric() || c == '_';
    let is_variable = !name.is_empty() && name.chars().all(is_name);
    if !is_setting && !is_variable {
        return None;
    }
    // Up to where it ends, but not within quotes or brackets.
    let mut open = Vec::new();
    let mut signs = command.char_indices();
    while let Some((at, sign)) = signs.next() {
        match sign {
            '\\' => {
                signs.next();
            }
            '"' | '\'' if open.last() == Some(&sign) => {
                open.pop();
            }
            _ if open.last() == Some(&'\'') => {}
            '"' | '\'' => open.push(sign),
            '(' => open.push(')'),
            '{' => open.push('}'),
            ')' | '}' if open.last() == Some(&sign) => {
                open.pop();
            }
            _ if !open.is_empty() => {}
            // `A=1 ./build` sets it only for `./build`.
            ' ' if is_variable => return Some(command[at..].trim_start()),
            '\n' | ';' | '&' => {
                let rest = command[at..].trim_start_matches(['&', ';', '\n', ' ']);
                return Some(rest);
            }
            _ => {}
        }
    }
    None
}

fn site_of(url: &str) -> &str {
    let url = url.split_once("://").map_or(url, |(_, rest)| rest);
    let site = url.split(['/', '?', '#']).next().unwrap_or(url);
    site.strip_prefix("www.").unwrap_or(site)
}

fn file_name(path: &str) -> &str {
    let path = path.trim_end_matches('/');
    path.rsplit('/')
        .next()
        .filter(|name| !name.is_empty())
        .unwrap_or("/")
}

fn folder_of(path: &str) -> String {
    let path = path.trim_end_matches('/');
    path.rsplit_once('/')
        .map(|(folder, _)| last_folders(folder, FOLDERS))
        .unwrap_or_default()
}

fn last_folders(path: &str, count: usize) -> String {
    let path = path.strip_prefix("/workspace/").unwrap_or(path);
    let names: Vec<&str> = path.split('/').filter(|name| !name.is_empty()).collect();
    if names.len() > count {
        format!("…/{}", names[names.len() - count..].join("/"))
    } else {
        names.join("/")
    }
}

/// "275 lines" from the "275 lines, 10432 bytes" that some agents report.
fn size_in(result: &str) -> String {
    let first = result.trim().split([',', '\n']).next().unwrap_or_default();
    let mut words = first.split(' ');
    let counted = words.next().is_some_and(|word| word.parse::<u64>().is_ok())
        && matches!(
            words.next(),
            Some("line" | "lines" | "entries" | "items" | "files" | "results" | "matches")
        )
        && words.next().is_none();
    if counted {
        first.to_owned()
    } else {
        String::new()
    }
}

#[cfg(test)]
mod tests {
    use mesa_proto::ToolCallDelta;

    use super::{main_command, Body, Kind, Progress, Step};

    fn step(name: &str, arguments: &str, result: &str) -> Step {
        Step::of(&ToolCallDelta {
            id: "1".to_owned(),
            name: name.to_owned(),
            arguments: arguments.to_owned(),
            result: Some(result.to_owned()),
            failed: false,
        })
    }

    fn said(name: &str, arguments: &str, result: &str) -> (String, String) {
        let step = step(name, arguments, result);
        (step.title(), step.note())
    }

    #[test]
    fn a_file_is_named_and_then_placed() {
        let path = "/workspace/tv/app/src/main/java/tv/ui/player/PlayerScreen.kt";
        let place = "…/tv/ui/player";
        let read = said(
            "read_file",
            &format!(r#"{{"path":"{path}"}}"#),
            "fn main() {}",
        );
        assert_eq!(read, ("Read PlayerScreen.kt".into(), place.into()));
        // The whole report of a step, as Antigravity sends it.
        let report = format!(
            r#"{{"name":"read_file","output":"275 lines, 10432 bytes","parameters":{{"Path":"{path}"}}}}"#
        );
        let (title, note) = said("read_file", &report, "");
        assert_eq!(title, "Read PlayerScreen.kt");
        assert_eq!(note, format!("{place} · 275 lines"));
        assert_eq!(
            said("Edit", r#"{"file_path":"app.rs"}"#, "ok"),
            ("Edited app.rs".into(), String::new())
        );
    }

    #[test]
    fn a_command_says_how_it_went() {
        let args = r#"{"CommandLine":"cd /workspace/tv && ./gradlew test"}"#;
        assert_eq!(
            said(
                "run_command",
                args,
                "> Task :app\n\nBUILD SUCCESSFUL in 41s\n"
            ),
            (
                "Ran ./gradlew test".into(),
                "BUILD SUCCESSFUL in 41s".into()
            )
        );
    }

    #[test]
    fn the_web_helpers_and_questions_have_names() {
        let web = r#"{"query":"kotlin media3 subtitles"}"#;
        assert_eq!(
            said("WebSearch", web, "").0,
            "Searched the web for “kotlin media3 subtitles”"
        );
        let page = r#"{"url":"https://www.example.com/docs?x=1","prompt":"p"}"#;
        assert_eq!(said("WebFetch", page, "").0, "Read example.com");
        let helper = r#"{"description":"Count files","prompt":"Count the files"}"#;
        assert_eq!(
            said("Agent", helper, ""),
            ("Asked a helper".into(), "Count files".into())
        );
        let asked = r#"{"questions":[{"question":"Which colour?","options":[]}]}"#;
        assert_eq!(
            said("AskUserQuestion", asked, ""),
            ("Asked you".into(), "Which colour?".into())
        );
        // Only the command, without any JSON around it.
        assert_eq!(said("run_command", "ls -la", "").0, "Ran ls -la");
        assert_eq!(main_command("cd /w/app && \\\n  git push"), "git push");
        assert_eq!(main_command("cd \"/w/my app\"; make"), "make");
        assert_eq!(
            main_command("# Build it\nset -e\n./gradlew build"),
            "./gradlew build"
        );
        let token = "TOKEN=\"${A:-$B}\"\ncurl -s https://api.github.com";
        assert_eq!(main_command(token), "curl -s https://api.github.com");
        assert_eq!(
            main_command("SHA=$(git log -1; true) CI=1 gh run list"),
            "gh run list"
        );
        assert_eq!(main_command("cd /w/app"), "cd /w/app");
        assert_eq!(main_command("NAME=1"), "NAME=1");
        assert_eq!(said("read_file", "src/Cargo.toml", "").0, "Read Cargo.toml");
    }

    #[test]
    fn a_plan_is_a_list_and_not_code() {
        let args = r#"{"name":"update_steps","output":"OK","parameters":{"steps":[
            {"status":"done","title":"Look at the build"},
            {"status":"in_progress","title":"Check the player"},
            {"status":"pending","title":"Write the report"}]}}"#;
        let plan = step("update_steps", args, "");
        assert_eq!(plan.title(), "Updated the plan");
        assert_eq!(plan.note(), "1 of 3 done · Check the player");
        let facts = plan.facts();
        assert_eq!(facts.len(), 1);
        let Body::Plan(entries) = &facts[0].body else {
            panic!("{facts:?}");
        };
        assert_eq!(entries[0].0, Progress::Done);
        assert_eq!(entries[2], (Progress::Later, "Write the report".to_owned()));
        assert_eq!(plan.result(), Some(""));
    }

    #[test]
    fn details_have_names_and_no_braces() {
        let args = r#"{"old_string":"a\nb","file_path":"/x/app.rs","new_string":"a\nc","replace_all":false}"#;
        let labels: Vec<(String, bool)> = step("Edit", args, "")
            .facts()
            .into_iter()
            .map(|fact| (fact.label, matches!(fact.body, Body::Code(_))))
            .collect();
        let expected = [
            ("File", true),
            ("After", true),
            ("Before", true),
            ("Details", false),
        ];
        assert_eq!(labels.len(), expected.len(), "{labels:?}");
        for (label, code) in expected {
            assert!(labels.contains(&(label.to_owned(), code)), "{labels:?}");
        }
        assert_eq!(labels[0].0, "File");
        let ranged = step(
            "view_file",
            r#"{"AbsolutePath":"/a/b.rs","StartLine":3}"#,
            "",
        );
        assert_eq!(ranged.facts()[1].body, Body::Words("Start line: 3".into()));
    }

    #[test]
    fn a_tool_of_a_server_counts_as_itself() {
        let args = r#"{"ToolName":"tap","Arguments":{"x":1}}"#;
        let tap = step("call_mcp_tool", args, "ok");
        assert!(tap.kind == Kind::Phone);
        assert_eq!(tap.title(), "Tap");
        let plan = step("exit_plan_mode", r##"{"plan":"# Polish Kawa"}"##, "");
        assert_eq!(plan.title(), "Finished the plan");
        assert_eq!(plan.doing(), "Starting on the plan");
        let edit = step("edit_file", r#"{"path":"art/kawa.py"}"#, "");
        assert_eq!(edit.doing(), "Editing kawa.py");
        assert_eq!(tap.facts()[0].body, Body::Words("X: 1".into()));
    }

    #[test]
    fn bad_arguments_never_panic() {
        for args in ["", "not json", "[1,2]", r#"{"path":5}"#, r#"{"path":" "}"#] {
            assert_eq!(step("read_file", args, "").title(), "Read a file");
            step("read_file", args, "").facts();
        }
        assert_eq!(step("run_command", "{", "").title(), "Ran a command");
        assert_eq!(step("ui_snapshot", "{}", "").title(), "Ui snapshot");
        assert!(step("ui_snapshot", "{}", "").facts().is_empty());
        assert_eq!(step("LS", r#"{"path":"/"}"#, "").title(), "Listed /");
    }

    #[test]
    fn a_failure_says_why() {
        let mut call = ToolCallDelta {
            id: "1".to_owned(),
            name: "read_file".to_owned(),
            arguments: r#"{"path":"/a/b.rs"}"#.to_owned(),
            result: Some("\nNo such file\nat line 3".to_owned()),
            failed: true,
        };
        assert_eq!(Step::of(&call).note(), "No such file");
        call.result = None;
        assert_eq!(Step::of(&call).result(), None);
    }
}
