//! Proving ground: follows a project's recipe with Mesa's own code, from inside of Ubuntu.
#[allow(dead_code)]
mod build {
    pub const TOOLS: &str = "/opt/mesa-android";
    #[path = "../../../../crates/mesa-runtime/src/build/plan.rs"]
    pub mod plan;
    #[path = "../../../../crates/mesa-runtime/src/build/recipe/mod.rs"]
    pub mod recipe;
}

use std::future::Future;
use std::time::Instant;

use build::plan::{Buildable, Plan};
use build::recipe::{Guest, Now, Place, Program};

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
    let plan: Plan = match Plan::read(project.as_ref()) {
        Buildable::Yes(plan) => *plan,
        Buildable::No { why, .. } => { here.say(&format!("CANNOT: {why}")); std::process::exit(1) }
        Buildable::NoApp => { here.say("CANNOT: no app"); std::process::exit(1) }
    };
    let script = |file: &str, more: &[(&str, String)]| {
        let ended = std::process::Command::new("bash")
            .arg(format!("{}/own/{file}", place.tools))
            .env_clear()
            .envs([("HOME", "/root"), ("PATH", "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin")])
            .envs([("LANG", "C.UTF-8"), ("OUT", &*place.out), ("HEAP_MB", "2048"), ("HANDS", "4"), ("GRADLE", &*plan.gradle)])
            .envs(more.iter().map(|(name, value)| (*name, value.as_str())))
            .status();
        ended.is_ok_and(|ended| ended.success())
    };
    let Some(recipe) = &plan.recipe else {
        println!("the quick way: {plan:?}");
        here.say(&format!("the quick way, Gradle {}, Java {}, module {}", plan.gradle, plan.java, plan.module));
        let home = if plan.home.is_empty() { project.clone() } else { format!("{project}/{}", plan.home) };
        let went = script("build.sh", &[("PROJECT", home), ("JAVA", plan.java.to_string()), ("MODULE", plan.module.clone()), ("NAME", plan.test_name()), ("RUST", plan.rust.join("\n")), ("MIN_SDK", plan.min_sdk.to_string())]);
        here.say(if went { "the recipe is done" } else { "FAILED" });
        std::process::exit(i32::from(!went));
    };
    println!("{} makes the app: {:?}, wants {:?}", recipe.file(), recipe.jobs(), recipe.wants());
    let settings = [("PROJECT", project.clone()), ("JAVA", "17".to_owned()), ("WANTS", recipe.wants())];
    assert!(script("computer.sh", &settings), "computer.sh failed");
    here.say("the computer is ready");
    println!("{}", std::fs::read_to_string(format!("{}/facts", place.out)).unwrap_or_default());
    let user = std::env::var("GH_TOKEN").ok().map(|key| ("Thamirakkurd".to_owned(), key));
    let now = Now::read(&place, plan.test_name(), 4, user).expect("facts");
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
    assert!(script("app.sh", &[]), "app.sh failed");
}
