//! Client for Mesa's Shizuku driver (`com.thamir.mesa.driver.Main`).
//!
//! The driver is a small helper process, started once through Shizuku. It reads the
//! screen in about 13 ms and taps in under 5 ms, where a shell command would need
//! hundreds. It connects back over loopback four times:
//! - *commands*: touch, keys, text and screen reads, one answer per command;
//! - *frames*: screenshots, so that a slow one never holds up a tap;
//! - *events*: a notice each time the screen changes, and where the keyboard's upper
//!   edge is when that moved;
//! - *shell*: shell commands, such as starting an app.
//!
//! Everything still works without it, only slower: see [`super::hands`].

mod channel;
#[cfg(test)]
mod tests;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use tokio::net::TcpListener;
use tokio::time::{timeout, Instant};
use tokio_util::sync::CancellationToken;

use self::channel::{accept, Channel, Connections};
use super::bridge::mint_bridge_token;
use super::changes::ScreenChanges;
use super::hands::{Frame, HandsError};
use super::rish::{RishOutput, RishRunner, NOT_SENT};
use super::HostRequestSink;

/// Time for `app_process` to start and connect back.
const START_TIMEOUT: Duration = Duration::from_secs(8);
/// Pause after a failed start, so that callers use the shell meanwhile.
const START_BACKOFF: Duration = Duration::from_secs(20);
/// The driver writes a notice at least every 10 s, even when nothing changes.
const SILENCE_LIMIT: Duration = Duration::from_secs(25);
/// Nobody has asked for anything this long: let the process go, and save battery.
const IDLE_LIMIT: Duration = Duration::from_secs(300);

/// One running driver process.
#[derive(Clone)]
struct Link {
    commands: Arc<tokio::sync::Mutex<Channel>>,
    frames: Arc<tokio::sync::Mutex<Channel>>,
    shell: Arc<tokio::sync::Mutex<Channel>>,
    /// Cancelled as soon as the process is known to be gone or wanted gone.
    gone: CancellationToken,
    last_used: Arc<Mutex<Instant>>,
}

pub struct DriverClient {
    runner: Arc<dyn RishRunner>,
    app_id: Mutex<String>,
    link: Arc<Mutex<Option<Link>>>,
    starting: tokio::sync::Mutex<()>,
    /// Between a start and a stop: a driver that dies meanwhile is started again.
    wanted: AtomicBool,
    /// An app is on its screen, which would go with it.
    is_live: Arc<AtomicBool>,
    failed_at: Mutex<Option<Instant>>,
    /// Packages in which the driver refuses to look or touch, with commas between them.
    locked: Mutex<String>,
    changes: Arc<ScreenChanges>,
    /// The way to the app, which keeps its floating button above the keyboard.
    host: Arc<Mutex<Option<HostRequestSink>>>,
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl DriverClient {
    pub fn new(runner: Arc<dyn RishRunner>, app_id: impl Into<String>) -> Self {
        Self {
            runner,
            app_id: Mutex::new(app_id.into()),
            link: Arc::default(),
            starting: tokio::sync::Mutex::new(()),
            wanted: AtomicBool::new(false),
            is_live: Arc::default(),
            failed_at: Mutex::new(None),
            locked: Mutex::default(),
            changes: Arc::default(),
            host: Arc::default(),
        }
    }

    pub fn set_app_id(&self, app_id: String) {
        if !app_id.trim().is_empty() {
            *lock(&self.app_id) = app_id;
        }
    }

    pub fn set_host_request_sink(&self, sink: Option<HostRequestSink>) {
        *lock(&self.host) = sink;
    }

    fn link(&self) -> Option<Link> {
        lock(&self.link)
            .clone()
            .filter(|link| !link.gone.is_cancelled())
    }

    /// Whether the driver is running and connected.
    pub fn is_connected(&self) -> bool {
        self.link().is_some()
    }

    pub fn changes(&self) -> &ScreenChanges {
        &self.changes
    }

    /// Start the driver in the background, so that nothing waits for it.
    pub fn prewarm(self: &Arc<Self>) {
        self.wanted.store(true, Ordering::Release);
        if self.is_connected() {
            return;
        }
        let driver = Arc::clone(self);
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            runtime.spawn(async move {
                if let Err(err) = driver.start().await {
                    log::info!("driver: did not start: {err}");
                }
            });
        }
    }

    /// Wait until the driver is running. `false` when it cannot be started.
    pub async fn ready(&self) -> bool {
        if let Err(err) = self.start_now().await {
            log::info!("driver: did not start: {err}");
        }
        self.is_connected()
    }

    /// Start it if need be, and wait for that no longer than `limit`. A slower start goes on
    /// in the background, for the next one who asks.
    pub(super) async fn start_within(self: &Arc<Self>, limit: Duration) -> bool {
        self.wanted.store(true, Ordering::Release);
        let driver = Arc::clone(self);
        let start = tokio::spawn(async move {
            if let Err(err) = driver.start().await {
                log::info!("driver: did not start: {err}");
            }
        });
        let _ = timeout(limit, start).await;
        self.is_connected()
    }

    /// Start it for somebody who waits for it: a failure a moment ago does not count, and one
    /// is not the end.
    async fn start_now(&self) -> Result<(), String> {
        self.wanted.store(true, Ordering::Release);
        *lock(&self.failed_at) = None;
        if self.start().await.is_ok() {
            return Ok(());
        }
        *lock(&self.failed_at) = None;
        self.start().await
    }

    /// Is cancelled once the driver that runs now has gone, and everything that it made.
    pub fn lifetime(&self) -> CancellationToken {
        let gone = self.link().map(|link| link.gone);
        gone.unwrap_or_else(|| {
            let gone = CancellationToken::new();
            gone.cancel();
            gone
        })
    }

    /// Start the driver again if it stopped while it was still needed.
    pub fn revive(self: &Arc<Self>) {
        let resting = lock(&self.failed_at).is_some_and(|at| at.elapsed() < START_BACKOFF);
        if self.wanted.load(Ordering::Acquire) && !resting && self.starting.try_lock().is_ok() {
            self.prewarm();
        }
    }

    /// Stop the driver. It exits by itself once its connections close.
    pub async fn stop(&self) {
        self.wanted.store(false, Ordering::Release);
        let link = lock(&self.link).take();
        if let Some(link) = link {
            // Say goodbye first, unless a command is still running.
            if let Ok(mut channel) = link.commands.try_lock() {
                let _ = timeout(Duration::from_millis(250), channel.ask("QUIT")).await;
            }
            link.gone.cancel();
        }
    }

    /// Keep out of these apps from now on, also after the next start.
    pub(super) async fn lock_apps(&self, packages: String) {
        // A start that is under way may have told the old ones already.
        let _not_while_starting = self.starting.lock().await;
        let command = format!("LOCKED {packages}");
        *lock(&self.locked) = packages;
        if self.is_connected() && self.ask(command).await.is_err() {
            // It must not go on without knowing them.
            self.stop().await;
        }
    }

    /// The shell command that starts the driver.
    ///
    /// It runs straight from Mesa's own installed APK, which Android already treats
    /// as read-only. The token travels in the environment, where other apps cannot
    /// read it, and never in the arguments.
    pub fn launch_command(app_id: &str, port: u16, token: &str) -> String {
        format!(
            "APK=\"$(pm path {app_id} | head -n1 | cut -d: -f2 | tr -d '\\r')\"; \
             [ -n \"$APK\" ] || exit 12; \
             MESA_DRIVER_TOKEN='{token}' CLASSPATH=\"$APK\" \
             nohup app_process /system/bin com.thamir.mesa.driver.Main {port} >/dev/null 2>&1 &"
        )
    }

    async fn start(&self) -> Result<(), String> {
        let _one_at_a_time = self.starting.lock().await;
        if self.is_connected() {
            return Ok(());
        }
        // It may have been stopped while this start was waiting for its turn.
        if !self.wanted.load(Ordering::Acquire) {
            return Err("no longer needed".to_owned());
        }
        if lock(&self.failed_at).is_some_and(|at| at.elapsed() < START_BACKOFF) {
            return Err("a start failed a moment ago".to_owned());
        }
        let began = Instant::now();
        let started = self.launch().await;
        *lock(&self.failed_at) = started.is_err().then(Instant::now);
        let mut connections = started?;
        let locked = lock(&self.locked).clone();
        if !locked.is_empty() {
            // Before anything else can be asked of it.
            let told = connections.commands.ask(&format!("LOCKED {locked}")).await;
            told.map_err(|err| err.to_string())?;
        }
        if self.wanted.load(Ordering::Acquire) {
            log::info!("driver: runs after {} ms", began.elapsed().as_millis());
            self.adopt(connections);
        }
        Ok(())
    }

    async fn launch(&self) -> Result<Connections, String> {
        let listener = TcpListener::bind(("127.0.0.1", 0))
            .await
            .map_err(|err| format!("no local port: {err}"))?;
        let port = listener
            .local_addr()
            .map_err(|err| format!("no local port: {err}"))?
            .port();
        let token = mint_bridge_token();
        let command = Self::launch_command(&lock(&self.app_id), port, &token);
        let runner = Arc::clone(&self.runner);
        let cancel = CancellationToken::new();
        let _give_up_together = cancel.clone().drop_guard();
        let mut launch = tokio::spawn(async move { runner.run_once(&command, &cancel).await });
        let connected = accept(listener, &token, START_TIMEOUT);
        tokio::pin!(connected);
        tokio::select! {
            result = &mut connected => result,
            // The command ends at once and leaves the driver running.
            launched = &mut launch => match launched {
                Ok(Ok(output)) if output.ok() => connected.await,
                Ok(Ok(output)) => Err(output.combined()),
                Ok(Err(err)) => Err(err),
                Err(err) => Err(err.to_string()),
            },
        }
    }

    /// Take over the connections of a driver that has just started.
    fn adopt(&self, connections: Connections) {
        self.changes.restart();
        let link = Link {
            commands: Arc::new(tokio::sync::Mutex::new(connections.commands)),
            frames: Arc::new(tokio::sync::Mutex::new(connections.frames)),
            shell: Arc::new(tokio::sync::Mutex::new(connections.shell)),
            gone: CancellationToken::new(),
            last_used: Arc::new(Mutex::new(Instant::now())),
        };
        *lock(&self.link) = Some(link.clone());
        let (current, changes) = (Arc::clone(&self.link), Arc::clone(&self.changes));
        let host = Arc::clone(&self.host);
        let is_live = Arc::clone(&self.is_live);
        tokio::spawn(async move {
            let keyboard = |edge: &str| {
                let sink = lock(&host).clone();
                if let Some(sink) = sink {
                    sink("assistant_dock_keyboard", edge);
                }
            };
            let is_used = || is_live.load(Ordering::Acquire);
            follow(connections.events, &changes, &link, is_used, keyboard).await;
            // Nobody will tell when it closes.
            keyboard("0");
            link.gone.cancel();
            // Closing the last connection is what ends the process.
            let mut current = lock(&current);
            if current
                .as_ref()
                .is_some_and(|now| Arc::ptr_eq(&now.commands, &link.commands))
            {
                *current = None;
            }
        });
    }

    /// Send one command and wait for its answer.
    pub(super) async fn ask(&self, command: String) -> Result<String, HandsError> {
        let link = self.link().ok_or_else(not_running)?;
        *lock(&link.last_used) = Instant::now();
        let mut channel = Arc::clone(&link.commands).lock_owned().await;
        if link.gone.is_cancelled() {
            return Err(not_running());
        }
        // In a task of its own: when the caller stops waiting, the answer is still
        // read here instead of being taken for the answer to the next command.
        finish(tokio::spawn(async move {
            let answer = channel.ask(&command).await;
            if answer.is_err() {
                link.gone.cancel();
            }
            answer
        }))
        .await
    }

    /// Take one screenshot with a `FRAME` command.
    pub(super) async fn frame(&self, command: String) -> Result<Frame, HandsError> {
        let link = self.link().ok_or_else(not_running)?;
        *lock(&link.last_used) = Instant::now();
        let mut channel = Arc::clone(&link.frames).lock_owned().await;
        if link.gone.is_cancelled() {
            return Err(not_running());
        }
        finish(tokio::spawn(async move {
            let answer = channel.ask_frame(&command).await;
            if matches!(
                answer,
                Err(HandsError::NotSent(_) | HandsError::Unanswered(_))
            ) {
                link.gone.cancel();
            }
            answer
        }))
        .await
    }

    /// Run one shell command. It ends with `limit`, or as soon as the caller stops
    /// waiting or `cancel` fires.
    pub(super) async fn shell(
        &self,
        command: &str,
        limit: Duration,
        cancel: &CancellationToken,
    ) -> Result<RishOutput, HandsError> {
        let link = self.link().ok_or_else(not_running)?;
        *lock(&link.last_used) = Instant::now();
        let mut channel = Arc::clone(&link.shell).lock_owned().await;
        if link.gone.is_cancelled() {
            return Err(not_running());
        }
        if cancel.is_cancelled() {
            return Err(HandsError::NotSent(NOT_SENT.to_owned()));
        }
        let stop = cancel.child_token();
        let _stop_with_the_caller = stop.clone().drop_guard();
        let command = command.to_owned();
        finish(tokio::spawn(async move {
            let answer = channel.ask_shell(&command, limit, &stop).await;
            *lock(&link.last_used) = Instant::now();
            if matches!(
                answer,
                Err(HandsError::NotSent(_) | HandsError::Unanswered(_))
            ) {
                link.gone.cancel();
            }
            answer
        }))
        .await
    }

    /// Create an off-screen display to work on without disturbing the user.
    pub async fn create_virtual_display(
        &self,
        width: u32,
        height: u32,
        dpi: u32,
    ) -> Result<u32, String> {
        let answer = self
            .ask(format!("VD_CREATE {width} {height} {dpi}"))
            .await
            .map_err(|err| err.to_string())?;
        answer
            .strip_prefix("VD ")
            .and_then(|id| id.trim().parse().ok())
            .filter(|id| *id != 0)
            .ok_or_else(|| {
                let reason = answer.strip_prefix("ERR ").unwrap_or(&answer);
                format!("no background display: {reason}")
            })
    }

    /// Give Mesa's window a screen for the app in Draft UI. It starts the driver.
    pub async fn open_live(&self) -> Result<(), String> {
        self.start_now().await?;
        let window = format!("LIVE {}.live", *lock(&self.app_id));
        self.live(window).await?;
        self.is_live.store(true, Ordering::Release);
        Ok(())
    }

    /// One command for the app on that screen.
    pub async fn live(&self, command: String) -> Result<String, String> {
        let answer = self.ask(command).await.map_err(|err| err.to_string())?;
        match answer.strip_prefix("ERR ") {
            Some(reason) => Err(reason.to_owned()),
            None => Ok(answer),
        }
    }

    pub async fn close_live(&self) {
        if self.is_live.swap(false, Ordering::AcqRel) {
            let _ = self.ask("LIVE_END".to_owned()).await;
        }
    }

    /// Release a display made by [`Self::create_virtual_display`].
    pub async fn destroy_virtual_display(&self, display: u32) {
        if display != 0 {
            let _ = self.ask(format!("VD_DESTROY {display}")).await;
        }
    }
}

fn not_running() -> HandsError {
    HandsError::NotSent("the driver is not running".to_owned())
}

async fn finish<T>(task: tokio::task::JoinHandle<Result<T, HandsError>>) -> Result<T, HandsError> {
    task.await
        .unwrap_or_else(|err| Err(HandsError::Unanswered(format!("driver call failed: {err}"))))
}

/// Pass on change notices until the driver has gone or is no longer used.
async fn follow(
    mut events: Channel,
    changes: &ScreenChanges,
    link: &Link,
    is_used: impl Fn() -> bool,
    keyboard: impl Fn(&str),
) {
    loop {
        let line = tokio::select! {
            biased;
            () = link.gone.cancelled() => return,
            line = timeout(SILENCE_LIMIT, events.line()) => line,
        };
        let line = match line {
            Ok(Ok(Some(line))) => line,
            Ok(Ok(None)) => return log::info!("driver: it has ended"),
            Ok(Err(err)) => return log::info!("driver: lost: {err}"),
            Err(_) => return log::info!("driver: silent for too long"),
        };
        if let Some(version) = line.strip_prefix("V ").and_then(|v| v.parse().ok()) {
            changes.report(version);
        } else if line.starts_with("M ") {
            changes.report_move();
        } else if let Some(edge) = line.strip_prefix("K ") {
            keyboard(edge);
        }
        if lock(&link.last_used).elapsed() > IDLE_LIMIT && !is_used() {
            log::info!("driver: no longer used");
            return;
        }
    }
}
