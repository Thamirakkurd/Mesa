//! Proving ground: follows a project's recipe with Mesa's own code, from inside of Ubuntu.
#[allow(dead_code)]
#[path = "../../../crates/mesa-runtime/src/build/recipe/mod.rs"]
mod recipe;

use std::collections::HashMap;
use std::future::Future;
use std::time::Instant;

use recipe::{Guest, Now, Place, Program, Recipe};

struct Direct(Instant);

impl Direct {
    fn say(&self, text: &str) {
        println!("@@@ {} s  {text}", self.0.elapsed().as_secs());
    }
}

impl Guest for Direct {
    async fn run(&mut self, program: Program) -> std::io::Result<bool> {
        let began = Instant::now();
        let ended = std::process::Command::new("env")
            .args(program.env.iter().map(|(name, value)| format!("{name}={value}")))
            .args(&program.words)
            .current_dir(&program.folder)
            .status()?;
        if began.elapsed().as_secs() > 4 {
            self.say(&format!("    took {} s", began.elapsed().as_secs()));
        }
        Ok(ended.success())
    }
    fn job(&mut self, name: &str) {
        self.say(&format!("== {name}"));
    }
    fn step(&mut self, name: &str) {
        self.say(&format!("  - {name}"));
    }
}

fn main() {
    let given: Vec<String> = std::env::args().collect();
    let (project, name) = (&given[1], &given[2]);
    let mut here = Direct(Instant::now());
    let place = Place {
        rootfs: "/".into(),
        tools: "/opt/mesa-android".to_owned(),
        out: format!("/opt/mesa-android/work/{name}"),
    };
    let recipe = Recipe::find(project.as_ref()).expect("no recipe");
    println!("{} makes the app: {:?}, wants {:?}", recipe.file(), recipe.jobs(), recipe.wants());
    let script = |file: &str| {
        let ended = std::process::Command::new("bash")
            .arg(format!("{}/own/{file}", place.tools))
            .env_clear()
            .envs([("HOME", "/root"), ("PATH", "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin")])
            .envs([("LANG", "C.UTF-8"), ("PROJECT", project), ("OUT", &place.out), ("HEAP_MB", "2048"), ("JAVA", "17")])
            .env("WANTS", recipe.wants())
            .status();
        assert!(ended.is_ok_and(|ended| ended.success()), "{file} failed");
    };
    script("computer.sh");
    here.say("the computer is ready");
    let facts = std::fs::read_to_string(format!("{}/facts", place.out)).unwrap_or_default();
    println!("{facts}");
    let facts = facts.lines().filter_map(|line| line.split_once('='));
    let now = Now {
        test_name: "Mesa Test".to_owned(),
        token: std::env::var("GH_TOKEN").unwrap_or_default(),
        hands: 4,
        facts: facts.map(|(name, value)| (name.to_owned(), value.to_owned())).collect::<HashMap<_, _>>(),
    };
    let ended = {
        let mut follower = recipe.follower(place.clone(), Direct(here.0), &now);
        let mut context = std::task::Context::from_waker(std::task::Waker::noop());
        let ended = match Box::pin(follower.follow()).as_mut().poll(&mut context) {
            std::task::Poll::Ready(ended) => ended.expect("files"),
            std::task::Poll::Pending => unreachable!(),
        };
        ended
    };
    here.step("");
    match ended {
        Err(mistake) => {
            here.say(&format!("FAILED at \"{}\": {}", mistake.step, mistake.why));
            std::process::exit(1);
        }
        Ok(()) => here.say("the recipe is done"),
    }
    script("app.sh");
}
