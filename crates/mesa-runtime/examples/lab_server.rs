//! Lab only: serves the real pages with the real engine on a computer.
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::{mpsc, Arc, Mutex};

use mesa_daemon::shell::ShellLauncher;
use mesa_daemon::{MesaDaemon, Transport, TransportError};

#[derive(Default)]
struct Pipe(Mutex<Option<mpsc::Sender<Vec<u8>>>>, Mutex<Vec<u8>>);

static SNAPSHOT: Mutex<Vec<u8>> = Mutex::new(Vec::new());

fn now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as u64
}

impl Pipe {
    /// Send something the engine did not say, to look at the page that shows it.
    fn show(&self, what: &str) {
        use mesa_proto::*;
        let last = self.1.lock().unwrap().clone();
        let Ok(mut frame) = decode_daemon_frame(&last) else { return };
        let mut bodies = Vec::new();
        let mut prompt = PermissionPrompt {
            request_id: format!("lab-{}", frame.seq),
            session_id: std::env::var("LAB_SESSION").unwrap_or_default(),
            source_label: "Claude · opus".into(),
            tool_name: "Bash".into(),
            summary: "Run shell command".into(),
            command_or_target: "cargo test --workspace -- --nocapture && git push origin HEAD".into(),
            input_preview: "cargo test --workspace -- --nocapture && git push origin HEAD".into(),
            session_rule_label: Some("cargo test".into()),
            questions: Vec::new(),
        };
        let mut status = AssistantStatus {
            running: true,
            label: "Thinking".into(),
            mode: AssistantMode::Act,
            backend: AssistantBackendKind::Planner,
            ..Default::default()
        };
        let line = |role: &str, text: &str| DaemonBody::AssistantTranscript {
            role: role.into(),
            text: text.into(),
            final_turn: true,
        };
        match what {
            "bash" => bodies.push(DaemonBody::AppPatch(AppPatch::PermissionRequest(prompt))),
            "edit" => {
                prompt.tool_name = "Edit".into();
                prompt.summary = "Edit file".into();
                prompt.command_or_target = "src/auth.rs".into();
                prompt.input_preview = "- const TOKEN_TTL: u64 = 30;\n+ const TOKEN_TTL: u64 = 300;".into();
                prompt.session_rule_label = None;
                bodies.push(DaemonBody::AppPatch(AppPatch::PermissionRequest(prompt)));
            }
            "assistant" => {
                bodies.push(DaemonBody::AssistantStatus(status));
                bodies.push(line("user", "Open YouTube and search for relaxing oud music"));
                bodies.push(line("assistant", "Here you go"));
                bodies.push(line("user", "How tall is Mount Everest?"));
                bodies.push(line("assistant", "It is 8,849 metres tall."));
            }
            "confirm" => {
                status.label = "Confirming".into();
                bodies.push(DaemonBody::AssistantStatus(status));
                bodies.push(DaemonBody::AssistantConfirmRequest(AssistantConfirmPrompt {
                    confirm_id: "c1".into(),
                    summary: "tap \"Send\"".into(),
                    reason: "This sends a message to Sara.".into(),
                    countdown_s: 60,
                }));
            }
            "good" | "bad" => bodies.push(DaemonBody::Notice(Notice {
                scope: "git".into(),
                ok: what == "good",
                text: if what == "good" { "Pushed 3 commits to origin/main" } else { "The model stopped: not enough memory" }.into(),
            })),
            // codex out|starting|page|code|ready
            other if other.starts_with("codex ") => {
                let step = &other[6..];
                let limit = |key: &str, percent, hours: u64| PlanLimit {
                    group: String::new(),
                    key: key.into(),
                    percent,
                    resets_at_ms: now() + hours * 3_600_000,
                };
                let model = |slug: &str, name: &str| HarnessModelEntry { slug: slug.into(), display_name: name.into() };
                let efforts = ["-low", "-medium", "-high", "-xhigh", "@max", "@ultra"];
                let info = HarnessInfo {
                    id: HarnessId::Codex,
                    installed: true,
                    version: "0.180.0".into(),
                    state: match step { "out" => HarnessState::SignedOut, "ready" => HarnessState::Ready, _ => HarnessState::SigningIn },
                    login: match step { "page" => LoginStep::Page, "code" => LoginStep::Code, _ => LoginStep::Starting },
                    login_url: if step == "page" || step == "code" { "https://auth.openai.com/oauth/authorize".into() } else { String::new() },
                    discovered_models: ["gpt-5.6-sol", "gpt-5.6-luna"].iter().flat_map(|m| efforts.iter().map(move |e| model(&format!("{m}{e}"), &m.replace("gpt", "GPT")))).collect(),
                    plan: PlanUsage { limits: vec![limit("five_hour", 34, 3), limit("seven_day", 61, 80)], at_ms: now(), ..Default::default() },
                    ..Default::default()
                };
                let Ok(last) = decode_daemon_frame(&SNAPSHOT.lock().unwrap()) else { return };
                if let DaemonBody::AppSnapshot(mut all) = last.body {
                    all.harnesses.retain(|cli| cli.id != HarnessId::Codex);
                    all.harnesses.push(info);
                    if let Some(agy) = all.harnesses.iter_mut().find(|cli| cli.id == HarnessId::Agy) {
                        let of = |group: &str, one: PlanLimit| PlanLimit { group: group.into(), ..one };
                        let (google, others) = ("Gemini Models", "Claude and GPT models");
                        let never = |key: &str| PlanLimit { resets_at_ms: 0, ..limit(key, 0, 0) };
                        agy.plan = PlanUsage { limits: vec![of(google, limit("five_hour", 4, 1)), of(google, limit("seven_day", 97, 62)), of(others, never("five_hour")), of(others, never("seven_day"))], at_ms: now(), ..Default::default() };
                    }
                    // A CLI that says itself that it is signed out.
                    if let Some(claude) = all.harnesses.iter_mut().find(|cli| cli.id == HarnessId::Claude) {
                        claude.installed = true;
                        claude.version = "2.1.358".into();
                        claude.state = HarnessState::SignedOut;
                        claude.message = "It asks for a new sign-in".into();
                        claude.plan = PlanUsage { problem: "Claude is signed out. Sign in again under Providers & Models.".into(), at_ms: now(), ..Default::default() };
                    }
                    bodies.push(DaemonBody::AppSnapshot(all));
                }
            }
            _ if what.starts_with("try ") => {
                let parts: Vec<String> = ["Native ARM64 payload", "Web bundle payload", "Package APK"].map(str::to_owned).into();
                let step = |name: &str, state: StepState, seconds: u32, now: &str, percent: u8| BuildStep { name: name.into(), state, seconds, now: now.into(), percent };
                use StepState::{Done, Running, Waiting};
                let stage = match &what[4..] {
                    "cannot" => TestStage::Cannot("Mesa's own engines need a larger computer. GitHub builds them.".into()),
                    "plain" => TestStage::New { tools_mb: 1800, parts: Vec::new(), minutes: 0 },
                    "new" => TestStage::New { tools_mb: 5300, parts, minutes: 0 },
                    "again" => TestStage::New { tools_mb: 0, parts, minutes: 14 },
                    "steps" => TestStage::Building(vec![
                        step("Tools", Done, 171, "", 0),
                        step("Native ARM64 payload", Done, 312, "", 0),
                        step("Web bundle payload", Running, 74, "Bundle Dioxus WASM UI", 0),
                        step("Package APK", Waiting, 0, "", 0),
                        step("Install", Waiting, 0, "", 0),
                    ]),
                    "gradle" => TestStage::Building(vec![
                        step("Tools", Done, 171, "", 0),
                        step("Native ARM64 payload", Done, 312, "", 0),
                        step("Web bundle payload", Done, 141, "", 0),
                        step("Package APK", Running, 65, "Assemble the production release APK", 62),
                        step("Install", Waiting, 0, "", 0),
                    ]),
                    _ => TestStage::Failed(BuildProblem {
                        ours: false,
                        what: "\"Build native daemon (arm64-v8a, 16 KB pages)\" in the project's recipe went wrong".into(),
                        lines: vec!["error[E0425]: cannot find value `sun`".into(), "--> crates/mesa-runtime/src/lib.rs:4:5".into()],
                    }),
                };
                bodies.push(DaemonBody::TestApp(TestApp { name: "Mesa".into(), test_name: "Mesa Test".into(), stage, ..Default::default() }));
            }
            _ => {}
        }
        for body in bodies {
            frame.seq += 1;
            frame.body = body;
            if let Ok(bytes) = encode_daemon_frame(&frame) {
                self.put(0, &bytes);
            }
        }
    }

    fn put(&self, kind: u8, body: &[u8]) {
        if kind == 0 {
            *self.1.lock().unwrap() = body.to_vec();
            if let Ok(frame) = mesa_proto::decode_daemon_frame(body) {
                if matches!(frame.body, mesa_proto::DaemonBody::AppSnapshot(_)) {
                    *SNAPSHOT.lock().unwrap() = body.to_vec();
                }
            }
        }
        let mut out = Vec::with_capacity(body.len() + 5);
        out.extend_from_slice(&(body.len() as u32 + 1).to_le_bytes());
        out.push(kind);
        out.extend_from_slice(body);
        if let Some(tx) = self.0.lock().unwrap().as_ref() {
            let _ = tx.send(out);
        }
    }
}

impl Transport for Pipe {
    fn send(&self, frame: &[u8]) -> Result<(), TransportError> {
        self.put(0, frame);
        Ok(())
    }
    fn host_event(&self, _: u32, _: u32) -> Result<(), TransportError> {
        Ok(())
    }
    fn host_request(&self, kind: &str, payload: &str) -> Result<(), TransportError> {
        println!("HOST {kind} {}", payload.chars().take(200).collect::<String>());
        self.put(1, format!("{kind}\t{payload}").as_bytes());
        Ok(())
    }
}

fn mime(path: &Path) -> &'static str {
    match path.extension().and_then(|e| e.to_str()).unwrap_or("") {
        "html" => "text/html",
        "js" => "text/javascript",
        "css" => "text/css",
        "wasm" => "application/wasm",
        "woff" => "font/woff",
        "woff2" => "font/woff2",
        "svg" => "image/svg+xml",
        _ => "application/octet-stream",
    }
}

fn answer(stream: &mut TcpStream, code: &str, kind: &str, body: &[u8]) {
    let _ = write!(
        stream,
        "HTTP/1.1 {code}\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n",
        body.len()
    );
    let _ = stream.write_all(body);
}

fn serve(mut stream: TcpStream, root: &Path, daemon: &MesaDaemon, pipe: &Pipe) -> Option<()> {
    let mut reader = BufReader::new(stream.try_clone().ok()?);
    let mut first = String::new();
    reader.read_line(&mut first).ok()?;
    let mut parts = first.split_whitespace();
    let (method, target) = (parts.next()?.to_owned(), parts.next()?.to_owned());
    let mut length = 0usize;
    loop {
        let mut line = String::new();
        reader.read_line(&mut line).ok()?;
        if line.trim().is_empty() {
            break;
        }
        if let Some(value) = line.to_lowercase().strip_prefix("content-length:") {
            length = value.trim().parse().ok()?;
        }
    }
    let mut body = vec![0; length];
    reader.read_exact(&mut body).ok()?;
    let path = target.split('?').next()?;
    match (method.as_str(), path) {
        ("GET", "/lab/frames") => {
            let (tx, rx) = mpsc::channel();
            *pipe.0.lock().unwrap() = Some(tx);
            write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n").ok()?;
            daemon.attach_client();
            for frame in rx {
                stream.write_all(&frame).ok()?;
                stream.flush().ok()?;
            }
        }
        ("POST", "/lab/frame") => {
            let ok = daemon.on_message(body);
            answer(&mut stream, "200 OK", "text/plain", if ok { b"1" } else { b"0" });
        }
        ("POST", "/lab/host") => {
            let text = String::from_utf8_lossy(&body).into_owned();
            let mut f = text.splitn(2, '\n');
            let (what, rest) = (f.next().unwrap_or(""), f.next().unwrap_or(""));
            match what {
                "key" => {
                    let (id, key) = rest.split_once('\n').unwrap_or((rest, ""));
                    daemon.set_provider_key(id, key);
                }
                "say" => {
                    daemon.assistant_text(rest.to_owned());
                }
                "action" => daemon.pilot_action(rest),
                "show" => pipe.show(rest),
                "installed" => {
                    daemon.report_host_notice("test_app".into(), rest.is_empty(), rest.to_owned());
                }
                // What Mesa's window would tell: what, number, words, picture
                "live" => {
                    let mut f = rest.splitn(4, '\n');
                    let mut next = || f.next().unwrap_or("").to_owned();
                    let (what, number, text, picture) = (next(), next(), next(), next());
                    let picture = std::fs::read(picture).unwrap_or_default();
                    daemon.live_news(mesa_daemon::session::LiveNews { what, text: text.replace("\\n", "\n"), number: number.parse().unwrap_or(0), picture });
                }
                "there" => {
                    daemon.report_host_notice("test_app_there".into(), true, rest.to_owned());
                }
                "own" => {
                    daemon.report_host_notice("own_tasks".into(), true, String::new());
                }
                "front" => {
                    daemon.report_host_status(mesa_daemon::HostStatus { fgs_active: true, battery_exempt: true, ui_foreground: rest == "1" });
                }
                "notice" => {
                    daemon.report_host_notice("lab".into(), true, rest.to_owned());
                }
                _ => {}
            }
            answer(&mut stream, "200 OK", "text/plain", b"");
        }
        ("GET", path) => {
            let rel = path.strip_prefix("/assets/").unwrap_or(path.trim_start_matches('/'));
            let rel = if rel.is_empty() { "index.html" } else { rel };
            let file = root.join(rel);
            match std::fs::read(&file) {
                Ok(bytes) if !rel.contains("..") => {
                    answer(&mut stream, "200 OK", mime(&file), &bytes);
                }
                _ => answer(&mut stream, "404 Not Found", "text/plain", b"no"),
            }
        }
        _ => answer(&mut stream, "405 No", "text/plain", b""),
    }
    Some(())
}

fn main() {
    let mut args = std::env::args().skip(1);
    let root = PathBuf::from(args.next().expect("web folder"));
    let data = PathBuf::from(args.next().expect("data folder"));
    let port = args.next().unwrap_or_else(|| "8123".into());
    std::fs::create_dir_all(&data).unwrap();
    let pipe = Arc::new(Pipe::default());
    let daemon = MesaDaemon::start(&data.join("mesa.sqlite3"), pipe.clone()).unwrap();
    daemon.set_app_id("com.thamir.mesa");
    let home = |name: &str| PathBuf::from(std::env::var(name).unwrap());
    daemon.configure_shell(ShellLauncher::Proot {
        proot: home("LAB_PROOT"),
        loader: home("LAB_LOADER"),
        vroot: None,
        rootfs: data.join("ubuntu"),
        tmp_dir: data.join("tmp"),
    });
    daemon.report_host_status(mesa_daemon::HostStatus { fgs_active: true, battery_exempt: true, ui_foreground: true });
    let listener = TcpListener::bind(format!("127.0.0.1:{port}")).unwrap();
    println!("ready on {port}");
    for stream in listener.incoming().flatten() {
        let (root, daemon, pipe) = (root.clone(), daemon.clone(), pipe.clone());
        std::thread::spawn(move || serve(stream, &root, &daemon, &pipe));
    }
}
