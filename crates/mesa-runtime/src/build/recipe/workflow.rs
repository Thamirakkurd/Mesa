//! Reads the files of a GitHub recipe: `.github/workflows` and the actions they use.

use std::fs;
use std::path::{Path, PathBuf};

use serde_json::{Map, Value};

use super::expression::to_text;

/// One file of `.github/workflows`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Workflow {
    pub file: String,
    pub name: String,
    /// What starts it on GitHub.
    pub on: Value,
    pub env: Map<String, Value>,
    pub jobs: Vec<Job>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Job {
    pub id: String,
    pub name: String,
    pub needs: Vec<String>,
    pub env: Map<String, Value>,
    pub outputs: Map<String, Value>,
    /// The computer that GitHub takes for it.
    pub runs_on: String,
    /// The same job for several systems or phones, and what differs between them.
    pub matrix: Value,
    pub steps: Vec<Step>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Step {
    pub id: String,
    pub name: String,
    pub condition: String,
    /// An action by somebody else or by the project, instead of commands.
    pub uses: String,
    pub with: Map<String, Value>,
    pub run: String,
    pub shell: String,
    pub folder: String,
    pub env: Map<String, Value>,
    /// The job goes on after a mistake in this step.
    pub may_fail: Value,
}

/// What an action is made of.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Action {
    /// The words that it takes, and what they are when nobody says them.
    pub inputs: Map<String, Value>,
    pub outputs: Map<String, Value>,
    pub kind: ActionKind,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub enum ActionKind {
    Steps(Vec<Step>),
    /// Files of JavaScript below its folder, one after the other.
    Script(Vec<String>),
    /// It needs a computer in a computer, which a phone does not allow.
    #[default]
    Container,
}

pub fn read_yaml(text: &str) -> Result<Value, String> {
    serde_saphyr::from_str(text).map_err(|err| err.to_string())
}

/// All workflows of a project, by the names of their files. One that can't be read is left out,
/// as GitHub does not run it either.
pub fn read_all(root: &Path) -> Vec<Workflow> {
    let files = fs::read_dir(root.join(".github/workflows"));
    let paths = files
        .into_iter()
        .flatten()
        .flatten()
        .map(|file| file.path());
    let mut paths: Vec<PathBuf> = paths
        .filter(|path| {
            path.extension()
                .is_some_and(|end| end == "yml" || end == "yaml")
        })
        .collect();
    paths.sort();
    let read = |path: &PathBuf| {
        let file = path.file_name()?.to_string_lossy().into_owned();
        let whole = read_yaml(&fs::read_to_string(path).ok()?)
            .inspect_err(|err| log::warn!("{file} is no recipe: {err}"))
            .ok()?;
        Some(Workflow::from(file, &whole))
    };
    paths.iter().filter_map(read).collect()
}

/// The action in a folder.
pub fn read_action(folder: &Path) -> Result<Action, String> {
    let text = ["action.yml", "action.yaml"]
        .iter()
        .find_map(|name| fs::read_to_string(folder.join(name)).ok())
        .ok_or_else(|| "It has no action.yml".to_owned())?;
    let whole = read_yaml(&text)?;
    let runs = &whole["runs"];
    let using = text_of(&runs["using"]);
    let kind = if using == "composite" {
        ActionKind::Steps(steps_of(&runs["steps"], &Value::Null))
    } else if using.starts_with("node") {
        let files = ["pre", "main"].map(|part| text_of(&runs[part]));
        ActionKind::Script(files.into_iter().filter(|file| !file.is_empty()).collect())
    } else {
        ActionKind::Container
    };
    let each = |part: &str, word: &str| {
        let all = map_of(&whole[part]).into_iter();
        all.map(|(name, about)| (name, about[word].clone()))
            .collect()
    };
    Ok(Action {
        inputs: each("inputs", "default"),
        outputs: each("outputs", "value"),
        kind,
    })
}

impl Workflow {
    pub(super) fn from(file: String, whole: &Value) -> Self {
        // `on: push`, `on: [push, …]` or `on: {push: …}`.
        let on = match &whole["on"] {
            Value::Object(all) => Value::Object(all.clone()),
            other => {
                let names = list_of(other).into_iter();
                Value::Object(names.map(|name| (name, Value::Null)).collect())
            }
        };
        let jobs = map_of(&whole["jobs"]).into_iter();
        let mut jobs: Vec<Job> = jobs
            .map(|(id, job)| Job::from(id, &job, &whole["defaults"]["run"]))
            .collect();
        jobs.sort_by(|one, other| one.id.cmp(&other.id));
        Self {
            name: text_or(&whole["name"], &file),
            file,
            on,
            env: map_of(&whole["env"]),
            jobs,
        }
    }

    pub fn job(&self, id: &str) -> Option<&Job> {
        self.jobs.iter().find(|job| job.id == id)
    }
}

impl Job {
    fn from(id: String, job: &Value, defaults: &Value) -> Self {
        let own = &job["defaults"]["run"];
        let mut both = map_of(defaults);
        both.extend(map_of(own));
        Self {
            name: text_or(&job["name"], &id),
            id,
            needs: list_of(&job["needs"]),
            env: map_of(&job["env"]),
            outputs: map_of(&job["outputs"]),
            runs_on: match &job["runs-on"] {
                Value::Object(all) => all.values().map(to_text).collect::<Vec<_>>().join(" "),
                other => list_of(other).join(" "),
            },
            matrix: job["strategy"]["matrix"].clone(),
            steps: steps_of(&job["steps"], &Value::Object(both)),
        }
    }
}

fn steps_of(steps: &Value, defaults: &Value) -> Vec<Step> {
    let steps = steps.as_array().into_iter().flatten();
    let read = steps.map(|step| {
        let uses = text_of(&step["uses"]);
        let run = text_of(&step["run"]);
        let first_line = run.lines().next().unwrap_or("").trim().to_owned();
        let fallback = if uses.is_empty() { &first_line } else { &uses };
        Step {
            id: text_of(&step["id"]),
            name: text_or(&step["name"], fallback),
            condition: text_of(&step["if"]),
            with: map_of(&step["with"]),
            shell: text_or(&step["shell"], &text_of(&defaults["shell"])),
            folder: text_or(
                &step["working-directory"],
                &text_of(&defaults["working-directory"]),
            ),
            env: map_of(&step["env"]),
            may_fail: step["continue-on-error"].clone(),
            uses,
            run,
        }
    });
    read.collect()
}

fn text_of(value: &Value) -> String {
    match value {
        Value::Array(_) | Value::Object(_) => String::new(),
        value => to_text(value),
    }
}

fn text_or(value: &Value, other: &str) -> String {
    match text_of(value) {
        text if text.is_empty() => other.to_owned(),
        text => text,
    }
}

pub fn map_of(value: &Value) -> Map<String, Value> {
    value.as_object().cloned().unwrap_or_default()
}

/// One word or a list of them.
fn list_of(value: &Value) -> Vec<String> {
    match value {
        Value::Array(all) => all.iter().map(to_text).collect(),
        Value::Null | Value::Object(_) => Vec::new(),
        one => vec![to_text(one)],
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_workflow_is_read_with_all_that_it_says() {
        let text = "
on:
  push:
    tags: ['v*']
env: {API: 29, FAST: true}
defaults: {run: {shell: bash}}
jobs:
  app:
    needs: web
    runs-on: [self-hosted, linux]
    strategy: {matrix: {abi: [arm64-v8a]}}
    steps:
      - uses: actions/checkout@v4
        with: {fetch-depth: 0}
      - run: |
          one
          two
        working-directory: android
        continue-on-error: true
  web:
    name: Web pages
    runs-on: ubuntu-24.04
    steps: [{name: Pages, id: p, if: always(), run: 'npm run build', shell: sh}]
";
        let whole = read_yaml(text).expect("yaml");
        let flow = Workflow::from("app.yml".to_owned(), &whole);
        assert_eq!((&*flow.name, flow.jobs.len()), ("app.yml", 2));
        assert_eq!(flow.on["push"]["tags"], json!(["v*"]));
        assert_eq!(
            (to_text(&flow.env["API"]), to_text(&flow.env["FAST"])),
            ("29".into(), "true".into())
        );
        let app = flow.job("app").expect("a job");
        assert_eq!((&*app.name, &*app.runs_on), ("app", "self-hosted linux"));
        assert_eq!(app.needs, ["web"]);
        let [checkout, run] = &app.steps[..] else {
            panic!("{:?}", app.steps);
        };
        assert_eq!(
            (&*checkout.name, to_text(&checkout.with["fetch-depth"])),
            ("actions/checkout@v4", "0".into())
        );
        assert_eq!(
            (&*run.name, &*run.run, &*run.shell),
            ("one", "one\ntwo\n", "bash")
        );
        assert_eq!((&*run.folder, &run.may_fail), ("android", &json!(true)));
        let pages = &flow.job("web").expect("a job").steps[0];
        assert_eq!(
            (&*pages.id, &*pages.condition, &*pages.shell),
            ("p", "always()", "sh")
        );
    }

    #[test]
    fn an_action_says_what_it_is_made_of() {
        let dir = std::env::temp_dir().join(format!("mesa-action-{}", std::process::id()));
        fs::create_dir_all(&dir).expect("a folder");
        let read = |text: &str| {
            fs::write(dir.join("action.yml"), text).expect("a file");
            read_action(&dir).expect("an action")
        };
        let steps = read(
            "inputs: {word: {default: hi}, must: {required: true}}\n\
             outputs: {said: {value: '${{ steps.a.outputs.b }}'}}\n\
             runs: {using: composite, steps: [{run: ls, shell: bash}]}",
        );
        assert_eq!(steps.inputs["word"], json!("hi"));
        assert_eq!(steps.outputs["said"], json!("${{ steps.a.outputs.b }}"));
        assert!(matches!(steps.kind, ActionKind::Steps(steps) if steps[0].run == "ls"));
        let script = read("runs: {using: node20, main: dist/index.js, post: dist/end.js}");
        assert_eq!(
            script.kind,
            ActionKind::Script(vec!["dist/index.js".to_owned()])
        );
        assert_eq!(
            read("runs: {using: docker, image: x}").kind,
            ActionKind::Container
        );
        fs::remove_dir_all(&dir).expect("an end");
    }
}
