//! Proving ground: follows a project's recipe with Mesa's own code, from inside of Ubuntu.
#[allow(dead_code)]
#[path = "../../../crates/mesa-runtime/src/build/recipe/mod.rs"]
mod recipe;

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
    fn said(&self) -> Vec<String> {
        Vec::new()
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
    let recipe = Recipe::find(project.as_ref())
        .unwrap_or_else(|| Recipe::of_command("gradle :hello-jni:app:assembleDebug", ""));
    println!("{} makes the app: {:?}, wants {:?}", recipe.file(), recipe.jobs(), recipe.wants());
    let script = |file: &str| {
        let ended = std::process::Command::new("bash")
            .arg(format!("{}/own/{file}", place.tools))
            .env_clear()
            .envs([("HOME", "/root"), ("PATH", "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin")])
            .envs([("LANG", "C.UTF-8"), ("PROJECT", project), ("OUT", &place.out), ("HEAP_MB", "2048"), ("JAVA", "17")])
            .env("WANTS", recipe.wants())
            .env("HANDS", "4")
            .env("GRADLE", std::env::var("GRADLE").unwrap_or_else(|_| "8.13".to_owned()))
            .status();
        assert!(ended.is_ok_and(|ended| ended.success()), "{file} failed");
    };
    script("computer.sh");
    here.say("the computer is ready");
    println!("{}", std::fs::read_to_string(format!("{}/facts", place.out)).unwrap_or_default());
    let user = std::env::var("GH_TOKEN").ok().map(|key| ("Thamirakkurd".to_owned(), key));
    let now = Now::read(&place, "Mesa Test".to_owned(), 4, user).expect("facts");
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
            here.say(&format!("FAILED at \"{}\": {:?}", mistake.step, mistake.why));
            std::process::exit(1);
        }
        Ok(()) => here.say("the recipe is done"),
    }
    script("app.sh");
}
