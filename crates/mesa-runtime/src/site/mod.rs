//! Shows the website or web app of a project with the project's own server, on this phone only.
//!
//! [`Site`] finds the site and the way to start it. [`serve`] runs `guest/site.sh` inside of
//! Ubuntu, waits until the server answers with a page, and tells what goes on after that.

mod find;

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::pin::pin;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::time::{Duration, SystemTime};

use mesa_proto::BuildProblem;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;
use tokio::sync::oneshot;
use tokio::time::{timeout, Instant};

use crate::build::{self, Log, TOOLS};
use crate::harness::strip_ansi;
use crate::shell::{build_exec_plan, GuestExec, LaunchOptions, ShellLauncher};
use crate::ubuntu::links::remove_tree;
use crate::util::newest::newest_change;
use crate::util::process::{merge_output, start, stop_group};

pub use find::{Site, Way};

const SCRIPTS: [(&str, &str); 3] = [
    ("tools.sh", build::TOOLS_SCRIPT),
    ("site.sh", include_str!("guest/site.sh")),
    ("loopback.c", include_str!("guest/loopback.c")),
];
const TICK: Duration = Duration::from_secs(1);
/// How often to look whether the server answers, and how long one answer may take.
const KNOCK: Duration = Duration::from_millis(300);
const ANSWER: Duration = Duration::from_secs(20);
/// A server that answers, but has no page for a browser, is shown after so long all the same.
const NO_PAGE: Duration = Duration::from_secs(45);
/// A server that listens nowhere after so long never will.
const NO_SERVER: Duration = Duration::from_secs(300);

/// What a site tells while it runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum News {
    /// The next part begins, by the name that the user sees.
    Step(String),
    /// It works on this now.
    Now(String),
    /// A second has passed.
    Tick,
    /// The page can be opened. The site itself is at the first port, and may use the others.
    Open(Vec<u16>),
    /// The site uses these ports now.
    Ports(Vec<u16>),
    /// A file was saved, and the page does not notice by itself.
    Changed,
    Failed(BuildProblem),
}

/// A server that runs. It stops when this is dropped.
pub struct Server(#[allow(dead_code)] oneshot::Sender<()>);

pub struct Place {
    pub launcher: ShellLauncher,
    pub rootfs: PathBuf,
    pub workspace: PathBuf,
    /// The name of the project's folder in the workspace.
    pub folder: String,
}

impl Place {
    /// What is kept for the project, as a folder of Ubuntu.
    fn out(&self) -> String {
        out_folder(&self.folder)
    }

    fn ports_file(&self) -> PathBuf {
        self.rootfs.join(&self.out()[1..]).join("ports")
    }
}

fn out_folder(project: &str) -> String {
    format!("{TOOLS}/sites/{project}")
}

/// Whether the site of a project was started before, so that its tools and packages are there.
pub fn was_started(rootfs: &Path, project: &str) -> bool {
    rootfs
        .join(&out_folder(project)[1..])
        .join("ports")
        .exists()
}

/// Delete what is kept for the site of a project. The project itself is gone already.
pub fn forget(rootfs: &Path, project: &str) {
    let out = rootfs.join(&out_folder(project)[1..]);
    if build::is_name(project) && out.is_dir() {
        if let Err(err) = remove_tree(rootfs, &out) {
            log::warn!("what the site of {project} needed could not be deleted: {err}");
        }
    }
}

/// Always the same port for a project, so that a browser finds again what the site has stored.
/// Android gives out ports from 32768 on.
fn port_of(project: &str) -> u16 {
    let sum = project.bytes().fold(7_u32, |sum, byte| {
        sum.wrapping_mul(31).wrapping_add(byte.into())
    });
    20_000 + (sum % 10_000) as u16
}

/// That port, or one behind it if somebody else has it.
fn free_port(project: &str) -> u16 {
    let first = port_of(project);
    let is_free = |port: &u16| std::net::TcpListener::bind(("127.0.0.1", *port)).is_ok();
    (first..first + 20).find(is_free).unwrap_or(first)
}

pub fn serve(site: &Site, place: Place, tell: impl Fn(News) + Send + Sync + 'static) -> Server {
    let (stop, stopped) = oneshot::channel();
    let site = site.clone();
    tokio::spawn(async move {
        match run(&site, &place, &tell, stopped).await {
            Ok(problem) => tell(News::Failed(problem)),
            // The user has stopped it.
            Err(err) if err.kind() == io::ErrorKind::Interrupted => {}
            Err(err) => tell(News::Failed(BuildProblem {
                what: format!("The site could not be started: {err}"),
                lines: Vec::new(),
            })),
        }
    });
    Server(stop)
}

fn options(site: &Site, place: &Place, port: u16) -> LaunchOptions {
    let project = format!("/workspace/{}", place.folder);
    let node = site.node(&place.workspace.join(&place.folder));
    let own = [
        ("PROJECT", project.clone()),
        ("FOLDER", site.folder.clone()),
        ("NODE_IS", node.to_string()),
        ("PORT", port.to_string()),
        ("OUT", place.out()),
    ];
    let way = site.way.settings().into_iter();
    let way = way.map(|(name, value)| (name, value.to_owned()));
    LaunchOptions {
        no_seccomp: false,
        cols: 100,
        rows: 30,
        workspace: Some(place.workspace.clone()),
        guest_cwd: Some(project),
        exec: Some(GuestExec {
            script: format!("exec bash {TOOLS}/own/site.sh"),
            args: Vec::new(),
        }),
        extra_env: own
            .into_iter()
            .chain(way)
            .map(|(name, value)| (name.to_owned(), value))
            .collect(),
    }
}

/// Start the site and follow it until it ends, which it should not do by itself.
async fn run(
    site: &Site,
    place: &Place,
    tell: &(impl Fn(News) + Send + Sync),
    mut stopped: oneshot::Receiver<()>,
) -> io::Result<BuildProblem> {
    build::write_scripts(&place.rootfs, &SCRIPTS)?;
    let port = free_port(&place.folder);
    let plan = build_exec_plan(&place.launcher, &options(site, place, port))?;
    let mut command = plan.into_tokio_command(&[]);
    command.process_group(0).stdin(std::process::Stdio::null());
    let output = merge_output(&mut command)?;
    let mut child = start(command).await?;
    let group = child.id().unwrap_or(0) as libc::pid_t;
    let mut lines = BufReader::new(output).split(b'\n');
    let mut log = Log::new(&format!("/workspace/{}", place.folder));
    let mut tick = tokio::time::interval(TICK);
    let state = State::default();
    let door = Door {
        file: place.ports_file(),
        wanted: port,
    };
    let mut door = pin!(door.watch(&state, tell));
    let mut files = pin!(Files::new(site, place).watch(tell));
    let problem = loop {
        let line = tokio::select! {
            line = lines.next_segment() => line,
            () = &mut door => break log.problem("The site's server does not listen anywhere"),
            () = &mut files, if state.is_open.load(Relaxed) => continue,
            _ = tick.tick(), if !state.is_open.load(Relaxed) => {
                // It may have opened while this waited for the next second.
                if !state.is_open.load(Relaxed) {
                    tell(News::Tick);
                }
                continue;
            }
            _ = &mut stopped => {
                stop_group(group, &mut child).await;
                return Err(io::ErrorKind::Interrupted.into());
            }
        };
        let Ok(Some(line)) = line else {
            break log.problem("The site's server has ended");
        };
        match log.read(&strip_ansi(&String::from_utf8_lossy(&line))) {
            Some(build::News::Step(name)) => {
                // From here on the server itself runs.
                if name == "Site" {
                    state.is_there.store(true, Relaxed);
                }
                tell(News::Step(name));
            }
            Some(build::News::Now(what)) => tell(News::Now(what)),
            Some(build::News::Failed(problem)) => break problem,
            _ => {}
        }
    };
    stop_group(group, &mut child).await;
    Ok(problem)
}

#[derive(Default)]
struct State {
    /// The server has been started.
    is_there: AtomicBool,
    /// Its page was opened.
    is_open: AtomicBool,
}

/// The ports at which the site can be reached.
struct Door {
    file: PathBuf,
    wanted: u16,
}

impl Door {
    /// Tell when the page can be opened, and which ports there are. It only ends when there will
    /// never be any.
    async fn watch(self, state: &State, tell: &(impl Fn(News) + Send + Sync)) {
        while !state.is_there.load(Relaxed) {
            tokio::time::sleep(KNOCK).await;
        }
        let since = Instant::now();
        let mut known = loop {
            tokio::time::sleep(KNOCK).await;
            let ports = self.listed();
            let mut found = None;
            for port in &ports {
                if has_page(*port).await {
                    found = Some(*port);
                    break;
                }
            }
            if found.is_none() && since.elapsed() > NO_PAGE {
                found = ports.first().copied();
            }
            if let Some(port) = found {
                let others = ports.iter().copied().filter(|other| *other != port);
                state.is_open.store(true, Relaxed);
                tell(News::Open(std::iter::once(port).chain(others).collect()));
                break ports;
            }
            if ports.is_empty() && since.elapsed() > NO_SERVER {
                return;
            }
        };
        loop {
            tokio::time::sleep(TICK).await;
            let ports = self.listed();
            if ports != known {
                known.clone_from(&ports);
                tell(News::Ports(ports));
            }
        }
    }

    /// The ports in the file that `loopback.c` writes, the wanted one first.
    fn listed(&self) -> Vec<u16> {
        let text = fs::read_to_string(&self.file).unwrap_or_default();
        let mut ports: Vec<u16> = Vec::new();
        for port in text.lines().filter_map(|line| line.trim().parse().ok()) {
            if !ports.contains(&port) {
                ports.push(port);
            }
        }
        ports.sort_by_key(|port| *port != self.wanted);
        ports
    }
}

/// Whether a server answers with a page for a browser. An error page is one, too.
async fn has_page(port: u16) -> bool {
    let ask = async {
        let mut server = TcpStream::connect(("127.0.0.1", port)).await?;
        let words = format!(
            "GET / HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAccept: text/html\r\nConnection: close\r\n\r\n"
        );
        server.write_all(words.as_bytes()).await?;
        let mut head = Vec::new();
        let mut part = [0; 2048];
        while !head.windows(4).any(|end| end == b"\r\n\r\n") && head.len() < 64 * 1024 {
            match server.read(&mut part).await? {
                0 => break,
                length => head.extend_from_slice(&part[..length]),
            }
        }
        io::Result::Ok(leads_to_page(&String::from_utf8_lossy(&head)))
    };
    timeout(ANSWER, ask)
        .await
        .is_ok_and(|said| said.unwrap_or(false))
}

fn leads_to_page(answer: &str) -> bool {
    let head = answer.split("\r\n\r\n").next().unwrap_or("");
    let mut lines = head.lines();
    let status = lines.next().and_then(|line| line.split(' ').nth(1));
    // Such as from "/" to "/en".
    let is_moved = status.is_some_and(|status| status.starts_with('3'));
    is_moved
        || lines.any(|line| {
            let line = line.to_ascii_lowercase();
            line.starts_with("content-type:") && line.contains("text/html")
        })
}

/// The files of a site whose page does not notice when one is saved.
struct Files {
    root: PathBuf,
    follows: bool,
}

impl Files {
    fn new(site: &Site, place: &Place) -> Self {
        Self {
            root: place.workspace.join(&place.folder).join(&site.folder),
            follows: site.way.follows_files(),
        }
    }

    async fn watch(self, tell: &(impl Fn(News) + Send + Sync)) {
        if self.follows {
            return std::future::pending().await;
        }
        let mut last: Option<SystemTime> = None;
        loop {
            let root = self.root.clone();
            let newest = tokio::task::spawn_blocking(move || newest_change(&root)).await;
            let newest = newest.unwrap_or(None);
            if last.is_some() && newest > last {
                tell(News::Changed);
            }
            last = newest.or(last);
            tokio::time::sleep(TICK).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use tokio::net::TcpListener;
    use tokio::sync::mpsc::{unbounded_channel, UnboundedReceiver};

    use super::*;

    /// A shell instead of Ubuntu.
    fn place(rootfs: &Path, script: &str) -> Place {
        Place {
            launcher: ShellLauncher::Direct {
                program: PathBuf::from("/bin/sh"),
                args: vec!["-c".to_owned(), script.to_owned()],
            },
            rootfs: rootfs.to_owned(),
            workspace: rootfs.to_owned(),
            folder: "shop".to_owned(),
        }
    }

    fn files() -> Site {
        Site {
            folder: String::new(),
            way: Way::Files,
        }
    }

    async fn next(news: &mut UnboundedReceiver<News>) -> News {
        loop {
            match timeout(Duration::from_secs(20), news.recv()).await {
                Ok(Some(News::Tick)) => {}
                Ok(Some(news)) => return news,
                other => panic!("{other:?}"),
            }
        }
    }

    /// A server that answers everything with these words.
    async fn server(words: &'static str) -> u16 {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.expect("a port");
        let port = listener.local_addr().expect("an address").port();
        tokio::spawn(async move {
            while let Ok((mut guest, _)) = listener.accept().await {
                let mut asked = [0; 1024];
                let _ = guest.read(&mut asked).await;
                let _ = guest.write_all(words.as_bytes()).await;
            }
        });
        port
    }

    #[test]
    fn a_page_is_known_by_what_the_server_says() {
        let page = "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\n\r\n<h1>";
        let broken = "HTTP/1.1 503 Wait\r\ncontent-type: Text/HTML\r\n\r\n";
        assert!(leads_to_page(page) && leads_to_page(broken));
        assert!(leads_to_page(
            "HTTP/1.1 307 Temporary Redirect\r\nLocation: /en\r\n\r\n"
        ));
        let data =
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n\r\ncontent-type: text/html";
        assert!(!leads_to_page(data) && !leads_to_page("") && !leads_to_page("SSH-2.0-x"));
    }

    #[test]
    fn a_project_keeps_its_port() {
        assert_eq!(port_of("shop"), port_of("shop"));
        assert_ne!(port_of("shop"), port_of("blog"));
        let all = ["", "shop", "a very long name of a project"].map(port_of);
        assert!(all.iter().all(|port| (20_000..30_000).contains(port)));
        let first = free_port("shop");
        let _taken = std::net::TcpListener::bind(("127.0.0.1", first)).expect("a port");
        assert!(free_port("shop") > first);
    }

    #[tokio::test]
    async fn a_site_opens_where_its_page_is_and_reloads_with_its_files() {
        let dir = tempfile::tempdir().expect("a folder");
        let data = server("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n\r\n{}").await;
        let page = server("HTTP/1.1 200 OK\r\nContent-Type: text/html\r\n\r\nHi").await;
        let place = place(
            dir.path(),
            &format!(
                "echo '@@ step Tools'; echo '@@ tool Python'; echo '@@ step Site'; \
                 printf '{data}\\n{page}\\n{page}\\n' > {}; sleep 60",
                dir.path()
                    .join("opt/mesa-android/sites/shop/ports")
                    .display()
            ),
        );
        let file = dir.path().join("shop/index.html");
        for folder in [file.parent(), place.ports_file().parent()] {
            fs::create_dir_all(folder.expect("a folder")).expect("folders");
        }
        fs::write(&file, "one").expect("a file");
        let (tell, mut news) = unbounded_channel();
        let running = serve(&files(), place, move |one| {
            let _ = tell.send(one);
        });
        assert_eq!(next(&mut news).await, News::Step("Tools".to_owned()));
        assert_eq!(next(&mut news).await, News::Now("Python".to_owned()));
        assert_eq!(next(&mut news).await, News::Step("Site".to_owned()));
        assert_eq!(next(&mut news).await, News::Open(vec![page, data]));
        // From now on nobody counts the seconds.
        tokio::time::sleep(2 * TICK).await;
        assert!(news.try_recv().is_err());
        fs::write(&file, "two").expect("a file");
        assert_eq!(next(&mut news).await, News::Changed);
        assert!(was_started(dir.path(), "shop") && !was_started(dir.path(), "blog"));
        drop(running);
        forget(dir.path(), "..");
        forget(dir.path(), "shop");
        assert!(!was_started(dir.path(), "shop"));
    }

    #[tokio::test]
    async fn a_server_that_ends_says_why() {
        let dir = tempfile::tempdir().expect("a folder");
        let (tell, mut news) = unbounded_channel();
        let tell = Arc::new(tell);
        let start = |script: &str| {
            let tell = Arc::clone(&tell);
            serve(&files(), place(dir.path(), script), move |one| {
                let _ = tell.send(one);
            })
        };
        let broken = start("echo '@@ step Site'; echo 'no module named shop'; exit 1");
        assert_eq!(next(&mut news).await, News::Step("Site".to_owned()));
        let News::Failed(problem) = next(&mut news).await else {
            panic!("it goes on");
        };
        assert_eq!(problem.lines, ["no module named shop"]);
        drop(broken);
        let _missing = start("echo '@@ fail Node could not be downloaded'; sleep 60");
        assert!(matches!(next(&mut news).await, News::Failed(problem)
            if problem.what == "Node could not be downloaded"));
    }
}
