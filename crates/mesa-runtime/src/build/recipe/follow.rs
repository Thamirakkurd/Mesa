//! Follows a recipe step by step, as GitHub's own runner does, one job after the other and all
//! of them in the same folder.

use std::fs;
use std::future::Future;
use std::io;
use std::path::PathBuf;
use std::pin::Pin;

use serde_json::{json, Map, Value};

use super::expression::{fill, holds, is_true, join, to_text, Scope};
use super::workflow::{read_action, ActionKind, Job, Step, Workflow};
use super::{files, matrix};

pub type Words = Map<String, Value>;

/// A program to start in Ubuntu.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Program {
    pub words: Vec<String>,
    pub folder: String,
    pub env: Vec<(String, String)>,
}

/// The Ubuntu in which a recipe runs.
pub trait Guest: Send {
    /// Start a program and wait for its end. Says whether all went well.
    fn run(&mut self, program: Program) -> impl Future<Output = io::Result<bool>> + Send;
    /// A job begins.
    fn job(&mut self, name: &str);
    /// It works on this step now.
    fn step(&mut self, name: &str);
    /// What the last program said about its mistake.
    fn said(&self) -> Vec<String>;
}

/// Where everything lies. All paths are Ubuntu's own, except for `rootfs`.
#[derive(Debug, Clone, Default)]
pub struct Place {
    /// Ubuntu's files, as Mesa sees them.
    pub rootfs: PathBuf,
    /// The tools that stay for all projects.
    pub tools: String,
    /// What belongs to this project.
    pub out: String,
}

impl Place {
    /// The copy of the project.
    pub fn source(&self) -> String {
        format!("{}/src", self.out)
    }

    /// The home of recipes, as `guest/computer.sh` makes it.
    pub fn home(&self) -> String {
        format!("{}/home", self.tools)
    }

    /// The same path as Mesa sees it.
    pub fn seen(&self, path: &str) -> PathBuf {
        self.rootfs.join(path.trim_start_matches('/'))
    }
}

/// What did not go well, in the words of the recipe.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Mistake {
    pub step: String,
    /// What Mesa knows about it, or what the program has said.
    pub why: Vec<String>,
}

/// What a step leaves for others, or what went wrong.
pub type Done = Result<Words, Vec<String>>;

/// The steps of a job, or those of an action.
#[derive(Default)]
pub struct Level {
    pub inputs: Words,
    /// Where an action lies.
    folder: String,
    /// The project wrote these steps itself. Only those may see the user's key for GitHub.
    pub is_own: bool,
    steps: Words,
    matrix: Words,
    /// The first step that went wrong.
    mistake: Option<Mistake>,
}

pub struct Follower<'a, G> {
    pub flow: &'a Workflow,
    pub place: Place,
    pub guest: G,
    /// What GitHub would tell about the project and this run.
    pub github: Words,
    /// The user's key for GitHub, or empty.
    pub token: String,
    /// What every program gets to know.
    pub around: Words,
    env: Words,
    path: Vec<String>,
    needs: Words,
    /// Names for what this job made, once it went well: a file for each, and the name.
    pub kept: Vec<(PathBuf, String)>,
}

/// What a condition can ask for.
struct Asked {
    names: Value,
    is_well: bool,
    source: PathBuf,
}

impl Scope for Asked {
    fn names(&self) -> &Value {
        &self.names
    }

    fn is_well(&self) -> bool {
        self.is_well
    }

    fn hash_files(&self, patterns: &[String]) -> String {
        files::hash(&self.source, patterns)
    }
}

impl<'a, G: Guest> Follower<'a, G> {
    pub fn new(flow: &'a Workflow, place: Place, guest: G) -> Self {
        Self {
            flow,
            place,
            guest,
            github: Words::new(),
            token: String::new(),
            around: Words::new(),
            env: Words::new(),
            path: Vec::new(),
            needs: Words::new(),
            kept: Vec::new(),
        }
    }

    pub async fn follow(&mut self) -> io::Result<Result<(), Mistake>> {
        for job in &self.flow.jobs {
            if let Err(mistake) = self.job(job).await? {
                return Ok(Err(mistake));
            }
        }
        Ok(Ok(()))
    }

    async fn job(&mut self, job: &Job) -> io::Result<Result<(), Mistake>> {
        let name = name_of(job);
        self.guest.job(&name);
        let mut level = Level {
            is_own: true,
            matrix: matrix::choose(&job.matrix),
            inputs: self.inputs(),
            ..Level::default()
        };
        self.github.insert("job".to_owned(), json!(job.id));
        self.path.clear();
        self.env.clear();
        for part in [&self.flow.env, &job.env] {
            match self.filled(part, &level, &self.env) {
                Ok(env) => self.env.extend(env),
                Err(why) => {
                    return Ok(Err(Mistake {
                        step: name,
                        why: vec![why],
                    }))
                }
            }
        }
        let temp = format!("{}/temp", self.place.out);
        let clean = "rm -rf \"$1\" && mkdir -p \"$1\" \"$2\" \"$3\"";
        let folders = [&temp, &self.run_folder(), &self.tool_cache()];
        if let Err(why) = self.script(clean, &folders.map(String::as_str)).await? {
            return Ok(Err(Mistake { step: name, why }));
        }

        // What started the recipe, for those who read it from a file.
        fs::write(
            self.place
                .seen(&format!("{}/event.json", self.run_folder())),
            "{}",
        )?;
        self.steps(&job.steps, &mut level, Words::new()).await?;
        if let Some(mistake) = level.mistake {
            return Ok(Err(mistake));
        }
        let outputs = self.filled(&job.outputs, &level, &self.env);
        let result = json!({"outputs": outputs.unwrap_or_default(), "result": "success"});
        self.needs.insert(job.id.clone(), result);
        for (file, name) in self.kept.drain(..) {
            fs::create_dir_all(file.parent().unwrap_or(&file))?;
            fs::write(file, name)?;
        }
        Ok(Ok(()))
    }

    /// Steps of a job or of an action. `env` holds only for them.
    fn steps<'b>(
        &'b mut self,
        steps: &'b [Step],
        level: &'b mut Level,
        env: Words,
    ) -> Pin<Box<dyn Future<Output = io::Result<()>> + Send + 'b>> {
        Box::pin(async move {
            for step in steps {
                self.step(step, level, &env).await?;
            }
            Ok(())
        })
    }

    async fn step(&mut self, step: &Step, level: &mut Level, outer: &Words) -> io::Result<()> {
        let env = join(&self.env, outer);
        let asked = self.asked(level, &env);
        let name = fill(&step.name, &asked).unwrap_or_else(|_| step.name.clone());
        let is_wanted = holds(&step.condition, &asked);
        let own_env = self.filled(&step.env, level, &env);
        let ended = match (is_wanted, own_env) {
            (Ok(false), _) => {
                self.note(step, level, "skipped", "skipped", Words::new());
                return Ok(());
            }
            (Err(why), _) | (_, Err(why)) => Err(vec![why]),
            (Ok(true), Ok(own)) => {
                self.guest.step(&name);
                let inner = join(outer, &own);
                let env = join(&env, &own);
                if step.uses.is_empty() {
                    self.commands(step, level, &env).await?
                } else {
                    self.action(step, level, &env, inner).await?
                }
            }
        };
        let may_fail = fill(&to_text(&step.may_fail), &self.asked(level, &env));
        let may_fail = may_fail.is_ok_and(|text| text == "true");
        match ended {
            Ok(outputs) => self.note(step, level, "success", "success", outputs),
            Err(_) if may_fail => self.note(step, level, "failure", "success", Words::new()),
            Err(why) => {
                self.note(step, level, "failure", "failure", Words::new());
                let mistake = Mistake { step: name, why };
                level.mistake.get_or_insert(mistake);
            }
        }
        Ok(())
    }

    /// Later steps may ask how this one ended.
    fn note(&self, step: &Step, level: &mut Level, outcome: &str, end: &str, outputs: Words) {
        if !step.id.is_empty() {
            let note = json!({"outputs": outputs, "outcome": outcome, "conclusion": end});
            level.steps.insert(step.id.clone(), note);
        }
    }

    async fn commands(&mut self, step: &Step, level: &Level, env: &Words) -> io::Result<Done> {
        let asked = self.asked(level, env);
        let file = format!("{}/commands", self.run_folder());
        let filled = fill(&step.run, &asked).and_then(|text| {
            let folder = fill(&step.folder, &asked)?;
            Ok((text, folder, shell_words(&step.shell, &file)?))
        });
        let (text, folder, words) = match filled {
            Ok(filled) => filled,
            Err(why) => return Ok(Err(vec![why])),
        };
        fs::write(self.place.seen(&file), text)?;
        let folder = below(&self.place.source(), &folder);
        self.start(words, folder, level, env, Words::new()).await
    }

    async fn action(
        &mut self,
        step: &Step,
        level: &Level,
        env: &Words,
        inner: Words,
    ) -> io::Result<Done> {
        let given = match self.filled(&step.with, level, env) {
            Ok(given) => given,
            Err(why) => return Ok(Err(vec![why])),
        };
        if let Some(done) = self.stand_in(&step.uses, &given).await? {
            return Ok(done);
        }
        let (folder, is_own) = match step.uses.strip_prefix("./") {
            Some(folder) => (below(&self.place.source(), folder), level.is_own),
            None => match self.fetch(&step.uses).await? {
                Ok(folder) => (folder, false),
                Err(why) => return Ok(Err(vec![why])),
            },
        };
        let mut inside = Level {
            folder,
            is_own,
            ..Level::default()
        };
        let read = read_action(&self.place.seen(&inside.folder)).and_then(|action| {
            let usual = self.filled(&action.inputs, &inside, env)?;
            Ok((action, usual))
        });
        let (action, usual) = match read {
            Ok(read) => read,
            Err(why) => return Ok(Err(vec![format!("{}: {why}", step.uses)])),
        };
        inside.inputs = usual;
        for (name, value) in given {
            // Upper case makes no difference in the names of inputs.
            let known = inside
                .inputs
                .keys()
                .find(|known| known.eq_ignore_ascii_case(&name));
            let name = known.cloned().unwrap_or(name);
            inside.inputs.insert(name, value);
        }
        match action.kind {
            ActionKind::Container => Ok(Err(vec![no_docker(&step.uses)])),
            ActionKind::Steps(steps) => {
                self.steps(&steps, &mut inside, inner).await?;
                if let Some(mistake) = inside.mistake {
                    return Ok(Err(mistake.why));
                }
                let outputs = self.filled(&action.outputs, &inside, &self.env);
                Ok(outputs.map_err(|why| vec![why]))
            }
            ActionKind::Script(scripts) => {
                let more = inside.inputs.iter().map(|(name, value)| {
                    let name = name.replace(' ', "_").to_uppercase();
                    (format!("INPUT_{name}"), value.clone())
                });
                let more: Words = more.collect();
                let mut all = Words::new();
                for script in scripts {
                    let words = vec!["node".to_owned(), below(&inside.folder, &script)];
                    let source = self.place.source();
                    match self
                        .start(words, source, &inside, env, more.clone())
                        .await?
                    {
                        Ok(outputs) => all.extend(outputs),
                        Err(why) => return Ok(Err(why)),
                    }
                }
                Ok(Ok(all))
            }
        }
    }

    /// Get an action of somebody else. It stays for a week, because `v4` is not always the same.
    async fn fetch(&mut self, uses: &str) -> io::Result<Result<String, String>> {
        let (name, version) = uses.split_once('@').unwrap_or((uses, "HEAD"));
        let mut parts = name.splitn(3, '/');
        let (Some(owner), Some(project)) = (parts.next(), parts.next()) else {
            return Ok(Err(format!("Mesa does not know what {uses} is")));
        };
        if uses.starts_with("docker:") {
            return Ok(Err(no_docker(uses)));
        }
        let kind = format!("{owner}-{project}-{}", version.replace('/', "-"));
        let folder = format!("{}/actions/{kind}", self.place.tools);
        let address = format!("https://codeload.github.com/{owner}/{project}/tar.gz/{version}");
        let get = r#"
            [ -n "$(find "$1/.ready" -mtime -7 2> /dev/null)" ] && exit
            rm -rf "$1.new" && mkdir -p "$1.new" &&
                curl -fsSL --retry 4 "$2" | tar -xz --strip-components=1 -C "$1.new" &&
                rm -rf "$1" && mv "$1.new" "$1" && touch "$1/.ready" && exit
            [ -e "$1/.ready" ]"#;
        if self.script(get, &[&folder, &address]).await?.is_err() {
            return Ok(Err(format!("{uses} could not be downloaded")));
        }
        Ok(Ok(below(&folder, parts.next().unwrap_or(""))))
    }

    /// A few commands of Mesa's own.
    pub async fn script(&mut self, text: &str, given: &[&str]) -> io::Result<Done> {
        let mut words = vec!["bash", "-euo", "pipefail", "-c", text, "mesa"];
        words.extend(given);
        let words = words.into_iter().map(str::to_owned).collect();
        let (level, none) = (Level::default(), Words::new());
        self.start(words, "/".to_owned(), &level, &none, Words::new())
            .await
    }

    /// Start a program as GitHub would, and read what it leaves for the steps after it.
    async fn start(
        &mut self,
        words: Vec<String>,
        folder: String,
        level: &Level,
        env: &Words,
        more: Words,
    ) -> io::Result<Done> {
        self.name_rust_helpers();
        let run = self.run_folder();
        let notes = [
            "GITHUB_OUTPUT",
            "GITHUB_ENV",
            "GITHUB_PATH",
            "GITHUB_STATE",
            "GITHUB_STEP_SUMMARY",
        ];
        fs::create_dir_all(self.place.seen(&run))?;
        let mut all = self.around.clone();
        for note in notes {
            fs::write(self.place.seen(&format!("{run}/{note}")), "")?;
            all.insert(note.to_owned(), json!(format!("{run}/{note}")));
        }
        for (name, value) in &self.github {
            if !matches!(value, Value::Object(_)) {
                all.insert(format!("GITHUB_{}", name.to_uppercase()), value.clone());
            }
        }
        if !level.folder.is_empty() {
            all.insert("GITHUB_ACTION_PATH".to_owned(), json!(level.folder));
        }
        all.extend(join(env, &more));
        let path = self.path.iter().rev().cloned();
        let usual = env
            .get("PATH")
            .map_or_else(|| to_text(&self.around["PATH"]), to_text);
        let path = path.chain([usual]).collect::<Vec<_>>().join(":");
        all.insert("PATH".to_owned(), json!(path));
        let env = all
            .iter()
            .map(|(name, value)| (name.clone(), to_text(value)));
        let program = Program {
            words,
            folder,
            env: env.collect(),
        };
        if !self.guest.run(program).await? {
            return Ok(Err(self.guest.said()));
        }
        let left = |note: &str| {
            let bytes = fs::read(self.place.seen(&format!("{run}/{note}")));
            String::from_utf8_lossy(&bytes.unwrap_or_default()).into_owned()
        };
        let (env, path) = (left("GITHUB_ENV"), left("GITHUB_PATH"));
        self.env.extend(noted(&env));
        self.path.extend(path.lines().map(str::to_owned));
        Ok(Ok(noted(&left("GITHUB_OUTPUT"))))
    }

    pub fn run_folder(&self) -> String {
        format!("{}/run", self.place.out)
    }

    fn tool_cache(&self) -> String {
        format!("{}/toolcache", self.place.tools)
    }

    /// What the user could choose when starting the recipe by hand, as it is by itself.
    fn inputs(&self) -> Words {
        let asked = &self.flow.on["workflow_dispatch"]["inputs"];
        let usual = asked.as_object().into_iter().flatten();
        usual
            .map(|(name, about)| (name.clone(), about["default"].clone()))
            .collect()
    }

    fn asked(&self, level: &Level, env: &Words) -> Asked {
        let token = if level.is_own { &self.token } else { "" };
        let mut github = self.github.clone();
        github.insert("token".to_owned(), json!(token));
        github.insert("action_path".to_owned(), json!(level.folder));
        let is_well = level.mistake.is_none();
        let names = json!({
            "github": github,
            "env": env,
            "vars": {},
            "job": {"status": if is_well { "success" } else { "failure" }},
            "steps": level.steps,
            "runner": {
                "os": "Linux",
                "arch": "ARM64",
                "name": "Mesa",
                "environment": "self-hosted",
                "temp": format!("{}/temp", self.place.out),
                "tool_cache": self.tool_cache(),
            },
            "secrets": {"GITHUB_TOKEN": token},
            "needs": self.needs,
            "inputs": level.inputs,
            "matrix": level.matrix,
            "strategy": {"fail-fast": true, "job-index": 0, "job-total": 1, "max-parallel": 1},
        });
        Asked {
            names,
            is_well,
            source: self.place.seen(&self.place.source()),
        }
    }

    /// The same words with all questions in them answered.
    fn filled(&self, words: &Words, level: &Level, env: &Words) -> Result<Words, String> {
        let asked = self.asked(level, env);
        let one = |(name, value): (&String, &Value)| {
            let text = fill(&to_text(value), &asked)?;
            Ok((name.clone(), Value::String(text)))
        };
        words.iter().map(one).collect()
    }
}

/// The name of a job, with what differs between its kinds filled in. It is shown before
/// anything runs, so nothing else is known.
pub fn name_of(job: &Job) -> String {
    let asked = Asked {
        names: json!({"matrix": matrix::choose(&job.matrix)}),
        is_well: true,
        source: PathBuf::new(),
    };
    fill(&job.name, &asked).unwrap_or_else(|_| job.name.clone())
}

fn no_docker(uses: &str) -> String {
    format!("{uses} needs Docker, which does not run on a phone")
}

/// How GitHub starts a shell for the commands in a file.
fn shell_words(shell: &str, file: &str) -> Result<Vec<String>, String> {
    let words = match shell {
        "" => "bash -e {0}",
        "bash" => "bash --noprofile --norc -eo pipefail {0}",
        "sh" => "sh -e {0}",
        "python" => "python3 {0}",
        "pwsh" | "powershell" | "cmd" => {
            return Err(format!(
                "This step is written for Windows' {shell}, which the phone does not have"
            ))
        }
        other => other,
    };
    Ok(words
        .split_whitespace()
        .map(|word| word.replace("{0}", file))
        .collect())
}

pub fn below(folder: &str, path: &str) -> String {
    let path = path.trim_start_matches("./").trim_end_matches('/');
    match path {
        "" | "." => folder.to_owned(),
        path if path.starts_with('/') => path.to_owned(),
        path => format!("{folder}/{path}"),
    }
}

/// `name=value` in lines, or `name<<END`, many lines and `END`.
fn noted(text: &str) -> Words {
    let mut noted = Words::new();
    let mut lines = text.lines();
    while let Some(line) = lines.next() {
        let long = line
            .split_once("<<")
            .filter(|(name, _)| !name.contains('='));
        if let Some((name, end)) = long {
            let value = lines.by_ref().take_while(|line| *line != end);
            let value = value.collect::<Vec<_>>().join("\n");
            noted.insert(name.to_owned(), Value::String(value));
        } else if let Some((name, value)) = line.split_once('=') {
            noted.insert(name.to_owned(), json!(value));
        }
    }
    noted
}

/// Whether a word of a step says yes.
pub fn says_yes(words: &Words, name: &str) -> bool {
    words
        .get(name)
        .is_some_and(|value| is_true(value) && to_text(value) != "false")
}

#[cfg(test)]
mod tests {
    use super::super::workflow::read_yaml;
    use super::*;

    /// This computer in place of Ubuntu.
    #[derive(Default)]
    struct Here {
        jobs: Vec<String>,
        said: String,
        /// Where the words of the last step begin.
        last: usize,
    }

    impl Guest for Here {
        async fn run(&mut self, program: Program) -> io::Result<bool> {
            let made = std::process::Command::new(&program.words[0])
                .args(&program.words[1..])
                .env_clear()
                .envs(program.env)
                .current_dir(&program.folder)
                .output()?;
            self.said += &String::from_utf8_lossy(&made.stdout);
            self.said += &String::from_utf8_lossy(&made.stderr);
            Ok(made.status.success())
        }

        fn job(&mut self, name: &str) {
            self.jobs.push(name.to_owned());
        }

        fn step(&mut self, _: &str) {
            self.last = self.said.len();
        }

        fn said(&self) -> Vec<String> {
            self.said[self.last..].lines().map(str::to_owned).collect()
        }
    }

    struct Lab(PathBuf);

    impl Drop for Lab {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    impl Lab {
        fn new(name: &str) -> Self {
            let dir =
                std::env::temp_dir().join(format!("mesa-follow-{name}-{}", std::process::id()));
            fs::create_dir_all(dir.join("out/src")).expect("folders");
            Self(dir)
        }

        fn write(&self, name: &str, text: &str) {
            let path = self.0.join("out/src").join(name);
            fs::create_dir_all(path.parent().expect("a folder")).expect("folders");
            fs::write(path, text).expect("a file");
        }

        fn read(&self, name: &str) -> String {
            fs::read_to_string(self.0.join("out/src").join(name)).unwrap_or_default()
        }

        fn follow(&self, text: &str) -> (Result<(), Mistake>, Here) {
            let whole = read_yaml(text).expect("yaml");
            let mut flow = Workflow::from("ci.yml".to_owned(), &whole);
            // As `choose` would do it: those that others wait for come first.
            flow.jobs.sort_by_key(|job| job.needs.len());
            let place = Place {
                rootfs: PathBuf::from("/"),
                tools: self.0.join("tools").to_string_lossy().into_owned(),
                out: self.0.join("out").to_string_lossy().into_owned(),
            };
            let mut follower = Follower::new(&flow, place, Here::default());
            follower.token = "secret-key".to_owned();
            follower
                .around
                .insert("PATH".to_owned(), json!("/usr/bin:/bin"));
            let github = json!({"repository": "me/star", "ref_name": "main", "event": {}});
            follower.github = github.as_object().cloned().unwrap_or_default();
            let mut context = std::task::Context::from_waker(std::task::Waker::noop());
            let ended = match Box::pin(follower.follow()).as_mut().poll(&mut context) {
                std::task::Poll::Ready(ended) => ended,
                std::task::Poll::Pending => panic!("nothing here has to be waited for"),
            };
            (ended.expect("no trouble with files"), follower.guest)
        }
    }

    #[test]
    fn jobs_hand_over_what_they_made() {
        let lab = Lab::new("hand");
        lab.write("a.txt", "one");
        lab.write(
            ".github/actions/own/action.yml",
            "inputs: {word: {default: none}, more: {default: '${{ github.repository }}'}}\n\
             outputs: {long: {value: '${{ steps.say.outputs.long }}'}}\n\
             runs:\n  using: composite\n  steps:\n    - id: say\n      shell: bash\n      run: |\n\
             \x20       echo \"$FROM ${{ inputs.word }} ${{ inputs.more }}\" >> all\n\
             \x20       printf 'long<<E\\n1\\n2\\nE\\n' >> $GITHUB_OUTPUT\n        echo KEY=${{ github.token }} >> all\n",
        );
        let (ended, here) = lab.follow(
            "
env: {TOP: t}
jobs:
  web:
    name: Web pages
    env: {JOB: '${{ env.TOP }}j'}
    outputs: {up: \"${{ steps.up.outcome == 'success' }}\"}
    steps:
      - run: |
          echo \"$TOP $JOB $GITHUB_REPOSITORY $GITHUB_JOB\" > all
          echo LATER=yes >> $GITHUB_ENV
          mkdir bin && printf '#!/bin/sh\\necho tool' > bin/tool && chmod +x bin/tool
          echo \"$PWD/bin\" >> \"$GITHUB_PATH\"
      - {uses: ./.github/actions/own, with: {Word: hi}, env: {FROM: outer}, id: own}
      - {run: 'tool >> all; echo \"$LATER ${{ steps.own.outputs.long }}\" >> all'}
      - {if: env.LATER == 'no', run: exit 1}
      - {run: exit 3, continue-on-error: true, id: bad}
      - {run: 'mkdir -p out/deep && cp all out/deep/ && echo ${{ steps.bad.outcome }} ${{ steps.bad.conclusion }} >> all'}
      - {uses: actions/upload-artifact@v4, id: up, with: {name: pages, path: out}}
  app:
    needs: [web]
    steps:
      - {uses: actions/checkout@v4, with: {fetch-depth: 0}}
      - {if: needs.web.outputs.up == 'true', uses: actions/download-artifact@v4, with: {name: pages, path: got}}
      - {run: 'test -z \"$LATER\" && cat deep/all > last', working-directory: got}
",
        );
        assert_eq!(ended, Ok(()), "{}", here.said);
        assert_eq!(here.jobs, ["Web pages", "app"]);
        let expected = "t tj me/star web\nouter hi me/star\nKEY=secret-key\ntool\nyes 1\n2\n";
        assert_eq!(lab.read("got/last"), expected, "{}", here.said);
        assert!(lab.read("all").ends_with("failure success\n"));
    }

    #[test]
    fn rusts_helpers_are_found_under_both_names() {
        let lab = Lab::new("rust");
        let helpers = lab.0.join("tools/home/.rustup/toolchains/1.91/lib/rustlib");
        fs::create_dir_all(helpers.join("aarch64-unknown-linux-gnu/bin")).expect("folders");
        fs::write(
            helpers.join("aarch64-unknown-linux-gnu/bin/rust-objcopy"),
            "x",
        )
        .expect("a file");
        let (ended, _) = lab.follow("jobs: {a: {steps: [{run: 'true'}, {run: 'true'}]}}");
        assert_eq!(ended, Ok(()));
        assert!(helpers
            .join("aarch64-unknown-linux-musl/bin/rust-objcopy")
            .is_file());
    }

    #[test]
    fn gradle_comes_from_mesa_and_stays() {
        let lab = Lab::new("gradle");
        let own = lab.0.join("tools/own");
        fs::create_dir_all(&own).expect("folders");
        let tools = lab.0.join("tools");
        let make = format!(
            "gradle_tool() {{ mkdir -p {0}/gradle-$GRADLE/bin && cd {0}/gradle-$GRADLE/bin && \
             printf '#!/bin/sh\necho %s' \"$GRADLE\" > gradle && chmod +x gradle; }}",
            tools.display()
        );
        fs::write(own.join("tools.sh"), make).expect("a file");
        let (ended, here) = lab.follow(
            "
jobs:
  app:
    steps:
      - {uses: gradle/actions/setup-gradle@v4}
      - {uses: Gradle/actions/setup-gradle@v4, with: {gradle-version: 8.9}}
      - {run: gradle > version}
",
        );
        assert_eq!(ended, Ok(()), "{}", here.said);
        assert_eq!(lab.read("version"), "8.9\n");
    }

    #[test]
    fn a_mistake_ends_the_job_and_has_a_name() {
        let lab = Lab::new("bad");
        let (ended, here) = lab.follow(
            "
jobs:
  app:
    steps:
      - {name: Compile, run: 'echo here; echo oh no >&2; false'}
      - {run: touch never}
      - {if: always(), run: touch cleaned; echo clean}
  later:
    needs: [app]
    steps: [{run: touch never}]
",
        );
        let why = vec!["here".to_owned(), "oh no".to_owned()];
        let mistake = Mistake {
            step: "Compile".to_owned(),
            why,
        };
        assert_eq!(ended, Err(mistake));
        assert_eq!(here.jobs, ["app"]);
        assert!(lab.0.join("out/src/cleaned").exists() && !lab.0.join("out/src/never").exists());
        let (ended, _) = lab.follow("jobs: {a: {steps: [{uses: 'docker://alpine', name: Box}]}}");
        assert!(
            matches!(ended, Err(mistake) if mistake.step == "Box" && mistake.why[0].contains("Docker"))
        );
        let (ended, _) = lab.follow("jobs: {a: {steps: [{run: '${{ nope( }}'}]}}");
        assert!(matches!(ended, Err(mistake) if !mistake.why.is_empty()));
    }

    #[test]
    fn finished_work_is_kept_for_the_next_time() {
        let lab = Lab::new("cache");
        lab.write("a.txt", "one");
        let flow = "
jobs:
  app:
    steps:
      - {uses: actions/cache@v4, id: c, with: {path: made, key: \"k-${{ hashFiles('a.txt') }}\"}}
      - {if: steps.c.outputs.cache-hit != 'true', run: mkdir made; echo x >> count}
";
        let count = || {
            let (ended, here) = lab.follow(flow);
            assert_eq!(ended, Ok(()), "{}", here.said);
            lab.read("count").len()
        };
        assert_eq!((count(), count()), (2, 2));
        lab.write("a.txt", "two");
        assert_eq!((count(), count()), (4, 4));
    }
}
