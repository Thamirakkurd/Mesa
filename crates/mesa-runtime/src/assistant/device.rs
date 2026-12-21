//! The real device adapter: binds [`PlannerDevice`] to Mesa's [`PilotService`].
//!
//! Everything goes through the pilot's normal admission path (a [`PilotCall`]),
//! so Stop cancels it, the shell lock is respected and the foreground rules are
//! the same as for any other tool call. No shell string is built here by hand:
//! commands come from `pilot::input`, `pilot::apps` and `pilot::ui_tree`.

use std::sync::Arc;
use std::time::{Duration, Instant};

use mesa_core::assistant::commands::AssistantCmd;
use mesa_core::assistant::ElementNode;
use mesa_proto::ShizukuState;
use tokio::sync::{mpsc, oneshot, Mutex};
use tokio_util::sync::CancellationToken;

use crate::assistant::frame_ring::{FrameRing, ScreenFrame};
use crate::assistant::grounder::ui_element_to_node;
use crate::assistant::planner::{BoxFuture, ExecOutcome, PlannerDevice, CONFIRM_TIMEOUT};
use crate::assistant::AssistantWorkerEvent;
use crate::pilot::input;
use crate::pilot::ui_tree::{self, UiElement};
use crate::pilot::{apps, PilotService};

/// Host-side bound for a UI dump (the device side is `timeout 6`).
pub const UI_DUMP_TIMEOUT: Duration = Duration::from_secs(10);
/// How long `pm list packages` results stay cached per Assistant run.
const PACKAGE_CACHE_TTL: Duration = Duration::from_secs(60);
/// Short settle pause before taking an on-demand post-action frame.
const ON_DEMAND_SETTLE_DELAY: Duration = Duration::from_millis(220);
/// Separator printed between the activity query and UI dump in a single `rish` call.
const ACTIVITY_UI_SPLIT: &str = "__MESA_ACT_UI_SPLIT__";

/// Whether a launcher command's output reports a failure despite exit code 0.
///
/// `am start` and `monkey` print `Error: Activity not started` /
/// `No activities found` and still exit successfully, so the text decides.
/// Bringing an already-running task forward (`Warning: Activity not started,
/// its current task has been brought to the front` with `Status: ok`) is a
/// success, not a failure.
pub fn launch_output_failed(output: &str) -> bool {
    let lower = output.to_ascii_lowercase();
    if [
        "error:",
        "no activities found",
        "exception",
        "unable to resolve intent",
        "does not exist",
    ]
    .iter()
    .any(|marker| lower.contains(marker))
    {
        return true;
    }
    if lower.contains("activity not started") {
        let brought_to_front = lower.contains("current task has been brought to the front")
            || lower.contains("intent has been delivered to currently running top-most instance");
        let status_ok = lower.contains("status: ok");
        return !(brought_to_front && status_ok);
    }
    false
}

/// [`PlannerDevice`] backed by the live pilot service.
pub struct PilotPlannerDevice {
    pilot: Arc<PilotService>,
    run_id: u64,
    ring: Option<FrameRing>,
    worker_tx: Option<mpsc::Sender<AssistantWorkerEvent>>,
    cancel: CancellationToken,
    pub(super) fast: Arc<std::sync::atomic::AtomicBool>,
    display_id: Arc<std::sync::atomic::AtomicU32>,
    packages_cache: Mutex<Option<(Instant, Vec<String>)>>,
}

impl PilotPlannerDevice {
    pub fn new(pilot: Arc<PilotService>) -> Self {
        Self {
            pilot,
            run_id: 0,
            ring: None,
            worker_tx: None,
            cancel: CancellationToken::new(),
            fast: Arc::default(),
            display_id: Arc::default(),
            packages_cache: Mutex::new(None),
        }
    }

    pub(super) fn set_display_id(&self, id: u32) {
        self.display_id
            .store(id, std::sync::atomic::Ordering::Release);
    }

    pub fn active_display(&self) -> Option<u32> {
        let id = self.display_id.load(std::sync::atomic::Ordering::Acquire);
        (id > 0).then_some(id)
    }

    pub(super) fn bind_task(&mut self, epoch: &CancellationToken) {
        self.cancel = epoch.clone();
    }

    /// Bind this device adapter to one active Assistant run.
    pub fn with_run(
        mut self,
        run_id: u64,
        ring: FrameRing,
        worker_tx: mpsc::Sender<AssistantWorkerEvent>,
        cancel: CancellationToken,
    ) -> Self {
        self.run_id = run_id;
        self.ring = Some(ring);
        self.worker_tx = Some(worker_tx);
        self.cancel = cancel;
        self
    }

    /// Admit one call, run `command`, and always close the call afterwards.
    async fn run(&self, command: &str) -> Result<String, String> {
        let call = self.pilot.begin_call();
        let result = self.pilot.run(&call, command).await;
        result
            .map(|output| output.stdout_text())
            .map_err(|err| err.to_string())
    }

    /// Public element read for callers that only need the screen size.
    pub async fn read_screen_elements(&self) -> Vec<ElementNode> {
        PlannerDevice::elements(self).await
    }

    /// Fast display size lookup via `wm size` (~20 ms), falling back to a full
    /// UI tree dump only when `wm size` is unavailable.
    pub async fn read_screen_size(&self) -> (i32, i32) {
        if let Ok(stdout) = self.run("wm size").await {
            if let Some((w, h)) = crate::pilot::burst::parse_display_size(&stdout) {
                if w > 0 && h > 0 {
                    return (w as i32, h as i32);
                }
            }
        }
        screen_size_from(&self.read_screen_elements().await)
    }

    /// Installed packages list, cached briefly so repeated `open <app>` calls
    /// avoid re-running `pm list packages` over `rish`.
    async fn installed_packages(&self) -> Vec<String> {
        {
            let guard = self.packages_cache.lock().await;
            if let Some((cached_at, list)) = guard.as_ref() {
                if cached_at.elapsed() < PACKAGE_CACHE_TTL {
                    return list.clone();
                }
            }
        }
        let listing = self
            .run(apps::LIST_PACKAGES_COMMAND)
            .await
            .unwrap_or_default();
        let packages = apps::parse_packages(&listing, None);
        if !packages.is_empty() {
            *self.packages_cache.lock().await = Some((Instant::now(), packages.clone()));
        }
        packages
    }

    /// Capture one fresh Shizuku frame on demand and push it into the ring.
    ///
    /// Returns `Some(frame)` when a new/changed frame was pushed, or `None` if
    /// Shizuku is disconnected, a privacy hold is active, or capture failed.
    async fn capture_on_demand_frame(&self) -> Option<ScreenFrame> {
        let ring = self.ring.as_ref()?;
        if ring.projection_only() || ring.is_held().is_some() {
            return None;
        }
        if self.pilot.status().state != ShizukuState::Connected {
            return None;
        }
        if self.pilot.driver_available() {
            let drv = self.pilot.driver();
            let display = self.active_display();
            if let Ok(crate::pilot::driver::DriverFrame::Changed {
                width,
                height,
                jpeg,
                ..
            }) = drv
                .frame(
                    0,
                    crate::assistant::capture::MAX_EDGE,
                    crate::assistant::capture::JPEG_QUALITY,
                    display,
                )
                .await
            {
                return crate::assistant::capture::push_external_frame(
                    ring,
                    jpeg,
                    width,
                    height,
                    String::new(),
                )
                .await;
            }
        }
        let (jpeg, width, height, thumb) =
            match crate::assistant::capture::capture_frame_fast(&self.pilot).await {
                Ok(frame) => frame,
                Err(err) => {
                    log::debug!("assistant: on-demand capture failed: {err}");
                    return None;
                }
            };
        // Android control discovery already reads the activity. Keep this
        // source consistent with the live loop so only pixels signal changes.
        ring.push_with_thumb(jpeg, width, height, thumb, String::new())
    }

    /// Foreground activity, or an empty string when it cannot be read.
    async fn read_activity(&self) -> String {
        match self.run(apps::CURRENT_ACTIVITY_COMMAND).await {
            Ok(stdout) => apps::parse_resumed_activity(&stdout).unwrap_or_default(),
            Err(err) => {
                log::debug!("assistant: cannot read activity: {err}");
                String::new()
            }
        }
    }

    /// Read foreground activity and UI elements, preferring the ~13 ms
    /// persistent `mesa-driver`, then `MesaAccessibilityService` (~10–30 ms, no
    /// Shizuku needed), and falling back to one `rish` round-trip.
    async fn read_activity_and_elements_combined(&self) -> (String, Vec<UiElement>) {
        if self.pilot.driver_available() {
            let display = self.active_display();
            if let Ok(tree) = self.pilot.driver().ui_tree(display).await {
                if !tree.elements.is_empty() {
                    self.pilot.cache_snapshot(tree.elements.clone());
                    let activity = if tree.activity.is_empty() {
                        self.read_activity().await
                    } else {
                        tree.activity
                    };
                    return (activity, tree.elements);
                }
            }
        }
        if let Some((activity, elements)) = crate::pilot::a11y::try_snapshot(&self.pilot).await {
            let activity = if activity.is_empty() {
                self.read_activity().await
            } else {
                activity
            };
            return (activity, elements);
        }
        let combined = format!(
            "({}); echo {ACTIVITY_UI_SPLIT}; ({})",
            apps::CURRENT_ACTIVITY_COMMAND,
            ui_tree::UI_DUMP_COMMAND,
        );
        let call = self.pilot.begin_call();
        match self
            .pilot
            .run_with_timeout(&call, &combined, UI_DUMP_TIMEOUT)
            .await
        {
            Ok(output) => {
                let text = output.stdout_text();
                let (act_raw, xml_raw) = text.split_once(ACTIVITY_UI_SPLIT).unwrap_or((&text, ""));
                let activity = apps::parse_resumed_activity(act_raw).unwrap_or_default();
                let elements = ui_tree::parse_ui_xml(xml_raw);
                let elements = if elements.is_empty() {
                    self.pilot.cached_snapshot().unwrap_or_default()
                } else {
                    self.pilot.cache_snapshot(elements.clone());
                    elements
                };
                (activity, elements)
            }
            Err(err) => {
                log::debug!("assistant: combined activity+UI dump failed: {err}");
                let activity = self.read_activity().await;
                let elements = self.pilot.cached_snapshot().unwrap_or_default();
                (activity, elements)
            }
        }
    }

    /// Current elements, preferring `mesa-driver`, then the accessibility
    /// service, and falling back to `rish`.
    async fn read_elements(&self) -> Vec<UiElement> {
        if self.pilot.driver_available() {
            let display = self.active_display();
            if let Ok(tree) = self.pilot.driver().ui_tree(display).await {
                if !tree.elements.is_empty() {
                    self.pilot.cache_snapshot(tree.elements.clone());
                    return tree.elements;
                }
            }
        }
        if let Some((_, elements)) = crate::pilot::a11y::try_snapshot(&self.pilot).await {
            return elements;
        }
        let call = self.pilot.begin_call();
        match self
            .pilot
            .run_with_timeout(&call, ui_tree::UI_DUMP_COMMAND, UI_DUMP_TIMEOUT)
            .await
        {
            Ok(output) => {
                let elements = ui_tree::parse_ui_xml(&output.stdout_text());
                if elements.is_empty() {
                    self.pilot.cached_snapshot().unwrap_or_default()
                } else {
                    self.pilot.cache_snapshot(elements.clone());
                    elements
                }
            }
            Err(err) => {
                log::debug!("assistant: UI dump failed: {err}");
                self.pilot.cached_snapshot().unwrap_or_default()
            }
        }
    }

    /// Run one input command, mapping success to [`ExecOutcome`].
    ///
    /// A zero exit code is not enough: `am` and `monkey` report failures like
    /// `Error: Activity not started` on stdout while still exiting 0, so the
    /// output is checked for the known error markers too.
    async fn run_action(&self, command: String) -> ExecOutcome {
        match self.run(&command).await {
            Ok(output) if launch_output_failed(&output) => {
                ExecOutcome::Failed(output.trim().to_owned())
            }
            Ok(_) => ExecOutcome::Executed,
            Err(err) => ExecOutcome::Failed(err),
        }
    }

    /// Resolve `open <target>` to `(optional_expected_package, shell_commands)`.
    async fn open_package_and_commands(
        &self,
        target: &str,
    ) -> Result<(Option<String>, Vec<String>), String> {
        let target = target.trim();
        if target.is_empty() {
            return Err("open: empty target".to_owned());
        }
        let display = self.active_display();
        if let Some(resolved) = mesa_core::assistant::intents::resolve_open_intent(target) {
            let intent = resolved?;
            return Ok((
                None,
                vec![apps::intent_command_on_display(
                    &intent.action,
                    intent.data.as_deref(),
                    display,
                )],
            ));
        }
        if apps::looks_like_url(target) {
            let cmds = if let Some(id) = display {
                vec![apps::intent_command_on_display(
                    "android.intent.action.VIEW",
                    Some(target),
                    Some(id),
                )]
            } else {
                apps::view_url_command(target).map(|command| vec![command])?
            };
            return Ok((None, cmds));
        }
        let packages = self.installed_packages().await;
        let host_hit = self.resolve_app_on_host(target).await;
        let package = match host_hit {
            Some(package) if packages.iter().any(|installed| installed == &package) => package,
            _ => apps::resolve_open_target(target, &packages)?,
        };
        let cmds = if let Some(id) = display {
            apps::launch_app_on_display_command(&package, id).map(|command| vec![command])?
        } else {
            apps::launch_app_command(&package, None, None).map(|command| vec![command])?
        };
        Ok((Some(package), cmds))
    }

    /// Ask the host `PackageManager` for the launcher package of `target`.
    ///
    /// Sent as a correlated Android host request (`resolve_app`) to
    /// `MesaService` — never interpolated into a shell command.
    async fn resolve_app_on_host(&self, target: &str) -> Option<String> {
        let (req_id, receiver) = apps::register_label_lookup_correlated();
        let payload = format!("{req_id}\t{target}");
        self.pilot
            .emit_host_request(apps::RESOLVE_APP_HOST_REQUEST, &payload);
        let result = tokio::select! {
            biased;
            () = self.cancel.cancelled() => {
                apps::forget_label_lookup(&req_id);
                return None;
            }
            res = tokio::time::timeout(apps::LABEL_LOOKUP_TIMEOUT, receiver) => res,
        };
        match result {
            Ok(Ok(package)) if apps::looks_like_package(&package) => Some(package),
            Ok(_) => None,
            Err(_) => {
                apps::forget_label_lookup(&req_id);
                None
            }
        }
    }

    /// Poll the foreground activity briefly to confirm `expected_pkg` opened.
    async fn verify_foreground_package(&self, expected_pkg: &str) -> bool {
        for _ in 0..6 {
            let current = self.read_activity().await;
            if current.contains(expected_pkg) {
                return true;
            }
            let cancelled = tokio::select! {
                biased;
                () = self.cancel.cancelled() => true,
                () = tokio::time::sleep(Duration::from_millis(250)) => false,
            };
            if cancelled {
                return false;
            }
        }
        false
    }
}

impl PlannerDevice for PilotPlannerDevice {
    fn activity(&self) -> BoxFuture<'_, String> {
        Box::pin(self.read_activity())
    }

    fn elements(&self) -> BoxFuture<'_, Vec<ElementNode>> {
        Box::pin(async move {
            let elements = self.read_elements().await;
            let dialog_text = dialog_text_of(&elements);
            elements
                .iter()
                .enumerate()
                .map(|(index, element)| ui_element_to_node(element, index as u32 + 1, &dialog_text))
                .collect()
        })
    }

    fn read_activity_and_elements(&self) -> BoxFuture<'_, (String, Vec<ElementNode>)> {
        Box::pin(async move {
            let (activity, elements) = self.read_activity_and_elements_combined().await;
            let dialog_text = dialog_text_of(&elements);
            let nodes = elements
                .iter()
                .enumerate()
                .map(|(index, element)| ui_element_to_node(element, index as u32 + 1, &dialog_text))
                .collect();
            (activity, nodes)
        })
    }

    fn execute(&self, cmd: AssistantCmd) -> BoxFuture<'_, ExecOutcome> {
        Box::pin(async move {
            let display = self.active_display();
            // Fast path: persistent Shizuku `mesa-driver` (<5 ms taps/keys,
            // ~5 ms full-Unicode ACTION_SET_TEXT) with automatic `rish` fallback.
            if self.pilot.driver_available() {
                let drv = self.pilot.driver();
                let fast_res: Option<Result<u64, String>> = match &cmd {
                    AssistantCmd::Tap { x, y } => Some(drv.tap(*x, *y, display).await),
                    AssistantCmd::DoubleTap { x, y } => Some(drv.double_tap(*x, *y, display).await),
                    AssistantCmd::LongPress { x, y, duration_ms } => {
                        Some(drv.swipe(*x, *y, *x, *y, *duration_ms, display).await)
                    }
                    AssistantCmd::Swipe {
                        x1,
                        y1,
                        x2,
                        y2,
                        duration_ms,
                    } => Some(drv.swipe(*x1, *y1, *x2, *y2, *duration_ms, display).await),
                    AssistantCmd::Scroll { x, y, dx, dy } => {
                        Some(drv.swipe(*x, *y, x - dx, y - dy, 280, display).await)
                    }
                    AssistantCmd::TypeText { text } => {
                        if text.is_empty() {
                            return ExecOutcome::Executed;
                        }
                        Some(drv.set_text(text, display).await)
                    }
                    AssistantCmd::PressKey { key } => {
                        if let Some(code) = input::key_code_for_name(key) {
                            Some(drv.key(code, display).await)
                        } else {
                            None
                        }
                    }
                    _ => None,
                };
                if let Some(res) = fast_res {
                    match res {
                        Ok(_) => return ExecOutcome::Executed,
                        Err(err) => {
                            log::debug!("assistant driver action fallback ({err})");
                        }
                    }
                }
            }
            let commands: Vec<String> = match &cmd {
                AssistantCmd::Tap { x, y } => vec![input::tap_command(*x, *y, display)],
                AssistantCmd::DoubleTap { x, y } => vec![
                    input::tap_command(*x, *y, display),
                    input::tap_command(*x, *y, display),
                ],
                AssistantCmd::LongPress { x, y, duration_ms } => {
                    vec![input::swipe_command(
                        *x,
                        *y,
                        *x,
                        *y,
                        Some(*duration_ms),
                        display,
                    )]
                }
                AssistantCmd::Swipe {
                    x1,
                    y1,
                    x2,
                    y2,
                    duration_ms,
                } => {
                    vec![input::swipe_command(
                        *x1,
                        *y1,
                        *x2,
                        *y2,
                        Some(*duration_ms),
                        display,
                    )]
                }
                AssistantCmd::Scroll { x, y, dx, dy } => {
                    vec![input::swipe_command(
                        *x,
                        *y,
                        x - dx,
                        y - dy,
                        Some(300),
                        display,
                    )]
                }
                AssistantCmd::TypeText { text } => {
                    match input::type_text_commands(text, None, None, display, &[]) {
                        Ok(cmds) if !cmds.is_empty() => cmds,
                        Ok(_) => return ExecOutcome::Executed,
                        Err(err) => return ExecOutcome::Failed(err),
                    }
                }
                AssistantCmd::PressKey { key } => {
                    match input::press_key_repeat_command(key, 1, display) {
                        Ok(c) => vec![c],
                        Err(err) => return ExecOutcome::Failed(err),
                    }
                }
                AssistantCmd::Open { target } => {
                    let (expected_pkg, commands) =
                        match self.open_package_and_commands(target).await {
                            Ok(pair) => pair,
                            Err(err) => return ExecOutcome::Failed(err),
                        };
                    if display.is_none() {
                        if let Some(pkg) = expected_pkg.as_deref() {
                            let before = self.read_activity().await;
                            if before.contains(pkg) {
                                return ExecOutcome::Executed;
                            }
                        }
                    }
                    for command in commands {
                        let outcome = self.run_action(command).await;
                        if matches!(outcome, ExecOutcome::Failed(_)) {
                            return outcome;
                        }
                    }
                    if display.is_none() {
                        if let Some(pkg) = expected_pkg.as_deref() {
                            if !self.verify_foreground_package(pkg).await {
                                return ExecOutcome::Failed(format!(
                                    "launched {pkg}, but it did not come to the foreground"
                                ));
                            }
                        }
                    }
                    return ExecOutcome::Executed;
                }
                AssistantCmd::Intent { action, data } => {
                    let resolved = match mesa_core::assistant::intents::validate_intent(
                        action,
                        data.as_deref(),
                    ) {
                        Ok(resolved) => resolved,
                        Err(err) => return ExecOutcome::Failed(err),
                    };
                    let command = apps::intent_command_on_display(
                        &resolved.action,
                        resolved.data.as_deref(),
                        display,
                    );
                    return self.run_action(command).await;
                }
                AssistantCmd::Wait { ms } => {
                    let delay = Duration::from_millis(u64::from((*ms).min(10_000)));
                    let cancelled = tokio::select! {
                        biased;
                        () = self.cancel.cancelled() => true,
                        () = tokio::time::sleep(delay) => false,
                    };
                    return if cancelled {
                        ExecOutcome::Denied
                    } else {
                        ExecOutcome::Executed
                    };
                }
                AssistantCmd::Inspect { .. } => {
                    let _ = self.read_elements().await;
                    return ExecOutcome::Executed;
                }
                AssistantCmd::Say { .. } | AssistantCmd::Done { .. } | AssistantCmd::Draw(_) => {
                    return ExecOutcome::Executed;
                }
                AssistantCmd::TapElement { .. }
                | AssistantCmd::TapTarget { .. }
                | AssistantCmd::LongPressElement { .. }
                | AssistantCmd::TypeElement { .. } => {
                    return ExecOutcome::Failed(
                        "target element must be resolved to verified coordinates before execution"
                            .to_owned(),
                    );
                }
            };
            if commands.is_empty() {
                return ExecOutcome::Failed("no device command generated".to_owned());
            }
            let mut last = ExecOutcome::Executed;
            for (idx, command) in commands.iter().enumerate() {
                if matches!(cmd, AssistantCmd::DoubleTap { .. }) && idx > 0 {
                    tokio::time::sleep(Duration::from_millis(80)).await;
                }
                last = self.run_action(command.clone()).await;
                if matches!(last, ExecOutcome::Failed(_)) {
                    return last;
                }
            }
            last
        })
    }

    fn confirm(&self, confirm_id: String, summary: String, reason: String) -> BoxFuture<'_, bool> {
        Box::pin(async move {
            let Some(worker_tx) = self.worker_tx.as_ref() else {
                // Fail closed when no session actor is attached.
                log::warn!(
                    "assistant confirmation {confirm_id} refused: no session worker channel"
                );
                return false;
            };
            let (reply_tx, reply_rx) = oneshot::channel();
            let event = AssistantWorkerEvent::ConfirmRequested {
                run_id: self.run_id,
                confirm_id: confirm_id.clone(),
                summary,
                reason,
                countdown_s: CONFIRM_TIMEOUT.as_secs(),
                reply: reply_tx,
            };
            let sent = tokio::select! {
                biased;
                () = self.cancel.cancelled() => false,
                res = worker_tx.send(event.scoped(&self.cancel)) => res.is_ok(),
            };
            if !sent {
                return false;
            }
            tokio::select! {
                biased;
                () = self.cancel.cancelled() => false,
                res = tokio::time::timeout(CONFIRM_TIMEOUT, reply_rx) => match res {
                    Ok(Ok(approved)) => approved,
                    Ok(Err(_)) => false,
                    Err(_) => {
                        log::info!("confirmation {confirm_id} timed out; denied");
                        false
                    }
                }
            }
        })
    }

    fn frame_seq(&self) -> u64 {
        self.ring.as_ref().map_or(0, FrameRing::newest_seq)
    }

    fn capture_fresh_frame(&self) -> BoxFuture<'_, Option<ScreenFrame>> {
        Box::pin(async move {
            let captured = self.capture_on_demand_frame().await;
            if captured.is_some() {
                return captured;
            }
            // If the frame matched the previous screen identically, the ring
            // dropped the duplicate; return the still-valid newest frame.
            self.ring.as_ref().and_then(FrameRing::newest_if_fresh)
        })
    }

    fn wait_screen_change(&self, after_seq: u64) -> BoxFuture<'_, bool> {
        Box::pin(async move {
            // Event-driven settle (#4): when the persistent driver is live,
            // wake the millisecond an AccessibilityEvent fires instead of
            // sleeping blindly for SETTLE_TIMEOUT.
            if self.pilot.driver().is_connected() {
                let drv = self.pilot.driver();
                let before = drv.last_ui_version();
                let wait_ms = if self.fast.load(std::sync::atomic::Ordering::Acquire) {
                    250
                } else {
                    450
                };
                let changed = tokio::select! {
                    biased;
                    () = self.cancel.cancelled() => return false,
                    res = drv.wait_change(before, wait_ms) => matches!(res, Ok(Some(_))),
                };
                if changed {
                    let _ = self.capture_on_demand_frame().await;
                    return true;
                }
            }
            let Some(ring) = self.ring.as_ref() else {
                return false;
            };
            if ring.projection_only() {
                let timeout = crate::assistant::planner::SETTLE_TIMEOUT;
                return tokio::select! {
                    biased;
                    () = self.cancel.cancelled() => false,
                    res = ring.wait_after(after_seq, true, timeout) => res.is_some(),
                };
            }
            let delay = if self.fast.load(std::sync::atomic::Ordering::Acquire) {
                Duration::from_millis(65)
            } else {
                ON_DEMAND_SETTLE_DELAY
            };
            // Reuse a change already captured by the live loop. Only pay for
            // another Shizuku round trip if the loop did not see a change.
            tokio::select! {
                biased;
                () = self.cancel.cancelled() => return false,
                res = ring.wait_after(after_seq, true, delay) => {
                    if res.is_some() {
                        return true;
                    }
                }
            }
            if let Some(frame) = self.capture_on_demand_frame().await {
                if frame.seq > after_seq && frame.changed {
                    return true;
                }
            }
            tokio::select! {
                biased;
                () = self.cancel.cancelled() => false,
                res = ring.wait_after(after_seq, true, Duration::from_millis(250)) => {
                    res.is_some()
                }
            }
        })
    }
}

/// Screen size derived from element bounds (`cx + width / 2`, `cy + height / 2`).
///
/// Previously multiplied `cx * 2 + width`, which doubled actual display sizes.
pub fn screen_size_from(elements: &[ElementNode]) -> (i32, i32) {
    elements
        .iter()
        .map(|element| {
            let right = element.cx.saturating_add(element.width.max(0) / 2);
            let bottom = element.cy.saturating_add(element.height.max(0) / 2);
            (right, bottom)
        })
        .fold((0, 0), |(w, h), (ew, eh)| (w.max(ew), h.max(eh)))
}

/// Text of a dialog/sheet/alert surrounding the elements, if the screen has one.
///
/// A dialog is a node whose class name ends in `Dialog`, `AlertDialog`,
/// `BottomSheet` or `PopupWindow`; its text labels are joined for context.
fn dialog_text_of(elements: &[UiElement]) -> String {
    const DIALOG_HINTS: [&str; 4] = ["Dialog", "AlertDialog", "BottomSheet", "PopupWindow"];
    let mut texts: Vec<&str> = Vec::new();
    for element in elements {
        let role = element.class_name.rsplit('.').next().unwrap_or("");
        if DIALOG_HINTS.iter().any(|hint| role.contains(hint)) {
            for label in [&element.text, &element.content_desc] {
                if !label.is_empty() {
                    texts.push(label);
                }
            }
        }
    }
    texts.join(" ")
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use tempfile::TempDir;
    use tokio_util::sync::CancellationToken;

    use super::*;
    use crate::pilot::rish::{RishFuture, RishOutput, RishRunner, DEFAULT_APP_ID};

    /// Records every shell command the device adapter issues and simulates the
    /// launched package becoming foreground so post-launch verification passes.
    #[derive(Default)]
    struct RecordingRunner {
        calls: Mutex<Vec<String>>,
        foreground: Mutex<String>,
    }

    impl RecordingRunner {
        fn calls(&self) -> Vec<String> {
            self.calls.lock().expect("calls").clone()
        }
    }

    impl RishRunner for RecordingRunner {
        fn run_shell<'a>(&'a self, cmd: &'a str, _cancel: &'a CancellationToken) -> RishFuture<'a> {
            Box::pin(async move {
                self.calls.lock().expect("calls").push(cmd.to_owned());
                let stdout: Vec<u8> = if cmd == "pm list packages" {
                    b"package:com.google.android.youtube\n\
                      package:com.spotify.music\n\
                      package:com.facebook.katana\n\
                      package:com.facebook.orca\n\
                      package:com.twitter.android\n\
                      package:com.zhiliaoapp.musically\n"
                        .to_vec()
                } else if cmd.contains("am start") {
                    for pkg in [
                        "com.google.android.youtube",
                        "com.spotify.music",
                        "com.facebook.katana",
                        "com.facebook.orca",
                        "com.twitter.android",
                        "com.zhiliaoapp.musically",
                    ] {
                        if cmd.contains(pkg) {
                            *self.foreground.lock().expect("fg") = pkg.to_owned();
                            break;
                        }
                    }
                    Vec::new()
                } else if cmd == apps::CURRENT_ACTIVITY_COMMAND {
                    let pkg = self.foreground.lock().expect("fg").clone();
                    if pkg.is_empty() {
                        Vec::new()
                    } else {
                        format!("mResumedActivity: ActivityRecord{{0 u0 {pkg}/.Main t1}}")
                            .into_bytes()
                    }
                } else {
                    Vec::new()
                };
                Ok(RishOutput {
                    code: 0,
                    stdout,
                    stderr: String::new(),
                })
            })
        }
    }

    fn rig() -> (PilotPlannerDevice, Arc<RecordingRunner>, TempDir) {
        let dir = TempDir::new().expect("temp dir");
        let runner = Arc::new(RecordingRunner::default());
        let pilot = Arc::new(PilotService::with_runner(
            dir.path(),
            DEFAULT_APP_ID,
            runner.clone(),
        ));
        (PilotPlannerDevice::new(pilot), runner, dir)
    }

    #[tokio::test]
    async fn act_mode_resolves_youtube_and_launches_it() {
        let (device, runner, _dir) = rig();
        let outcome = device
            .execute(AssistantCmd::Open {
                target: "YouTube".to_owned(),
            })
            .await;
        assert!(
            !matches!(outcome, ExecOutcome::Failed(_)),
            "open YouTube must not fail: {outcome:?}"
        );
        let calls = runner.calls();
        assert!(
            calls
                .iter()
                .any(|call| call.contains("com.google.android.youtube")),
            "YouTube must resolve to its real package: {calls:?}"
        );
        assert!(
            !calls.iter().any(|call| call.contains("monkey -p YouTube")),
            "the friendly name must never reach monkey: {calls:?}"
        );
    }

    #[tokio::test]
    async fn unknown_app_lists_packages_and_reports_when_missing() {
        let (device, runner, _dir) = rig();
        // Installed: matched through `pm list packages`.
        device
            .execute(AssistantCmd::Open {
                target: "Spotify".to_owned(),
            })
            .await;
        assert!(runner
            .calls()
            .iter()
            .any(|call| call.contains("com.spotify.music")));
        // Not installed: a clear message, never a silent no-op.
        let outcome = device
            .execute(AssistantCmd::Open {
                target: "Zzznothing".to_owned(),
            })
            .await;
        match outcome {
            ExecOutcome::Failed(message) => {
                assert!(message.contains("App 'Zzznothing' is not installed."))
            }
            other => panic!("expected a failure, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn facebook_opens_katana_not_messenger() {
        let (device, runner, _dir) = rig();
        let outcome = device
            .execute(AssistantCmd::Open {
                target: "Facebook".to_owned(),
            })
            .await;
        assert!(
            !matches!(outcome, ExecOutcome::Failed(_)),
            "open Facebook must not fail: {outcome:?}"
        );
        let calls = runner.calls();
        let launch = calls
            .iter()
            .find(|call| call.contains("am start"))
            .unwrap_or_else(|| panic!("Facebook must launch something: {calls:?}"));
        assert!(
            launch.contains("com.facebook.katana"),
            "Facebook must launch com.facebook.katana: {calls:?}"
        );
        assert!(
            !launch.contains("com.facebook.orca"),
            "Facebook must never launch Messenger: {calls:?}"
        );
    }

    #[tokio::test]
    async fn x_and_tiktok_launch_their_real_packages() {
        let (device, runner, _dir) = rig();
        for (target, package) in [
            ("X", "com.twitter.android"),
            ("TikTok", "com.zhiliaoapp.musically"),
        ] {
            let outcome = device
                .execute(AssistantCmd::Open {
                    target: target.to_owned(),
                })
                .await;
            assert!(
                !matches!(outcome, ExecOutcome::Failed(_)),
                "open {target} must not fail: {outcome:?}"
            );
            assert!(
                runner
                    .calls()
                    .iter()
                    .any(|call| call.contains(package) && call.contains("am start")),
                "open {target} must launch {package}: {:?}",
                runner.calls()
            );
        }
    }

    #[tokio::test]
    async fn urls_open_through_the_view_intent() {
        let (device, runner, _dir) = rig();
        device
            .execute(AssistantCmd::Open {
                target: "https://example.com/watch?v=1".to_owned(),
            })
            .await;
        assert!(runner.calls().iter().any(|call| call
            == "am start -a android.intent.action.VIEW -d 'https://example.com/watch?v=1'"));
    }

    fn element(class_name: &str, text: &str) -> UiElement {
        UiElement {
            ref_id: "e1".to_owned(),
            text: text.to_owned(),
            content_desc: String::new(),
            resource_id: String::new(),
            class_name: class_name.to_owned(),
            clickable: true,
            long_clickable: false,
            scrollable: false,
            focusable: true,
            enabled: true,
            checked: false,
            focused: false,
            password: false,
            bounds: (0, 0, 100, 100),
        }
    }

    #[test]
    fn dialog_text_is_collected_from_dialog_nodes() {
        let elements = vec![
            element("android.widget.FrameLayout", "body"),
            element("android.app.AlertDialog", "Delete this chat?"),
            element("android.widget.Button", "Delete"),
        ];
        assert_eq!(dialog_text_of(&elements), "Delete this chat?");
    }

    #[test]
    fn no_dialog_means_no_dialog_text() {
        let elements = vec![element("android.widget.Button", "Send")];
        assert!(dialog_text_of(&elements).is_empty());
    }

    #[test]
    fn bottom_sheets_are_dialogs_too() {
        let elements = vec![element(
            "com.google.android.material.bottomsheet.BottomSheetDialog",
            "Share to",
        )];
        assert_eq!(dialog_text_of(&elements), "Share to");
    }

    #[test]
    fn hot_launch_warning_with_status_ok_is_not_a_failure() {
        let stdout = "Starting: Intent { cmp=com.facebook.katana/.LoginActivity }\n\
             Warning: Activity not started, its current task has been brought to the front\n\
             Status: ok\nLaunchState: HOT\n\
             Activity: com.facebook.katana/.activity.FbMainTabActivity\n\
             TotalTime: 127\nWaitTime: 129\nComplete";
        assert!(!launch_output_failed(stdout));
    }

    #[test]
    fn delivered_intent_warning_with_status_ok_is_not_a_failure() {
        let stdout = "Warning: Activity not started, intent has been delivered to currently \
             running top-most instance.\nStatus: ok";
        assert!(!launch_output_failed(stdout));
    }

    #[test]
    fn real_am_start_errors_still_fail() {
        assert!(launch_output_failed(
            "Error: Activity not started, unable to resolve Intent"
        ));
        assert!(launch_output_failed(
            "Error type 3: Activity class does not exist."
        ));
        assert!(launch_output_failed("No activities found to run"));
        assert!(launch_output_failed("java.lang.SecurityException: denied"));
        assert!(launch_output_failed("Activity not started"));
    }

    #[tokio::test]
    async fn open_shortcut_and_explicit_intent_run_am_start() {
        let (device, runner, _dir) = rig();
        let outcome = device
            .execute(AssistantCmd::Open {
                target: "settings:wifi".to_owned(),
            })
            .await;
        assert_eq!(outcome, ExecOutcome::Executed);
        let outcome = device
            .execute(AssistantCmd::Intent {
                action: "VIEW".to_owned(),
                data: Some("https://mesa.app".to_owned()),
            })
            .await;
        assert_eq!(outcome, ExecOutcome::Executed);
        let calls = runner.calls();
        assert!(
            calls
                .iter()
                .any(|c| c.contains("am start -a android.settings.WIFI_SETTINGS")),
            "{calls:?}"
        );
        assert!(
            calls.iter().any(|c| {
                c.contains("am start -a android.intent.action.VIEW -d 'https://mesa.app'")
            }),
            "{calls:?}"
        );
    }
}
