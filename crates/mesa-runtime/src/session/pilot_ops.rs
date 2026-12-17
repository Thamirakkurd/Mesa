//! Actor-side `mesa-pilot` commands and Shizuku status publication.
//!
//! The Shizuku probe and every MCP tool call run on Tokio worker threads; the
//! actor only applies their small, non-secret results and keeps the UI badges
//! in sync.

use mesa_core::new_id;
use mesa_proto::{
    ClientBody, DaemonBody, PilotSelfTestReport, PilotSelfTestStep, PilotStatus, ShizukuStatus,
};
use tokio::sync::mpsc::UnboundedSender;
use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken;

use super::{AuxEvent, Session};
use crate::config::HOST_EVENT_PILOT_ACTIVE;
use crate::conv_writer::ConvCmd;

/// One automatic return to Mesa still running off the actor, kept until its
/// completion is applied (see `Session::begin_auto_return`).
pub(super) struct PilotReturnHold {
    /// Session whose queue waits for the return; it counts as busy meanwhile.
    /// Cleared when that chat is deleted: the return keeps running, keeps its
    /// keep-alive slot and stays cancellable until it completes, but it no
    /// longer keeps any session busy and drains nothing when it finishes.
    session_id: Option<String>,
    /// The return's cancellation token. User Stop reaches it through the
    /// registered call; teardown cancels it directly.
    token: CancellationToken,
}

/// Delivers one automatic return's completion exactly once.
///
/// Dropping it unsent (a panicking or aborted worker) reports a failure
/// instead, so a hold can never strand its session or its keep-alive slot.
struct ReturnReporter {
    tx: UnboundedSender<AuxEvent>,
    hold: u64,
    sent: bool,
}

impl ReturnReporter {
    fn send(mut self, result: Result<String, String>) {
        self.sent = true;
        let _ = self.tx.send(AuxEvent::PilotReturned {
            hold: self.hold,
            result,
        });
    }
}

impl Drop for ReturnReporter {
    fn drop(&mut self) {
        if !self.sent {
            let _ = self.tx.send(AuxEvent::PilotReturned {
                hold: self.hold,
                result: Err("the return to Mesa ended without a result".to_owned()),
            });
        }
    }
}

impl Session {
    /// Dispatch the two pilot control bodies; other commands are ignored.
    pub(super) async fn on_pilot_command(&mut self, body: ClientBody) {
        match body {
            ClientBody::CheckShizuku => self.check_shizuku(),
            ClientBody::StopPilot => self.stop_pilot().await,
            ClientBody::ProvisionShizuku => self.provision_shizuku().await,
            ClientBody::ImportShizukuDex => self.request_shizuku_dex_import().await,
            ClientBody::SetPilotOverlay { enabled } => self.set_pilot_overlay(enabled).await,
            ClientBody::TestBackgroundPilot => self.start_background_pilot_test().await,
            _ => {}
        }
    }

    /// Handle a notification/overlay action forwarded by the host shim
    /// (`stop` / `back_to_mesa` via JNI `nativePilotAction`).
    pub(super) async fn on_pilot_action(&mut self, action: String) {
        // Pilot Live acknowledgements and presses carry their run id.
        if action.starts_with("live_") {
            self.on_pilot_live_action(&action).await;
            return;
        }
        if action.starts_with("session_") {
            self.on_pilot_session_action(&action);
            return;
        }
        match action.as_str() {
            "stop" => {
                // Same policy as the foreground button (see `apply_user_stop`).
                self.apply_user_stop().await;
            }
            "back_to_mesa" => {
                // Best-effort and off the actor: the 5s bound lives in the
                // spawned task so the actor never stalls on `rish`.
                let pilot = self.shared.pilot();
                tokio::spawn(async move {
                    if let Err(err) = pilot
                        .return_to_mesa(crate::pilot::AUTO_RETURN_TIMEOUT)
                        .await
                    {
                        log::warn!("return_to_mesa from the host action failed: {err}");
                    }
                });
            }
            _ => log::debug!("ignoring unknown pilot action from the host"),
        }
    }

    /// Persist and publish the overlay-pill toggle. The host shim owns the
    /// `SYSTEM_ALERT_WINDOW` permission dance (`open_overlay_settings`).
    async fn set_pilot_overlay(&mut self, enabled: bool) {
        self.pilot.overlay = enabled;
        if !enabled {
            // Pill Off ends a Pilot Live run: its pill and outline go with it.
            self.cancel_pilot_live();
            self.cancel_pilot_session();
        }
        self.conv(ConvCmd::SetMeta {
            key: "pilot_overlay".to_owned(),
            value: Some(if enabled {
                "1".to_owned()
            } else {
                "0".to_owned()
            }),
        });
        let host = &self.shared.transport;
        let _ = host.host_request("pilot_overlay", if enabled { "1" } else { "0" });
        self.emit_setting_patch("pilot_overlay", enabled.to_string())
            .await;
    }

    /// Load the persisted overlay toggle once on cold start, then tell the
    /// host shim so a previously granted pill re-arms without a UI visit.
    pub(super) async fn load_pilot_overlay(&mut self) {
        let (reply, receiver) = oneshot::channel();
        self.conv(ConvCmd::GetMeta {
            key: "pilot_overlay".to_owned(),
            reply,
        });
        if let Ok(Ok(Some(value))) = receiver.await {
            self.pilot.overlay = matches!(value.trim(), "1" | "true");
        }
        if self.pilot.overlay {
            let _ = self.shared.transport.host_request("pilot_overlay", "1");
        }
    }

    /// Re-mirror the latest host lifecycle flags into pilot diagnostics.
    ///
    /// `Shared::set_host_status` already mirrors at report time; the
    /// session health tick calls this too so the pilot cell provably
    /// tracks the snapshot the HUD is publishing.
    pub(super) fn sync_pilot_host_state(&self) {
        let host = self.shared.host_status();
        self.shared
            .pilot()
            .set_host_state(host.fgs_active, host.ui_foreground);
    }

    /// Whether a live turn or an automatic return still owns `session_id`.
    ///
    /// A return keeps its session busy until its completion is applied, so
    /// queued and fresh sends wait behind it instead of overtaking it, and
    /// Table, Orchestrator and steer starts refuse the session the same way
    /// they refuse a running turn.
    pub(super) fn session_busy(&self, session_id: &str) -> bool {
        self.gens.values().any(|gen| gen.session_id == session_id)
            || self
                .pilot_returns
                .values()
                .any(|hold| hold.session_id.as_deref() == Some(session_id))
    }

    /// Finish-of-turn pilot decision, taken on the actor and never awaited.
    ///
    /// Consumes only the left-Mesa record this turn owns: its own `LiveGen`
    /// record, its generation-tagged service record (API tool loop), or the
    /// shared untagged slot (harness/bridge path, which carries no
    /// generation identity at dispatch). Tagged records of other in-flight
    /// turns are left untouched, and the untagged slot is only taken when
    /// this turn is untagged itself or no other harness turn is live (see
    /// [`should_take_untagged`]), so a finishing API turn never steals the
    /// return of a concurrently running harness turn. A turn the user stopped
    /// (`user_stopped`) never returns automatically.
    ///
    /// When a return is owed and Shizuku is connected, this starts it off the
    /// actor and returns `true`: the caller then releases the turn through
    /// [`Self::release_turn`], which keeps the session busy and the turn's
    /// keep-alive slot held until the completion arrives. Otherwise the host
    /// notification/pill is settled here (a screenshot-only turn would
    /// otherwise leave the Live Update up forever) and this returns `false`.
    /// With Shizuku down the return command could only fail, so nothing is held.
    pub(super) fn begin_auto_return(
        &mut self,
        session_id: &str,
        gen_tag: Option<&str>,
        own_left: bool,
        other_untagged_live: bool,
        user_stopped: bool,
    ) -> bool {
        let pilot = self.shared.pilot();
        // Teardown never starts a return: a turn that left Mesa while the
        // daemon shuts down is finalized without one (see `teardown`).
        if user_stopped || self.tearing_down {
            // The user took manual control (or teardown is running): no
            // delayed return, and nothing of this turn's records survives to
            // trigger one later.
            if let Some(tag) = gen_tag {
                let _ = pilot.take_left_mesa_for(Some(tag));
            }
            if !pilot.is_stoppable() {
                pilot.emit_status(crate::pilot::PilotStatusUpdate::cleared());
            }
            return false;
        }
        let tagged = match gen_tag {
            Some(tag) => pilot.take_left_mesa_for(Some(tag)),
            None => false,
        };
        let untagged =
            should_take_untagged(gen_tag, other_untagged_live) && pilot.take_left_mesa_for(None);
        let owed = own_left || tagged || untagged;
        // With Shizuku down the return command is a no-op, so nothing is held.
        if owed && pilot.status().state.connected() {
            self.start_pilot_return(session_id);
            return true;
        }
        if owed {
            log::debug!("auto return_to_mesa skipped: Shizuku is not connected");
        }
        if !pilot.is_stoppable() {
            pilot.emit_status(crate::pilot::PilotStatusUpdate::cleared());
        }
        false
    }

    /// Start one bounded return to Mesa on a worker task and hold `session_id`
    /// until its completion is applied.
    ///
    /// The call is registered before anything is spawned, so a user Stop
    /// reaches the return even while it waits for the shell lock. The worker
    /// reports through [`AuxEvent::PilotReturned`] on every exit path.
    fn start_pilot_return(&mut self, session_id: &str) {
        let pilot = self.shared.pilot();
        let call = pilot.begin_call();
        self.next_pilot_return = self.next_pilot_return.wrapping_add(1);
        let hold = self.next_pilot_return;
        self.pilot_returns.insert(
            hold,
            PilotReturnHold {
                session_id: Some(session_id.to_owned()),
                token: call.token.clone(),
            },
        );
        let reporter = ReturnReporter {
            tx: self.aux_tx.clone(),
            hold,
            sent: false,
        };
        tokio::spawn(async move {
            let result = pilot
                .return_to_mesa_for_call(&call, crate::pilot::AUTO_RETURN_TIMEOUT)
                .await;
            // Unregister before reporting: the actor clears the host state only
            // when no stoppable run is live, and it may read that right away.
            drop(call);
            reporter.send(result);
        });
    }

    /// Settle one finished turn's session and keep-alive slot.
    ///
    /// With no return pending, the queued next turn starts first, then the
    /// host state is synced and the slot released, so the next turn takes its
    /// own slot before this one drops it (no WakeLock gap). With a return
    /// pending, the session stays busy and the slot stays held: the completion
    /// in [`Self::on_pilot_returned`] does the drain and the release, once.
    pub(super) async fn release_turn(&mut self, session_id: &str, held: bool) {
        if held {
            self.sync_pilot_status().await;
            return;
        }
        self.drain_session(session_id).await;
        self.sync_pilot_status().await;
        self.keepalive_end();
    }

    /// Apply one automatic return's completion, exactly once per hold.
    ///
    /// The hold is removed first. A hold still attached to a session drains
    /// that session's queue once. Then the host state is settled and this
    /// hold's keep-alive slot is released, so a queued turn acquires its slot
    /// before this one drops it. A detached hold (its chat was deleted) drains
    /// nothing; the slot is still released here, exactly once.
    ///
    /// A completion whose hold is not pending (already applied, or forgotten
    /// by teardown) changes nothing at all: it cannot drain a queue, release a
    /// slot or clear the status of a newer run.
    pub(super) async fn on_pilot_returned(&mut self, hold: u64, result: Result<String, String>) {
        let Some(entry) = self.pilot_returns.remove(&hold) else {
            log::debug!("ignoring a completion for return hold {hold}, which is not pending");
            return;
        };
        if let Err(err) = &result {
            log::warn!("auto return_to_mesa at finalize failed: {err}");
        }
        if let Some(session_id) = entry.session_id.as_deref() {
            self.drain_session(session_id).await;
        }
        let pilot = self.shared.pilot();
        if !pilot.is_stoppable() {
            pilot.emit_status(crate::pilot::PilotStatusUpdate::cleared());
        }
        self.sync_pilot_status().await;
        self.keepalive_end();
    }

    /// Teardown step one: cancel every tracked automatic return without
    /// waiting for it. Runs before any finalizer awaits, so no return that is
    /// still running can outlive the teardown's own bookkeeping.
    pub(super) fn cancel_pilot_returns(&self) {
        for hold in self.pilot_returns.values() {
            hold.token.cancel();
        }
    }

    /// Teardown step two: cancel what is still tracked, release each hold's
    /// keep-alive slot once and forget it. Never drains a queue. The worker's
    /// own completion then finds no hold and changes nothing.
    pub(super) fn end_pilot_returns(&mut self) {
        let holds = std::mem::take(&mut self.pilot_returns);
        for hold in holds.into_values() {
            hold.token.cancel();
            self.keepalive_end();
        }
    }

    /// A deleted chat's automatic returns keep running, so Mesa still comes
    /// back to the foreground. Each hold is detached rather than removed: it
    /// stays cancellable by Stop and teardown and keeps blocking a backup
    /// restore until its completion is applied, and it keeps its keep-alive
    /// slot until then. It no longer keeps any session busy and drains
    /// nothing when it finishes.
    pub(super) fn orphan_pilot_returns(&mut self, session_id: &str) {
        for hold in self.pilot_returns.values_mut() {
            if hold.session_id.as_deref() == Some(session_id) {
                hold.session_id = None;
            }
        }
    }

    /// Take one host foreground keep-alive slot for a starting run.
    ///
    /// Every fresh live generation takes a slot in `insert_live_gen` (API,
    /// harness, section and table seats share that one insertion point);
    /// the background self-test takes its own slot the same way. The host
    /// is notified only on the `0 -> 1` edge, so overlapping runs share a
    /// single WakeLock hold and notification update.
    pub(super) fn keepalive_begin(&mut self) {
        self.set_keepalive_count(self.pilot.keepalive_count.saturating_add(1));
    }

    /// Release one keep-alive slot at a run's finalize (Complete, Error or
    /// Cancelled — the chat, section and table paths all funnel through
    /// `finalize_gen`). The host is notified only on the `1 -> 0` edge.
    pub(super) fn keepalive_end(&mut self) {
        self.set_keepalive_count(self.pilot.keepalive_count.saturating_sub(1));
    }

    /// Store the next keep-alive count and report any zero-crossing edge.
    fn set_keepalive_count(&mut self, next: u32) {
        let prev = self.pilot.keepalive_count;
        self.pilot.keepalive_count = next;
        if let Some(value) = keepalive_transition(prev, next) {
            let result = self
                .shared
                .transport
                .host_event(HOST_EVENT_PILOT_ACTIVE, value as u32);
            if let Err(err) = result {
                log::error!("pilot active host event failed: {err}");
            }
        }
    }

    /// Provision `files/shizuku/` in Rust and publish every failure inline.
    async fn provision_shizuku(&mut self) {
        let pilot = self.shared.pilot();
        let client = self.http_client();
        let tx = self.aux_tx.clone();
        tokio::spawn(async move {
            let status = pilot.provision(&client).await;
            let _ = tx.send(AuxEvent::ShizukuStatus(status));
        });
        self.emit_notice("shizuku", true, "Installing Shizuku bridge…")
            .await;
    }

    /// Ask the host SAF for a `rish_shizuku.dex` (existing file-picker bridge).
    async fn request_shizuku_dex_import(&mut self) {
        let id = format!("shizuku-{}", new_id("pick"));
        self.pending_pick = Some((id.clone(), "shizuku".to_owned()));
        let _ = self.shared.transport.host_request("pick_file", &id);
        self.emit_notice("shizuku", true, "Waiting for the rish_shizuku.dex picker")
            .await;
    }

    /// Install an imported DEX (`chmod 400`, bound `rish`) and verify `uid`.
    pub(super) async fn on_shizuku_dex_picked(&mut self, path: &str) {
        let pilot = self.shared.pilot();
        let tx = self.aux_tx.clone();
        let source = std::path::PathBuf::from(path);
        tokio::spawn(async move {
            let status = pilot.import_dex(&source).await;
            let _ = tx.send(AuxEvent::ShizukuStatus(status));
        });
    }

    /// Run the zero-token background self-test off the actor thread.
    ///
    /// Single-flight: a second start frame while a test already runs
    /// is rejected (no second keep-alive slot, no second run). The
    /// accepted start takes one keep-alive slot for the whole run —
    /// released when the report lands via [`AuxEvent::PilotSelfTest`]
    /// — reads the live foreground-service flag from the host status,
    /// and lets the spawned task send the report back through a
    /// [`SelfTestReporter`], which guarantees a report lands even if
    /// the task panics or is aborted, so the slot and the running
    /// flag can never leak.
    async fn start_background_pilot_test(&mut self) {
        if self.pilot.selftest_running {
            log::debug!("background pilot self-test already running; duplicate start ignored");
            self.emit_notice("pilot", true, "Background pilot test already running")
                .await;
            return;
        }
        self.pilot.selftest_running = true;
        self.keepalive_begin();
        let pilot = self.shared.pilot();
        let fgs_active = self.shared.host_status().fgs_active;
        let mut reporter = SelfTestReporter::new(self.aux_tx.clone(), fgs_active);
        tokio::spawn(async move {
            let report = crate::pilot::selftest::run(&pilot, fgs_active).await;
            reporter.send(report);
        });
    }

    /// Apply one finished background self-test: clear the running
    /// flag, release the keep-alive slot, then publish the report
    /// timeline to the UI.
    pub(super) async fn on_pilot_selftest(&mut self, report: PilotSelfTestReport) {
        self.pilot.selftest_running = false;
        self.keepalive_end();
        self.emit(DaemonBody::PilotSelfTest(report)).await;
    }

    /// Probe `rish` off the actor thread and report through [`AuxEvent`].
    pub(super) fn check_shizuku(&self) {
        let pilot = self.shared.pilot();
        let tx = self.aux_tx.clone();
        tokio::spawn(async move {
            let status = pilot.refresh_status().await;
            let _ = tx.send(AuxEvent::ShizukuStatus(status));
        });
    }

    /// The one user-Stop policy, shared by the foreground button and the
    /// host notification / overlay action (both land here).
    ///
    /// Stops the requests that own pilot automation for good (not just their
    /// in-flight call), latches the CLI bridge when it was in use, drops the
    /// pending auto-return of what was stopped (other owners' records stay),
    /// and clears the live notification / pill. Safe to repeat; it never
    /// depends on a call being in flight. The separate Android stop-all-sessions
    /// action (`SessionCmd::StopSessions`) is intentionally not this.
    async fn apply_user_stop(&mut self) -> bool {
        let pilot = self.shared.pilot();
        let stopped = pilot.user_stop();
        pilot.emit_status(crate::pilot::PilotStatusUpdate::cleared());
        self.emit_pilot_status().await;
        stopped
    }

    /// Foreground Stop: stop the automation and tell the user what happened.
    async fn stop_pilot(&mut self) {
        let stopped = self.apply_user_stop().await;
        if stopped {
            self.emit_notice("pilot", true, "Pilot automation stopped")
                .await;
        } else {
            self.emit_notice("pilot", true, "No pilot automation running")
                .await;
        }
    }

    /// Apply one background probe result and replay the app snapshot.
    ///
    /// A first `Connected` result auto-enables `mesa-pilot` (unless the user
    /// switched it off explicitly) and rewrites both harness MCP configs.
    pub(super) async fn on_shizuku_status(&mut self, status: ShizukuStatus) {
        let became_connected = !self.pilot.shizuku.state.connected() && status.state.connected();
        self.pilot.shizuku = status;
        self.emit_pilot_status().await;
        if self.pilot.shizuku.state.connected() {
            let _ = self.on_connected(became_connected).await;
        }
        self.send_app_snapshot().await;
    }

    /// Publish the cached bridge status plus the live stoppable-run flag.
    pub(super) async fn emit_pilot_status(&mut self) {
        let active = self.shared.pilot().is_stoppable();
        self.pilot.active = active;
        let status = PilotStatus {
            shizuku: self.pilot.shizuku.clone(),
            active,
        };
        self.emit(DaemonBody::PilotStatus(status)).await;
    }

    /// Cheap diff beat: publish only when the bridge or stoppable flag changed.
    pub(super) async fn sync_pilot_status(&mut self) {
        let pilot = self.shared.pilot();
        let active = pilot.is_stoppable();
        let status = pilot.status();
        if active == self.pilot.active && status == self.pilot.shizuku {
            return;
        }
        let became_connected = !self.pilot.shizuku.state.connected() && status.state.connected();
        self.pilot.active = active;
        self.pilot.shizuku = status;
        self.emit_pilot_status().await;
        if became_connected {
            let enabled = self.on_connected(true).await;
            if enabled {
                self.send_app_snapshot().await;
            }
        }
    }

    /// Whether `builtin-mesa-pilot` is enabled for newly spawned CLI harnesses.
    pub(super) async fn is_pilot_capable_harness(&mut self) -> bool {
        if let Some(data) = self.load_app_data().await {
            let enabled = data
                .mcp_servers
                .iter()
                .any(|server| server.is_pilot() && server.enabled);
            self.pilot.mcp_enabled = Some(enabled);
            return enabled;
        }
        self.pilot
            .mcp_enabled
            .unwrap_or_else(|| self.shared.pilot().status().state.connected())
    }

    /// Shared connect hook: auto-enable the built-in server and rewrite configs.
    ///
    /// Returns whether the built-in row was flipped on this pass.
    async fn on_connected(&mut self, became_connected: bool) -> bool {
        let enabled = self.auto_enable_pilot().await;
        if became_connected || enabled {
            self.sync_mcp_configs().await;
        }
        enabled
    }
}

/// Sends the self-test report back to the actor exactly once.
///
/// The spawned task owns one for the whole run; if that task panics
/// or is aborted before [`Self::send`], `Drop` sends a failed report
/// instead — the actor then still clears the running flag and
/// releases the keep-alive slot. `UnboundedSender::send` is
/// synchronous, so `Drop` can use it.
struct SelfTestReporter {
    tx: tokio::sync::mpsc::UnboundedSender<AuxEvent>,
    fgs_active: bool,
    sent: bool,
}

impl SelfTestReporter {
    fn new(tx: tokio::sync::mpsc::UnboundedSender<AuxEvent>, fgs_active: bool) -> Self {
        Self {
            tx,
            fgs_active,
            sent: false,
        }
    }

    fn send(&mut self, report: PilotSelfTestReport) {
        self.sent = true;
        let _ = self.tx.send(AuxEvent::PilotSelfTest(report));
    }
}

impl Drop for SelfTestReporter {
    fn drop(&mut self) {
        if self.sent {
            return;
        }
        let report = PilotSelfTestReport {
            passed: false,
            fgs_active: self.fgs_active,
            steps: vec![PilotSelfTestStep {
                name: "selftest".to_owned(),
                ok: false,
                ms: 0,
                detail: "self-test task ended before reporting".to_owned(),
            }],
        };
        let _ = self.tx.send(AuxEvent::PilotSelfTest(report));
    }
}

/// Whether a finishing turn may consume the shared untagged left-Mesa
/// slot. The slot belongs to CLI-harness MCP bridge calls (untagged at
/// dispatch), so only an untagged turn itself — or a tagged turn when no
/// other harness turn is live — may take it; a tagged API turn finishing
/// while a harness turn runs must leave the slot for that turn.
pub(super) fn should_take_untagged(gen_tag: Option<&str>, other_untagged_live: bool) -> bool {
    gen_tag.is_none() || !other_untagged_live
}

/// Host value for one `keepalive_count` change: `Some(1)` on the
/// `0 -> positive` edge, `Some(0)` on the `positive -> 0` edge, `None`
/// for every other change (overlapping runs and no-op releases).
pub(super) fn keepalive_transition(prev: u32, next: u32) -> Option<i32> {
    if prev == 0 && next > 0 {
        Some(1)
    } else if prev > 0 && next == 0 {
        Some(0)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{mpsc as std_mpsc, Arc};

    use mesa_proto::{ClientBody, MessageStatus};
    use tokio::sync::mpsc;

    use super::{keepalive_transition, should_take_untagged};
    use crate::config::HOST_EVENT_PILOT_ACTIVE;
    use crate::generation::{GenEvent, GenEventKind};
    use crate::host::HostStatus;
    use crate::pilot::{CallScope, PilotOwner, PilotService};
    use crate::session::loop_tests::{connected_shizuku, GateRunner};
    use crate::session::{AuxEvent, Session};
    use crate::shared::Shared;
    use crate::transport::RecordingTransport;

    #[test]
    fn entered_foreground_only_on_background_resume() {
        let background = HostStatus {
            ui_foreground: false,
            ..HostStatus::default()
        };
        let foreground = HostStatus {
            ui_foreground: true,
            ..HostStatus::default()
        };
        assert!(Shared::entered_foreground(&background, &foreground));
        assert!(!Shared::entered_foreground(&foreground, &foreground));
        assert!(!Shared::entered_foreground(&foreground, &background));
        assert!(!Shared::entered_foreground(&background, &background));
    }

    #[tokio::test]
    async fn host_status_report_mirrors_into_pilot_diagnostics() {
        use crate::pilot::framing::{PilotError, PilotPhase};

        let transport = Arc::new(RecordingTransport::new());
        let dir = tempfile::tempdir().expect("tempdir");
        let shared = Arc::new(Shared::new(transport.clone(), dir.path().to_path_buf()));
        let (writer_tx, writer_rx) = std_mpsc::channel();
        drop(writer_rx);
        let (outbound_tx, _outbound_rx) = mpsc::channel(64);
        let session = Session::new(shared.clone(), writer_tx, outbound_tx);
        assert_eq!(shared.pilot().host_state(), (None, None));

        // The report path mirrors immediately; the session tick re-asserts it.
        let previous = shared.set_host_status(HostStatus {
            ui_foreground: false,
            battery_exempt: true,
            fgs_active: true,
        });
        assert!(!previous.ui_foreground);
        assert_eq!(shared.pilot().host_state(), (Some(true), Some(false)));
        let health = session.build_health();
        assert!(health.fgs_active);
        assert!(!health.ui_foreground);
        assert_eq!(shared.pilot().host_state(), (Some(true), Some(false)));

        let rendered = shared.pilot().annotate(PilotError {
            phase: PilotPhase::CommandTimeout,
            elapsed_ms: 7,
            fgs_active: None,
            ui_foreground: None,
            stderr_tail: String::new(),
            detail: "command timed out".to_owned(),
        });
        assert!(rendered.contains("(fgs=on, mesa=background)"), "{rendered}");
    }

    #[tokio::test]
    async fn background_finalize_posts_notification_except_on_cancel() {
        let notifications = |transport: &RecordingTransport| {
            transport
                .host_requests()
                .iter()
                .filter(|(kind, _)| kind == "notify")
                .count()
        };
        for (status, expect_notify) in [
            (MessageStatus::Complete, true),
            (MessageStatus::Error, true),
            (MessageStatus::Cancelled, false),
        ] {
            let transport = Arc::new(RecordingTransport::new());
            let dir = tempfile::tempdir().expect("tempdir");
            let shared = Arc::new(Shared::new(transport.clone(), dir.path().to_path_buf()));
            shared.set_host_status(HostStatus {
                ui_foreground: true,
                ..HostStatus::default()
            });
            let (writer_tx, writer_rx) = std_mpsc::channel();
            drop(writer_rx);
            let (outbound_tx, _outbound_rx) = mpsc::channel(64);
            let mut session = Session::new(shared, writer_tx, outbound_tx);
            let _token = session.insert_live_gen("msg-1", "ses-1", "anthropic", "claude-test");
            session.finalize_gen("msg-1", status, None).await;
            assert_eq!(notifications(&transport), 0, "foreground must stay silent");

            let transport = Arc::new(RecordingTransport::new());
            let dir = tempfile::tempdir().expect("tempdir");
            let shared = Arc::new(Shared::new(transport.clone(), dir.path().to_path_buf()));
            shared.set_host_status(HostStatus {
                ui_foreground: true,
                ..HostStatus::default()
            });
            shared.set_host_status(HostStatus {
                ui_foreground: false,
                ..HostStatus::default()
            });
            let (writer_tx, writer_rx) = std_mpsc::channel();
            drop(writer_rx);
            let (outbound_tx, _outbound_rx) = mpsc::channel(64);
            let mut session = Session::new(shared, writer_tx, outbound_tx);
            let _token = session.insert_live_gen("msg-2", "ses-1", "anthropic", "claude-test");
            session.finalize_gen("msg-2", status, None).await;
            assert_eq!(
                notifications(&transport),
                usize::from(expect_notify),
                "unexpected notification count for {status:?}"
            );
        }
    }

    fn pilot_clears(transport: &RecordingTransport) -> usize {
        transport
            .host_requests()
            .iter()
            .filter(|(kind, _)| kind == "pilot_clear")
            .count()
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn finalize_auto_returns_exactly_once_and_clears_the_pilot_host_state() {
        let transport = Arc::new(RecordingTransport::new());
        let dir = tempfile::tempdir().expect("tempdir");
        let shared = Arc::new(Shared::new(transport.clone(), dir.path().to_path_buf()));
        let (writer_tx, writer_rx) = std_mpsc::channel();
        // No writer task: queued commands just log; nothing may hang.
        drop(writer_rx);
        let (outbound_tx, _outbound_rx) = mpsc::channel(64);
        let mut session = Session::new(shared, writer_tx, outbound_tx);

        // A turn whose pilot tool left Mesa finalizes with exactly one
        // `pilot_clear` host request (the return command itself is
        // asserted at the PilotService level with a mock runner; here
        // Shizuku is disconnected in the tempdir, so only the consume +
        // clear half runs).
        let _token = session.insert_live_gen("msg-1", "ses-1", "anthropic", "claude-test");
        if let Some(gen) = session.gens.get_mut("msg-1") {
            gen.pilot_left_mesa = true;
        }
        session
            .finalize_gen("msg-1", MessageStatus::Complete, None)
            .await;
        assert_eq!(pilot_clears(&transport), 1);

        // A later turn that never left Mesa still clears the host state
        // (a screenshot-only turn must not strand the Live Update), but
        // runs no return: the clear count rises, no record existed.
        let _token = session.insert_live_gen("msg-2", "ses-1", "anthropic", "claude-test");
        session
            .finalize_gen("msg-2", MessageStatus::Cancelled, None)
            .await;
        assert_eq!(pilot_clears(&transport), 2);

        // The harness/bridge path: only the untagged service slot marked.
        session.shared.pilot().mark_left_mesa();
        let _token = session.insert_live_gen("msg-3", "ses-1", "cli-agy", "default");
        session
            .finalize_gen("msg-3", MessageStatus::Error, None)
            .await;
        assert_eq!(pilot_clears(&transport), 3);
        assert!(!session.shared.pilot().pilot_left_mesa());

        // Another in-flight turn's tagged record is never stolen: this
        // finalize clears the host state but leaves `gen-x` pending.
        session.shared.pilot().mark_left_mesa_for(Some("gen-x"));
        let _token = session.insert_live_gen("msg-4", "ses-1", "anthropic", "claude-test");
        session
            .finalize_gen("msg-4", MessageStatus::Complete, None)
            .await;
        assert_eq!(pilot_clears(&transport), 4);
        assert!(session.shared.pilot().pilot_left_mesa_for(Some("gen-x")));
    }

    #[test]
    fn untagged_slot_is_taken_only_by_its_owner_or_when_no_harness_is_live() {
        assert!(should_take_untagged(None, true));
        assert!(should_take_untagged(None, false));
        assert!(!should_take_untagged(Some("msg-api"), true));
        assert!(should_take_untagged(Some("msg-api"), false));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn api_turn_finishing_leaves_the_untagged_slot_for_a_live_harness_turn() {
        let transport = Arc::new(RecordingTransport::new());
        let dir = tempfile::tempdir().expect("tempdir");
        let shared = Arc::new(Shared::new(transport.clone(), dir.path().to_path_buf()));
        let (writer_tx, writer_rx) = std_mpsc::channel();
        drop(writer_rx);
        let (outbound_tx, _outbound_rx) = mpsc::channel(64);
        let mut session = Session::new(shared, writer_tx, outbound_tx);

        // A CLI harness turn is live (its bridge calls own the untagged
        // slot) alongside an API chat turn.
        let _token = session.insert_live_gen("msg-harness", "ses-1", "cli-agy", "default");
        let _token = session.insert_live_gen("msg-api", "ses-1", "anthropic", "claude-test");
        session.shared.pilot().mark_left_mesa();

        // The API turn finishes first: it must not steal the harness
        // turn's untagged left-Mesa record.
        session
            .finalize_gen("msg-api", MessageStatus::Complete, None)
            .await;
        assert!(session.shared.pilot().pilot_left_mesa_for(None));

        // The harness turn finishing consumes the slot exactly once.
        session
            .finalize_gen("msg-harness", MessageStatus::Complete, None)
            .await;
        assert!(!session.shared.pilot().pilot_left_mesa_for(None));
    }

    /// A session on a Pilot service that reports Shizuku connected, whose
    /// return command waits on a closed gate until the test opens it.
    struct Gated {
        session: Session,
        open: tokio::sync::watch::Sender<bool>,
        runner: Arc<GateRunner>,
        _outbound: mpsc::Receiver<Vec<u8>>,
        _dir: tempfile::TempDir,
    }

    fn gated() -> Gated {
        let dir = tempfile::tempdir().expect("tempdir");
        let (open, runner) = GateRunner::closed();
        let pilot = Arc::new(PilotService::with_runner(
            dir.path(),
            crate::pilot::rish::DEFAULT_APP_ID,
            runner.clone(),
        ));
        pilot.set_status(connected_shizuku());
        let shared = Arc::new(Shared::with_pilot(
            Arc::new(RecordingTransport::new()),
            dir.path().to_path_buf(),
            pilot,
        ));
        let (writer_tx, writer_rx) = std_mpsc::channel();
        drop(writer_rx);
        let (outbound_tx, outbound) = mpsc::channel(64);
        let session = Session::new(shared, writer_tx, outbound_tx);
        Gated {
            session,
            open,
            runner,
            _outbound: outbound,
            _dir: dir,
        }
    }

    /// Finish one chat turn whose pilot tool left Mesa.
    async fn finish_left_turn(session: &mut Session, message_id: &str, session_id: &str) {
        let _ = session.insert_live_gen(message_id, session_id, "anthropic", "claude-test");
        if let Some(gen) = session.gens.get_mut(message_id) {
            gen.pilot_left_mesa = true;
        }
        session
            .finalize_gen(message_id, MessageStatus::Complete, None)
            .await;
    }

    /// The next completion a return worker reports to the actor.
    async fn next_return(session: &mut Session) -> (u64, Result<String, String>) {
        let aux = session.aux_rx.as_mut().expect("aux receiver");
        match aux.recv().await {
            Some(AuxEvent::PilotReturned { hold, result }) => (hold, result),
            _ => panic!("expected a return completion"),
        }
    }

    #[tokio::test]
    async fn a_held_return_keeps_its_session_busy_until_its_completion_applies() {
        let mut gated = gated();
        finish_left_turn(&mut gated.session, "msg-1", "ses-1").await;

        // The return is in flight: the session stays busy and the turn's
        // keep-alive slot stays held.
        assert!(gated.session.session_busy("ses-1"));
        assert_eq!(gated.session.pilot.keepalive_count, 1);
        let hold = gated.session.pilot_returns.keys().next().copied();
        let hold = hold.expect("held return");

        // A completion for another hold changes nothing.
        gated
            .session
            .on_pilot_returned(hold + 1, Ok(String::new()))
            .await;
        assert!(gated.session.session_busy("ses-1"));
        assert_eq!(gated.session.pilot.keepalive_count, 1);

        // Opening the gate lets the worker report; applying it releases once.
        assert!(gated.open.send(true).is_ok());
        let (done, result) = next_return(&mut gated.session).await;
        assert_eq!(done, hold);
        assert!(result.is_ok(), "the gated return failed: {result:?}");
        gated.session.on_pilot_returned(done, result).await;
        assert!(!gated.session.session_busy("ses-1"));
        assert!(gated.session.pilot_returns.is_empty());
        assert_eq!(gated.session.pilot.keepalive_count, 0);

        // A duplicate of the applied completion is ignored.
        gated
            .session
            .on_pilot_returned(done, Err("late".to_owned()))
            .await;
        assert_eq!(gated.session.pilot.keepalive_count, 0);
        assert!(gated.runner.entered());
    }

    #[tokio::test]
    async fn overlapping_returns_each_release_only_their_own_slot() {
        let mut gated = gated();
        // The gate is open from the start, so both returns run straight through.
        assert!(gated.open.send(true).is_ok());
        finish_left_turn(&mut gated.session, "msg-1", "ses-1").await;
        finish_left_turn(&mut gated.session, "msg-2", "ses-2").await;
        assert_eq!(gated.session.pilot_returns.len(), 2);
        assert_eq!(gated.session.pilot.keepalive_count, 2);

        // Completions arrive in whatever order the workers finish.
        for _ in 0..2 {
            let (hold, result) = next_return(&mut gated.session).await;
            gated.session.on_pilot_returned(hold, result).await;
        }
        assert!(gated.session.pilot_returns.is_empty());
        assert_eq!(gated.session.pilot.keepalive_count, 0);
        assert!(!gated.session.session_busy("ses-1"));
        assert!(!gated.session.session_busy("ses-2"));
    }

    #[tokio::test]
    async fn a_stop_before_the_return_runs_refuses_it_and_releases_the_slot() {
        let mut gated = gated();
        finish_left_turn(&mut gated.session, "msg-1", "ses-1").await;
        // The user stops the device work before the return gets to run. The
        // gate is open, so a return that ignored the Stop would succeed.
        assert!(gated.session.shared.pilot().user_stop());
        assert!(gated.open.send(true).is_ok());
        let (hold, result) = next_return(&mut gated.session).await;
        assert!(result.is_err(), "a stopped return still succeeded");
        assert!(
            !gated.runner.entered(),
            "a stopped return reached the device"
        );
        gated.session.on_pilot_returned(hold, result).await;
        assert!(!gated.session.session_busy("ses-1"));
        assert_eq!(gated.session.pilot.keepalive_count, 0);
    }

    #[tokio::test]
    async fn teardown_cancels_held_returns_and_never_drains_or_double_releases() {
        let mut gated = gated();
        finish_left_turn(&mut gated.session, "msg-1", "ses-1").await;
        gated.session.end_pilot_returns();
        assert!(gated.session.pilot_returns.is_empty());
        assert_eq!(gated.session.pilot.keepalive_count, 0);

        // The cancelled worker still reports once. Applying that report after
        // teardown changes nothing and never reaches the device.
        let (hold, result) = next_return(&mut gated.session).await;
        assert!(result.is_err());
        gated.session.on_pilot_returned(hold, result).await;
        assert_eq!(gated.session.pilot.keepalive_count, 0);
        assert!(!gated.runner.entered());
    }

    #[tokio::test]
    async fn deleting_a_chat_detaches_its_return_and_releases_its_slot_once_at_completion() {
        let mut gated = gated();
        assert!(gated.open.send(true).is_ok());
        finish_left_turn(&mut gated.session, "msg-1", "ses-1").await;
        gated.session.orphan_pilot_returns("ses-1");

        // Detached: no longer busy, but still tracked and still holding its slot
        // while the return runs.
        assert!(!gated.session.session_busy("ses-1"));
        assert_eq!(gated.session.pilot_returns.len(), 1);
        assert_eq!(gated.session.pilot.keepalive_count, 1);

        // Its completion applies once: the slot drops here, nothing drains.
        let (hold, result) = next_return(&mut gated.session).await;
        assert!(result.is_ok());
        gated.session.on_pilot_returned(hold, result).await;
        assert!(gated.session.pilot_returns.is_empty());
        assert_eq!(gated.session.pilot.keepalive_count, 0);
        assert!(gated.runner.entered());

        // A duplicate completion releases nothing further.
        gated
            .session
            .on_pilot_returned(hold, Err("late".to_owned()))
            .await;
        assert_eq!(gated.session.pilot.keepalive_count, 0);
    }

    #[tokio::test]
    async fn a_turn_that_left_mesa_during_teardown_starts_no_return() {
        let mut gated = gated();
        gated.session.tearing_down = true;
        finish_left_turn(&mut gated.session, "msg-1", "ses-1").await;
        assert!(gated.session.pilot_returns.is_empty());
        assert!(!gated.session.session_busy("ses-1"));
        assert_eq!(gated.session.pilot.keepalive_count, 0);
        assert!(!gated.runner.entered());
    }

    fn pilot_active_events(transport: &RecordingTransport) -> Vec<(u32, u32)> {
        transport
            .host_events()
            .into_iter()
            .filter(|(kind, _)| *kind == HOST_EVENT_PILOT_ACTIVE)
            .collect()
    }

    #[test]
    fn keepalive_transition_reports_only_zero_crossing_edges() {
        assert_eq!(keepalive_transition(0, 1), Some(1));
        assert_eq!(keepalive_transition(0, 3), Some(1));
        assert_eq!(keepalive_transition(1, 0), Some(0));
        assert_eq!(keepalive_transition(4, 0), Some(0));
        assert_eq!(keepalive_transition(1, 2), None);
        assert_eq!(keepalive_transition(2, 1), None);
        assert_eq!(keepalive_transition(0, 0), None);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn generation_lifecycle_reports_pilot_active_edges() {
        let transport = Arc::new(RecordingTransport::new());
        let dir = tempfile::tempdir().expect("tempdir");
        let shared = Arc::new(Shared::new(transport.clone(), dir.path().to_path_buf()));
        let (writer_tx, writer_rx) = std_mpsc::channel();
        drop(writer_rx);
        let (outbound_tx, _outbound_rx) = mpsc::channel(64);
        let mut session = Session::new(shared, writer_tx, outbound_tx);
        let active = HOST_EVENT_PILOT_ACTIVE;

        // A completed generation posts `(id, 1)` at start and `(id, 0)` at
        // finalize, in that order.
        let _token = session.insert_live_gen("msg-1", "ses-1", "anthropic", "claude-test");
        assert_eq!(pilot_active_events(&transport), vec![(active, 1)]);
        session
            .finalize_gen("msg-1", MessageStatus::Complete, None)
            .await;
        assert_eq!(
            pilot_active_events(&transport),
            vec![(active, 1), (active, 0)]
        );

        // A cancelled generation releases its slot exactly the same way.
        let _token = session.insert_live_gen("msg-2", "ses-1", "anthropic", "claude-test");
        session
            .finalize_gen("msg-2", MessageStatus::Cancelled, None)
            .await;
        assert_eq!(
            pilot_active_events(&transport),
            vec![(active, 1), (active, 0), (active, 1), (active, 0)]
        );

        // Overlapping runs share one edge pair: the second start and the
        // first finalize are silent, the last finalize posts `(id, 0)`.
        let _token = session.insert_live_gen("msg-3", "ses-1", "cli-agy", "default");
        let _token = session.insert_live_gen("msg-4", "ses-1", "anthropic", "claude-test");
        assert_eq!(pilot_active_events(&transport).len(), 5);
        session
            .finalize_gen("msg-3", MessageStatus::Error, None)
            .await;
        assert_eq!(pilot_active_events(&transport).len(), 5);
        session
            .finalize_gen("msg-4", MessageStatus::Complete, None)
            .await;
        let events = pilot_active_events(&transport);
        assert_eq!(events.len(), 6);
        assert_eq!(events.last(), Some(&(active, 0)));

        // A repeated finalize of a gone generation neither underflows the
        // count nor posts a spurious edge.
        session
            .finalize_gen("msg-4", MessageStatus::Complete, None)
            .await;
        assert_eq!(pilot_active_events(&transport).len(), 6);
        assert_eq!(session.pilot.keepalive_count, 0);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn background_selftest_start_is_single_flight_and_releases_its_slot() {
        let transport = Arc::new(RecordingTransport::new());
        let dir = tempfile::tempdir().expect("tempdir");
        let shared = Arc::new(Shared::new(transport.clone(), dir.path().to_path_buf()));
        let (writer_tx, writer_rx) = std_mpsc::channel();
        drop(writer_rx);
        let (outbound_tx, _outbound_rx) = mpsc::channel(64);
        let mut session = Session::new(shared, writer_tx, outbound_tx);
        let active = HOST_EVENT_PILOT_ACTIVE;

        session.start_background_pilot_test().await;
        assert!(session.pilot.selftest_running);
        assert_eq!(session.pilot.keepalive_count, 1);
        assert_eq!(pilot_active_events(&transport), vec![(active, 1)]);

        // A duplicate start frame is rejected: same single slot, no
        // second edge, still running.
        session.start_background_pilot_test().await;
        assert!(session.pilot.selftest_running);
        assert_eq!(session.pilot.keepalive_count, 1);
        assert_eq!(pilot_active_events(&transport), vec![(active, 1)]);

        // The report landing clears the flag and releases the slot.
        session
            .on_pilot_selftest(mesa_proto::PilotSelfTestReport::default())
            .await;
        assert!(!session.pilot.selftest_running);
        assert_eq!(session.pilot.keepalive_count, 0);
        assert_eq!(
            pilot_active_events(&transport),
            vec![(active, 1), (active, 0)]
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn every_user_stop_entry_point_stops_only_the_owning_generation() {
        let transport = Arc::new(RecordingTransport::new());
        let dir = tempfile::tempdir().expect("tempdir");
        let shared = Arc::new(Shared::new(transport.clone(), dir.path().to_path_buf()));
        let (writer_tx, writer_rx) = std_mpsc::channel();
        drop(writer_rx);
        let (outbound_tx, _outbound_rx) = mpsc::channel(64);
        let mut session = Session::new(shared, writer_tx, outbound_tx);
        let pilot = session.shared.pilot();

        let owned = session.insert_live_gen("msg-1", "ses-1", "anthropic", "claude-test");
        let unrelated = session.insert_live_gen("msg-2", "ses-2", "anthropic", "claude-test");
        assert_eq!(session.pilot.keepalive_count, 2);
        let owner = PilotOwner::new("msg-1", owned.generation_id, owned.token.clone());
        let _call = pilot
            .admit(&CallScope::Request(owner))
            .expect("the request acts before Stop");
        pilot.mark_left_mesa_for(Some("msg-1"));
        pilot.mark_left_mesa_for(Some("msg-other"));

        // Host entry point (notification and overlay both forward "stop").
        session.on_pilot_action("stop".to_owned()).await;
        assert!(owned.token.is_cancelled(), "the owning generation stops");
        assert!(!unrelated.token.is_cancelled(), "an unrelated chat goes on");
        assert!(!pilot.pilot_left_mesa_for(Some("msg-1")));
        assert!(pilot.pilot_left_mesa_for(Some("msg-other")));
        assert_eq!(pilot_clears(&transport), 1);

        // Foreground entry point: same rule, and repeating it is harmless.
        session.on_app_command(ClientBody::StopPilot).await;
        session.on_pilot_action("stop".to_owned()).await;
        assert_eq!(pilot_clears(&transport), 3);
        assert!(!unrelated.token.is_cancelled());

        // Finalizing the stopped run releases exactly its own keep-alive
        // slot and its ownership; the unrelated run keeps its slot.
        session
            .finalize_gen("msg-1", MessageStatus::Cancelled, None)
            .await;
        assert_eq!(session.pilot.keepalive_count, 1);
        assert!(!pilot.release_owner("msg-1", owned.generation_id));
        assert!(!unrelated.token.is_cancelled());
        session
            .finalize_gen("msg-2", MessageStatus::Complete, None)
            .await;
        assert_eq!(session.pilot.keepalive_count, 0);

        // A fresh user-authorized run is a new request and works.
        let fresh = session.insert_live_gen("msg-3", "ses-1", "anthropic", "claude-test");
        let owner = PilotOwner::new("msg-3", fresh.generation_id, fresh.token.clone());
        assert!(pilot.admit(&CallScope::Request(owner)).is_ok());
        session
            .finalize_gen("msg-3", MessageStatus::Complete, None)
            .await;
        assert_eq!(session.pilot.keepalive_count, 0);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn host_stop_latches_the_cli_bridge_for_old_connections() {
        let transport = Arc::new(RecordingTransport::new());
        let dir = tempfile::tempdir().expect("tempdir");
        let shared = Arc::new(Shared::new(transport.clone(), dir.path().to_path_buf()));
        let (writer_tx, writer_rx) = std_mpsc::channel();
        drop(writer_rx);
        let (outbound_tx, _outbound_rx) = mpsc::channel(64);
        let mut session = Session::new(shared, writer_tx, outbound_tx);
        let pilot = session.shared.pilot();

        let lease = pilot.bridge_lease();
        let _call = pilot
            .admit(&CallScope::Bridge(lease))
            .expect("the bridge acts before Stop");
        session.on_pilot_action("stop".to_owned()).await;
        assert!(pilot.admit(&CallScope::Bridge(lease)).is_err());
        assert!(pilot
            .admit(&CallScope::Bridge(pilot.bridge_lease()))
            .is_err());
        pilot.arm_bridge();
        assert!(pilot.admit(&CallScope::Bridge(lease)).is_err());
        assert!(pilot
            .admit(&CallScope::Bridge(pilot.bridge_lease()))
            .is_ok());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_replaced_generation_keeps_one_slot_and_its_stale_events_are_ignored() {
        let transport = Arc::new(RecordingTransport::new());
        let dir = tempfile::tempdir().expect("tempdir");
        let shared = Arc::new(Shared::new(transport.clone(), dir.path().to_path_buf()));
        let (writer_tx, writer_rx) = std_mpsc::channel();
        drop(writer_rx);
        let (outbound_tx, _outbound_rx) = mpsc::channel(64);
        let mut session = Session::new(shared, writer_tx, outbound_tx);
        let pilot = session.shared.pilot();

        let first = session.insert_live_gen("msg-1", "ses-1", "anthropic", "claude-test");
        let second = session.insert_live_gen("msg-1", "ses-1", "anthropic", "claude-test");
        assert!(first.token.is_cancelled());
        assert!(!second.token.is_cancelled());
        assert_eq!(
            session.pilot.keepalive_count, 1,
            "replacement keeps one slot"
        );

        let stale = PilotOwner::new("msg-1", first.generation_id, first.token.clone());
        assert!(pilot.admit(&CallScope::Request(stale)).is_err());
        let current = PilotOwner::new("msg-1", second.generation_id, second.token.clone());
        let _call = pilot
            .admit(&CallScope::Request(current))
            .expect("the current generation acts");

        // The replaced task's late `Finished` must not end the replacement.
        session
            .on_gen_event(GenEvent {
                message_id: "msg-1".to_owned(),
                generation_id: first.generation_id,
                kind: GenEventKind::Finished {
                    status: MessageStatus::Cancelled,
                    error_text: None,
                },
            })
            .await;
        assert!(session.gens.contains_key("msg-1"));
        assert_eq!(session.pilot.keepalive_count, 1);

        session
            .finalize_gen("msg-1", MessageStatus::Cancelled, None)
            .await;
        assert_eq!(session.pilot.keepalive_count, 0, "slots balance exactly");
        assert!(!pilot.release_owner("msg-1", second.generation_id));
    }

    struct SessionRunner {
        commands: std::sync::Mutex<Vec<String>>,
    }

    impl crate::pilot::rish::RishRunner for SessionRunner {
        fn run_shell<'a>(
            &'a self,
            cmd: &'a str,
            _cancel: &'a tokio_util::sync::CancellationToken,
        ) -> crate::pilot::rish::RishFuture<'a> {
            Box::pin(async move {
                self.commands.lock().expect("commands").push(cmd.to_owned());
                Ok(crate::pilot::rish::RishOutput {
                    code: 0,
                    stdout: b"ok".to_vec(),
                    stderr: String::new(),
                })
            })
        }
    }

    struct LoopbackClient {
        reader: tokio::io::BufReader<tokio::net::TcpStream>,
    }

    impl LoopbackClient {
        async fn connect(port: u16) -> Self {
            let mut client = Self::connect_raw(port).await;
            let init = client.rpc("initialize", serde_json::json!({})).await;
            assert_eq!(init["result"]["serverInfo"]["name"], "mesa-pilot");
            client
        }

        /// Connect without sending anything, so a test controls the first line.
        async fn connect_raw(port: u16) -> Self {
            let stream = tokio::net::TcpStream::connect(("127.0.0.1", port))
                .await
                .expect("connect");
            Self {
                reader: tokio::io::BufReader::new(stream),
            }
        }

        /// Write one line and do not wait for any reply.
        async fn send_raw(&mut self, line: &str) {
            use tokio::io::AsyncWriteExt;
            self.reader
                .get_mut()
                .write_all(format!("{line}\n").as_bytes())
                .await
                .expect("write");
        }

        async fn rpc(&mut self, method: &str, params: serde_json::Value) -> serde_json::Value {
            use tokio::io::{AsyncBufReadExt, AsyncWriteExt};
            let line = format!(
                "{}\n",
                serde_json::json!({"jsonrpc": "2.0", "id": 7, "method": method, "params": params})
            );
            self.reader
                .get_mut()
                .write_all(line.as_bytes())
                .await
                .expect("write");
            let mut reply = String::new();
            tokio::time::timeout(
                std::time::Duration::from_secs(5),
                self.reader.read_line(&mut reply),
            )
            .await
            .expect("reply in time")
            .expect("read");
            serde_json::from_str(&reply).expect("json reply")
        }

        async fn press(&mut self, key: &str) -> serde_json::Value {
            self.rpc(
                "tools/call",
                serde_json::json!({"name": "press_key", "arguments": {"key": key}}),
            )
            .await
        }
    }

    fn drain_daemon_bodies(rx: &mut mpsc::Receiver<Vec<u8>>) -> Vec<mesa_proto::DaemonBody> {
        let mut out = Vec::new();
        while let Ok(bytes) = rx.try_recv() {
            if let Ok(frame) = mesa_proto::decode_daemon_frame(&bytes) {
                out.push(frame.body);
            }
        }
        out
    }

    fn latest_pilot_active_from_frames(bodies: &[mesa_proto::DaemonBody]) -> Option<bool> {
        bodies.iter().rev().find_map(|body| match body {
            mesa_proto::DaemonBody::PilotStatus(status) => Some(status.active),
            mesa_proto::DaemonBody::AppSnapshot(snap) => Some(snap.pilot_active),
            _ => None,
        })
    }

    fn latest_snapshot_pilot_active(bodies: &[mesa_proto::DaemonBody]) -> Option<bool> {
        bodies.iter().rev().find_map(|body| match body {
            mesa_proto::DaemonBody::AppSnapshot(snap) => Some(snap.pilot_active),
            _ => None,
        })
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn stopped_cli_stays_blocked_until_retired_and_new_cli_starts() {
        use std::sync::Mutex;

        use mesa_core::SqliteStore;
        use mesa_proto::{HarnessState, ThinkingLevel};

        use crate::pilot::bridge::start_pilot_bridge;
        use crate::pilot::input::press_key_repeat_command;
        use crate::pilot::rish::DEFAULT_APP_ID;
        use crate::pilot::stop::BRIDGE_BLOCKED;
        use crate::pilot::PilotService;
        use crate::shell::ShellLauncher;
        use crate::writer::{spawn_writer, WriterCmd};

        let dir = tempfile::tempdir().expect("tempdir");
        let db_path = dir.path().join("mesa.db");
        let store = SqliteStore::open(&db_path).expect("sqlite open");
        let (writer_tx, writer_handle) = spawn_writer(store, db_path).expect("spawn writer");
        let transport = Arc::new(RecordingTransport::new());
        let runner = Arc::new(SessionRunner {
            commands: Mutex::new(Vec::new()),
        });
        let pilot = Arc::new(PilotService::with_runner(
            dir.path(),
            DEFAULT_APP_ID,
            runner.clone(),
        ));
        let shared = Arc::new(Shared::with_pilot(
            transport,
            dir.path().to_path_buf(),
            Arc::clone(&pilot),
        ));
        shared.set_provider_key("anthropic", "sk-test");
        shared.set_launcher(ShellLauncher::Direct {
            program: std::path::PathBuf::from("/bin/sh"),
            args: vec!["-c".to_owned(), "sleep 30".to_owned()],
        });
        let (outbound_tx, mut outbound_rx) = mpsc::channel(256);
        let mut session = Session::new(shared, writer_tx.clone(), outbound_tx);
        session.harnesses[0].installed = true;
        session.harnesses[0].state = HarnessState::Ready;
        session
            .on_app_command(ClientBody::ToggleMcpServer {
                id: "builtin-mesa-pilot".to_owned(),
                enabled: true,
            })
            .await;

        let port = start_pilot_bridge(Arc::clone(&pilot))
            .await
            .expect("bridge port");

        // An idle socket (initialize + tools/list only) must never light up Stop.
        let mut idle_client = LoopbackClient::connect(port).await;
        let listed = idle_client.rpc("tools/list", serde_json::json!({})).await;
        assert!(!listed["result"]["tools"].as_array().unwrap().is_empty());
        session.sync_pilot_status().await;
        session.send_app_snapshot().await;
        let bodies = drain_daemon_bodies(&mut outbound_rx);
        assert_eq!(latest_snapshot_pilot_active(&bodies), Some(false));

        // Start CLI A through the real session command handler.
        session
            .on_app_command(ClientBody::SendUserMessage {
                session_id: String::new(),
                text: "Start CLI A".to_owned(),
                provider_id: "cli-agy".to_owned(),
                model_id: "default".to_owned(),
                thinking_level: ThinkingLevel::Off,
            })
            .await;
        let (cli_a_msg, cli_a_session) = session
            .gens
            .iter()
            .find(|(_, g)| g.provider_id == "cli-agy")
            .map(|(id, g)| (id.clone(), g.session_id.clone()))
            .expect("CLI A live gen");

        let mut client_a = LoopbackClient::connect(port).await;
        let first = client_a.press("BACK").await;
        assert_eq!(first["result"]["isError"], false, "{first}");
        assert_eq!(
            runner.commands.lock().unwrap().clone(),
            vec![press_key_repeat_command("BACK", 1, None).unwrap()]
        );

        // Between calls, Stop must stay reachable in both live status and snapshot.
        session.sync_pilot_status().await;
        session.send_app_snapshot().await;
        let bodies = drain_daemon_bodies(&mut outbound_rx);
        assert_eq!(latest_pilot_active_from_frames(&bodies), Some(true));
        assert_eq!(latest_snapshot_pilot_active(&bodies), Some(true));

        // Queue a follow-up message while CLI A runs; it must NOT re-arm on Stop/drain.
        session
            .on_app_command(ClientBody::QueueUserMessage {
                session_id: cli_a_session.clone(),
                text: "Queued turn".to_owned(),
                provider_id: "cli-agy".to_owned(),
                model_id: "default".to_owned(),
                thinking_level: ThinkingLevel::Off,
                attachment_ids: Vec::new(),
            })
            .await;

        // Stop Pilot via the foreground command handler.
        session.on_app_command(ClientBody::StopPilot).await;
        assert!(
            session.gens.get(&cli_a_msg).unwrap().token.is_cancelled(),
            "Pilot Stop cancels the engaged CLI A run"
        );

        // Old socket A is blocked immediately; init/tools/list stay functional.
        let blocked_old = client_a.press("HOME").await;
        assert_eq!(blocked_old["result"]["isError"], true);
        assert_eq!(blocked_old["result"]["content"][0]["text"], BRIDGE_BLOCKED);
        let listed_after_stop = client_a.rpc("tools/list", serde_json::json!({})).await;
        assert!(!listed_after_stop["result"]["tools"]
            .as_array()
            .unwrap()
            .is_empty());

        // While stopped CLI A is still unretired, even starting CLI B in another
        // session must not unblock the shared bridge for still-running A.
        session
            .on_app_command(ClientBody::SendUserMessage {
                session_id: String::new(),
                text: "Too early".to_owned(),
                provider_id: "cli-agy".to_owned(),
                model_id: "default".to_owned(),
                thinking_level: ThinkingLevel::Off,
            })
            .await;
        let mut early_client = LoopbackClient::connect(port).await;
        let blocked_early = early_client.press("HOME").await;
        assert_eq!(
            blocked_early["result"]["content"][0]["text"],
            BRIDGE_BLOCKED
        );
        if let Some(early_id) = session
            .gens
            .iter()
            .find(|(id, g)| *id != &cli_a_msg && g.provider_id == "cli-agy")
            .map(|(id, _)| id.clone())
        {
            session
                .finalize_gen(&early_id, MessageStatus::Cancelled, None)
                .await;
        }

        // Retire stopped CLI A cleanly (simulating the cancelled process finishing).
        session
            .finalize_gen(&cli_a_msg, MessageStatus::Cancelled, None)
            .await;
        // Drain may have started the queued message on cli_a_session; finalize it if present.
        if let Some(queued_id) = session
            .gens
            .iter()
            .find(|(_, g)| g.session_id == cli_a_session)
            .map(|(id, _)| id.clone())
        {
            // Queued message drained after Stop must NOT re-arm the bridge.
            let mut after_queue = LoopbackClient::connect(port).await;
            assert_eq!(
                after_queue.press("HOME").await["result"]["content"][0]["text"],
                BRIDGE_BLOCKED
            );
            session
                .finalize_gen(&queued_id, MessageStatus::Complete, None)
                .await;
        }

        // Send an invalid (blank) turn, a failed harness launch (claude not installed),
        // an explicit QueueUserMessage, and an unrelated API turn, then reconnect A:
        // nothing reaches the runner.
        session
            .on_app_command(ClientBody::SendUserMessage {
                session_id: cli_a_session.clone(),
                text: "   ".to_owned(),
                provider_id: "cli-agy".to_owned(),
                model_id: "default".to_owned(),
                thinking_level: ThinkingLevel::Off,
            })
            .await;
        session
            .on_app_command(ClientBody::SendUserMessage {
                session_id: cli_a_session.clone(),
                text: "Fails install check".to_owned(),
                provider_id: "cli-claude".to_owned(),
                model_id: "default".to_owned(),
                thinking_level: ThinkingLevel::Off,
            })
            .await;
        session
            .on_app_command(ClientBody::QueueUserMessage {
                session_id: cli_a_session.clone(),
                text: "Queued while idle".to_owned(),
                provider_id: "cli-agy".to_owned(),
                model_id: "default".to_owned(),
                thinking_level: ThinkingLevel::Off,
                attachment_ids: Vec::new(),
            })
            .await;
        if let Some(idle_q_id) = session
            .gens
            .iter()
            .find(|(_, g)| g.session_id == cli_a_session)
            .map(|(id, _)| id.clone())
        {
            session
                .finalize_gen(&idle_q_id, MessageStatus::Complete, None)
                .await;
        }
        session
            .on_app_command(ClientBody::SendUserMessage {
                session_id: String::new(),
                text: "Plain API chat".to_owned(),
                provider_id: "anthropic".to_owned(),
                model_id: "claude-test".to_owned(),
                thinking_level: ThinkingLevel::Off,
            })
            .await;

        let mut reconnect_a = LoopbackClient::connect(port).await;
        let blocked_reconnect = reconnect_a.press("HOME").await;
        assert_eq!(blocked_reconnect["result"]["isError"], true);
        assert_eq!(
            blocked_reconnect["result"]["content"][0]["text"],
            BRIDGE_BLOCKED
        );
        assert_eq!(runner.commands.lock().unwrap().len(), 1);

        // Now start an authorized CLI B run. Registration alone opens nothing:
        // a client that connects during startup is denied until B's process
        // is confirmed started.
        let mut gen_rx = session.gen_rx.take().expect("generation receiver");
        let live_before: std::collections::HashSet<String> = session.gens.keys().cloned().collect();
        session
            .on_app_command(ClientBody::SendUserMessage {
                session_id: String::new(),
                text: "Authorized CLI B".to_owned(),
                provider_id: "cli-agy".to_owned(),
                model_id: "default".to_owned(),
                thinking_level: ThinkingLevel::Off,
            })
            .await;
        let (cli_b_msg, cli_b_gen) = session
            .gens
            .iter()
            .find(|(id, g)| !live_before.contains(*id) && g.provider_id == "cli-agy")
            .map(|(id, g)| (id.clone(), g.generation_id))
            .expect("CLI B live gen");
        let mut startup_b = LoopbackClient::connect(port).await;
        assert_eq!(
            startup_b.press("MENU").await["result"]["content"][0]["text"],
            BRIDGE_BLOCKED,
            "a pending launch never opens the bridge"
        );
        // Synchronize on the positive start signal for B's own generation.
        pump_gen_events(&mut session, &mut gen_rx, |ev| {
            ev.message_id == cli_b_msg
                && ev.generation_id == cli_b_gen
                && ev.kind == GenEventKind::Started
        })
        .await;

        // B acts: the socket that connected during startup and a fresh one.
        let b_res = startup_b.press("MENU").await;
        assert_eq!(b_res["result"]["isError"], false, "{b_res}");
        let mut client_b = LoopbackClient::connect(port).await;
        let b_fresh = client_b.press("HOME").await;
        assert_eq!(b_fresh["result"]["isError"], false, "{b_fresh}");
        // Old/blocked-window sockets stay blocked.
        assert_eq!(
            client_a.press("HOME").await["result"]["content"][0]["text"],
            BRIDGE_BLOCKED
        );
        assert_eq!(
            reconnect_a.press("HOME").await["result"]["content"][0]["text"],
            BRIDGE_BLOCKED
        );
        assert_eq!(
            early_client.press("HOME").await["result"]["content"][0]["text"],
            BRIDGE_BLOCKED
        );
        assert_eq!(
            runner.commands.lock().unwrap().clone(),
            vec![
                press_key_repeat_command("BACK", 1, None).unwrap(),
                press_key_repeat_command("MENU", 1, None).unwrap(),
                press_key_repeat_command("HOME", 1, None).unwrap(),
            ]
        );

        session.finalize_all_generations_cancelled().await;
        let _ = writer_tx.send(WriterCmd::Shutdown);
        let _ = writer_handle.join();
    }

    /// Feed generation events to the session, in order, until `done` accepts
    /// one (that event is fed too). Every wait is bounded.
    async fn pump_gen_events(
        session: &mut Session,
        gen_rx: &mut mpsc::UnboundedReceiver<GenEvent>,
        mut done: impl FnMut(&GenEvent) -> bool,
    ) {
        loop {
            let ev = tokio::time::timeout(std::time::Duration::from_secs(10), gen_rx.recv())
                .await
                .expect("a generation event arrives in time")
                .expect("the generation channel is open");
            let last = done(&ev);
            session.on_gen_event(ev).await;
            if last {
                return;
            }
        }
    }

    /// Feed events until `matches` accepts one, and return that event
    /// **unfed**, so a test decides what happens before the session sees it.
    async fn next_gen_event(
        session: &mut Session,
        gen_rx: &mut mpsc::UnboundedReceiver<GenEvent>,
        matches: impl Fn(&GenEvent) -> bool,
    ) -> GenEvent {
        loop {
            let ev = tokio::time::timeout(std::time::Duration::from_secs(10), gen_rx.recv())
                .await
                .expect("a generation event arrives in time")
                .expect("the generation channel is open");
            if matches(&ev) {
                return ev;
            }
            session.on_gen_event(ev).await;
        }
    }

    /// A real session with a ready `agy` harness, the loopback bridge and a
    /// recording runner. CLI children are `sleep` processes.
    struct CliRig {
        session: Session,
        pilot: Arc<crate::pilot::PilotService>,
        runner: Arc<SessionRunner>,
        port: u16,
        gen_rx: mpsc::UnboundedReceiver<GenEvent>,
        dir: tempfile::TempDir,
        _outbound: mpsc::Receiver<Vec<u8>>,
        shutdown: Option<Box<dyn FnOnce()>>,
    }

    impl CliRig {
        async fn new() -> Self {
            use mesa_core::SqliteStore;
            use mesa_proto::HarnessState;

            use crate::pilot::bridge::start_pilot_bridge;
            use crate::pilot::rish::DEFAULT_APP_ID;
            use crate::pilot::PilotService;
            use crate::shell::ShellLauncher;
            use crate::writer::{spawn_writer, WriterCmd};

            let dir = tempfile::tempdir().expect("tempdir");
            let db_path = dir.path().join("mesa.db");
            let store = SqliteStore::open(&db_path).expect("sqlite open");
            let (writer_tx, writer_handle) = spawn_writer(store, db_path).expect("spawn writer");
            let runner = Arc::new(SessionRunner {
                commands: std::sync::Mutex::new(Vec::new()),
            });
            let pilot = Arc::new(PilotService::with_runner(
                dir.path(),
                DEFAULT_APP_ID,
                runner.clone(),
            ));
            let shared = Arc::new(Shared::with_pilot(
                Arc::new(RecordingTransport::new()),
                dir.path().to_path_buf(),
                Arc::clone(&pilot),
            ));
            shared.set_launcher(ShellLauncher::Direct {
                program: std::path::PathBuf::from("/bin/sh"),
                args: vec!["-c".to_owned(), "sleep 30".to_owned()],
            });
            let (outbound_tx, outbound) = mpsc::channel(4096);
            let mut session = Session::new(shared, writer_tx.clone(), outbound_tx);
            session.harnesses[0].installed = true;
            session.harnesses[0].state = HarnessState::Ready;
            session
                .on_app_command(ClientBody::ToggleMcpServer {
                    id: "builtin-mesa-pilot".to_owned(),
                    enabled: true,
                })
                .await;
            let port = start_pilot_bridge(Arc::clone(&pilot))
                .await
                .expect("bridge port");
            let gen_rx = session.gen_rx.take().expect("generation receiver");
            let shutdown: Box<dyn FnOnce()> = Box::new(move || {
                let _ = writer_tx.send(WriterCmd::Shutdown);
                let _ = writer_handle.join();
            });
            Self {
                session,
                pilot,
                runner,
                port,
                gen_rx,
                dir,
                _outbound: outbound,
                shutdown: Some(shutdown),
            }
        }

        /// Send one explicit CLI request through the real command handler and
        /// return the new live run's `(message id, generation id, session id)`.
        async fn start_cli(&mut self, text: &str) -> (String, u64, String) {
            let before: std::collections::HashSet<String> =
                self.session.gens.keys().cloned().collect();
            self.session
                .on_app_command(ClientBody::SendUserMessage {
                    session_id: String::new(),
                    text: text.to_owned(),
                    provider_id: "cli-agy".to_owned(),
                    model_id: "default".to_owned(),
                    thinking_level: mesa_proto::ThinkingLevel::Off,
                })
                .await;
            self.session
                .gens
                .iter()
                .find(|(id, gen)| !before.contains(*id) && gen.provider_id == "cli-agy")
                .map(|(id, gen)| (id.clone(), gen.generation_id, gen.session_id.clone()))
                .expect("the CLI run is live")
        }

        /// Run CLI A, act once through its socket, Stop, and retire A. The
        /// bridge ends blocked with no unretired stopped run; A's old socket
        /// is returned (and stays blocked).
        async fn stop_and_retire_cli_a(&mut self) -> LoopbackClient {
            use crate::pilot::stop::BRIDGE_BLOCKED;

            let (a_id, a_gen, _) = self.start_cli("Start CLI A").await;
            pump_gen_events(&mut self.session, &mut self.gen_rx, |ev| {
                ev.message_id == a_id
                    && ev.generation_id == a_gen
                    && ev.kind == GenEventKind::Started
            })
            .await;
            let mut client_a = LoopbackClient::connect(self.port).await;
            let first = client_a.press("BACK").await;
            assert_eq!(first["result"]["isError"], false, "{first}");
            self.session.on_app_command(ClientBody::StopPilot).await;
            assert!(self.session.gens[&a_id].token.is_cancelled());
            self.session
                .finalize_gen(&a_id, MessageStatus::Cancelled, None)
                .await;
            let blocked = client_a.press("HOME").await;
            assert_eq!(blocked["result"]["content"][0]["text"], BRIDGE_BLOCKED);
            client_a
        }

        fn commands(&self) -> Vec<String> {
            self.runner.commands.lock().unwrap().clone()
        }

        async fn finish(mut self) {
            self.session.finalize_all_generations_cancelled().await;
            if let Some(shutdown) = self.shutdown.take() {
                shutdown();
            }
        }
    }

    async fn assert_loopback_blocked(client: &mut LoopbackClient) {
        let blocked = client.press("HOME").await;
        assert_eq!(blocked["result"]["isError"], true, "{blocked}");
        assert_eq!(
            blocked["result"]["content"][0]["text"],
            crate::pilot::stop::BRIDGE_BLOCKED
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn cli_that_fails_to_spawn_keeps_the_bridge_blocked_through_pause_and_cleanup() {
        use crate::harness::spawn_gate::SpawnGate;
        use crate::pilot::input::press_key_repeat_command;
        use crate::shell::ShellLauncher;

        let mut rig = CliRig::new().await;
        let mut client_a = rig.stop_and_retire_cli_a().await;
        assert_eq!(
            rig.commands(),
            vec![press_key_repeat_command("BACK", 1, None).unwrap()]
        );

        // B passes the install and launcher checks, then its executable turns
        // out to be missing at the real spawn. The launch pauses just before.
        let missing = rig.dir.path().join("missing-cli-shell");
        let gate = SpawnGate::install(&missing);
        rig.session.shared.set_launcher(ShellLauncher::Direct {
            program: missing,
            args: Vec::new(),
        });
        let (b_id, b_gen, _) = rig.start_cli("Explicit CLI B").await;
        tokio::time::timeout(std::time::Duration::from_secs(5), gate.reached())
            .await
            .expect("B reached the pause right before its spawn");

        // A fresh connection during the pause is denied; init and listing work.
        let mut during = LoopbackClient::connect(rig.port).await;
        assert_loopback_blocked(&mut during).await;
        let listed = during.rpc("tools/list", serde_json::json!({})).await;
        assert!(!listed["result"]["tools"].as_array().unwrap().is_empty());

        // Release the real spawn: it fails, and the session cleans B up.
        gate.release();
        let mut saw_started = false;
        let mut failure = None;
        pump_gen_events(&mut rig.session, &mut rig.gen_rx, |ev| {
            if ev.message_id != b_id || ev.generation_id != b_gen {
                return false;
            }
            match &ev.kind {
                GenEventKind::Started => {
                    saw_started = true;
                    false
                }
                GenEventKind::Finished { status, error_text } => {
                    failure = Some((*status, error_text.clone()));
                    true
                }
                _ => false,
            }
        })
        .await;
        assert!(!saw_started, "a failed spawn never reports a start");
        let (status, error_text) = failure.expect("B finished");
        assert_eq!(status, MessageStatus::Error);
        assert!(
            error_text.unwrap_or_default().contains("CLI start failed"),
            "the real spawn failure is reported"
        );
        assert!(!rig.session.gens.contains_key(&b_id), "B was finalized");

        // After cleanup another fresh connection is still denied, and so are
        // the earlier ones. No new runner command ever ran.
        let mut after = LoopbackClient::connect(rig.port).await;
        assert_loopback_blocked(&mut after).await;
        assert_loopback_blocked(&mut during).await;
        assert_loopback_blocked(&mut client_a).await;
        assert!(!rig.pilot.is_stoppable());
        assert_eq!(
            rig.commands(),
            vec![press_key_repeat_command("BACK", 1, None).unwrap()]
        );
        rig.finish().await;
    }

    /// Feed every generation event that is already queued, without waiting.
    /// Returns whether one of them was a start signal for `(id, generation)`.
    async fn feed_queued_events(
        session: &mut Session,
        gen_rx: &mut mpsc::UnboundedReceiver<GenEvent>,
        id: &str,
        generation: u64,
    ) -> bool {
        let mut saw_started = false;
        while let Ok(ev) = gen_rx.try_recv() {
            let is_start = ev.message_id == id
                && ev.generation_id == generation
                && ev.kind == GenEventKind::Started;
            saw_started |= is_start;
            session.on_gen_event(ev).await;
        }
        saw_started
    }

    /// Feed every generation event that arrives within `window`, in order.
    /// Returns whether one of them was a start signal for `(id, generation)`.
    /// The window is a bound, not a pause the test depends on: it only gives a
    /// wrongly reported start time to show up.
    async fn feed_events_for(
        session: &mut Session,
        gen_rx: &mut mpsc::UnboundedReceiver<GenEvent>,
        window: std::time::Duration,
        id: &str,
        generation: u64,
    ) -> bool {
        let deadline = tokio::time::Instant::now() + window;
        let mut saw_started = false;
        while let Ok(Some(ev)) = tokio::time::timeout_at(deadline, gen_rx.recv()).await {
            saw_started |= ev.message_id == id
                && ev.generation_id == generation
                && ev.kind == GenEventKind::Started;
            session.on_gen_event(ev).await;
        }
        saw_started
    }

    /// Run an explicit CLI B whose guest program cannot start, through its
    /// normal finalization, and assert nothing ever opened.
    async fn guest_that_never_starts_keeps_the_bridge_blocked(
        cli: crate::harness::fake_guest::GuestCli,
        expected_error: &str,
    ) {
        use crate::harness::fake_guest::FakeGuest;
        use crate::pilot::input::press_key_repeat_command;

        let mut rig = CliRig::new().await;
        let mut client_a = rig.stop_and_retire_cli_a().await;

        // B passes the provider check and its outer launcher spawns fine, but
        // the guest program cannot execute.
        let guest = FakeGuest::new(rig.dir.path(), cli);
        rig.session.shared.set_launcher(guest.launcher.clone());
        let (b_id, b_gen, _) = rig.start_cli("Explicit CLI B").await;
        guest.outer_spawned().await;

        // The outer spawn alone authorizes nothing: after the available
        // session events a new client still cannot act, but may initialize
        // and list tools.
        let mut saw_started =
            feed_queued_events(&mut rig.session, &mut rig.gen_rx, &b_id, b_gen).await;
        let mut during = LoopbackClient::connect(rig.port).await;
        assert_loopback_blocked(&mut during).await;
        let listed = during.rpc("tools/list", serde_json::json!({})).await;
        assert!(!listed["result"]["tools"].as_array().unwrap().is_empty());

        // The guest fails and the session finalizes B normally. Every event
        // of B is observed up to and including its finalization.
        guest.run_guest();
        let mut failure = None;
        pump_gen_events(&mut rig.session, &mut rig.gen_rx, |ev| {
            if ev.message_id != b_id || ev.generation_id != b_gen {
                return false;
            }
            match &ev.kind {
                GenEventKind::Started => {
                    saw_started = true;
                    false
                }
                GenEventKind::Finished { status, error_text } => {
                    failure = Some((*status, error_text.clone()));
                    true
                }
                _ => false,
            }
        })
        .await;
        assert!(
            !saw_started,
            "a guest program that cannot start never reports a start"
        );
        let (status, error_text) = failure.expect("B finished");
        assert_eq!(status, MessageStatus::Error);
        let error_text = error_text.unwrap_or_default();
        assert!(
            error_text.contains(expected_error),
            "the launch error is visible: {error_text}"
        );
        assert!(!rig.session.gens.contains_key(&b_id), "B was finalized");

        // The original block holds for every socket, old, startup and new, and
        // the fake service never received another command. Initialization and
        // listing stay available.
        let mut after = LoopbackClient::connect(rig.port).await;
        assert_loopback_blocked(&mut after).await;
        assert_loopback_blocked(&mut during).await;
        assert_loopback_blocked(&mut client_a).await;
        let listed = after.rpc("tools/list", serde_json::json!({})).await;
        assert!(!listed["result"]["tools"].as_array().unwrap().is_empty());
        assert!(!rig.pilot.is_stoppable());
        assert_eq!(
            rig.commands(),
            vec![press_key_repeat_command("BACK", 1, None).unwrap()]
        );
        rig.finish().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn cli_whose_guest_program_fails_after_its_launcher_spawned_never_reopens_the_bridge() {
        use crate::harness::fake_guest::GuestCli;

        // The guest has no `agy` at all: lookup fails.
        guest_that_never_starts_keeps_the_bridge_blocked(GuestCli::Missing, "command not found")
            .await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn cli_that_resolves_in_the_guest_but_cannot_execute_never_reopens_the_bridge() {
        use crate::harness::fake_guest::GuestCli;

        // Lookup succeeds (an executable `agy` is on the guest PATH) but its
        // interpreter line names a file that does not exist, so executing it
        // fails after the launcher spawned and the program resolved.
        guest_that_never_starts_keeps_the_bridge_blocked(
            GuestCli::BadInterpreter,
            "agy did not start inside the guest",
        )
        .await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn guest_cli_that_runs_reopens_the_bridge_without_a_second_message() {
        use crate::harness::fake_guest::{FakeGuest, GuestCli};
        use crate::pilot::input::press_key_repeat_command;

        let mut rig = CliRig::new().await;
        let mut client_a = rig.stop_and_retire_cli_a().await;

        let guest = FakeGuest::new(rig.dir.path(), GuestCli::InitRecord);
        rig.session.shared.set_launcher(guest.launcher.clone());
        let (b_id, b_gen, _) = rig.start_cli("Explicit CLI B").await;
        guest.outer_spawned().await;

        // A socket that connects while the guest is still starting is denied.
        let started_early =
            feed_queued_events(&mut rig.session, &mut rig.gen_rx, &b_id, b_gen).await;
        assert!(!started_early, "the launcher spawning is not a start");
        let mut startup = LoopbackClient::connect(rig.port).await;
        assert_loopback_blocked(&mut startup).await;

        // The guest reaches its CLI and the CLI prints its own initialization
        // record: that evidence, and nothing else, reopens it.
        guest.run_guest();
        pump_gen_events(&mut rig.session, &mut rig.gen_rx, |ev| {
            ev.message_id == b_id && ev.generation_id == b_gen && ev.kind == GenEventKind::Started
        })
        .await;
        // Initialize, list tools and perform the first permitted action, all
        // on the same sockets and without a second user message.
        let listed = startup.rpc("tools/list", serde_json::json!({})).await;
        assert!(!listed["result"]["tools"].as_array().unwrap().is_empty());
        let acted = startup.press("MENU").await;
        assert_eq!(acted["result"]["isError"], false, "{acted}");
        let mut fresh = LoopbackClient::connect(rig.port).await;
        let fresh_res = fresh.press("HOME").await;
        assert_eq!(fresh_res["result"]["isError"], false, "{fresh_res}");
        assert_loopback_blocked(&mut client_a).await;
        assert_eq!(
            rig.commands(),
            vec![
                press_key_repeat_command("BACK", 1, None).unwrap(),
                press_key_repeat_command("MENU", 1, None).unwrap(),
                press_key_repeat_command("HOME", 1, None).unwrap(),
            ]
        );
        rig.finish().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn guest_cli_whose_mcp_child_presents_the_launch_token_reopens_the_bridge() {
        use crate::harness::fake_guest::{FakeGuest, GuestCli};
        use crate::pilot::input::press_key_repeat_command;

        let mut rig = CliRig::new().await;
        let mut client_a = rig.stop_and_retire_cli_a().await;

        // The guest CLI prints nothing: its only evidence is the real MCP shim
        // it starts as a child, which presents the token it inherited.
        let guest = FakeGuest::new(rig.dir.path(), GuestCli::ShimAck { port: rig.port });
        rig.session.shared.set_launcher(guest.launcher.clone());
        let (b_id, b_gen, _) = rig.start_cli("Explicit CLI B").await;
        guest.outer_spawned().await;
        let mut startup = LoopbackClient::connect(rig.port).await;
        assert_loopback_blocked(&mut startup).await;

        guest.run_guest();
        pump_gen_events(&mut rig.session, &mut rig.gen_rx, |ev| {
            ev.message_id == b_id && ev.generation_id == b_gen && ev.kind == GenEventKind::Started
        })
        .await;
        let acted = startup.press("MENU").await;
        assert_eq!(acted["result"]["isError"], false, "{acted}");
        let mut fresh = LoopbackClient::connect(rig.port).await;
        assert_eq!(fresh.press("HOME").await["result"]["isError"], false);
        assert_loopback_blocked(&mut client_a).await;
        assert_eq!(
            rig.commands(),
            vec![
                press_key_repeat_command("BACK", 1, None).unwrap(),
                press_key_repeat_command("MENU", 1, None).unwrap(),
                press_key_repeat_command("HOME", 1, None).unwrap(),
            ]
        );
        rig.finish().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn running_guest_cli_without_evidence_is_never_opened_by_generic_connections() {
        use crate::harness::fake_guest::{FakeGuest, GuestCli};
        use crate::pilot::input::press_key_repeat_command;

        let mut rig = CliRig::new().await;
        let mut client_a = rig.stop_and_retire_cli_a().await;

        // The CLI really runs but produces no evidence of it. Connections,
        // initialization, listing, tool requests and a forged or misplaced
        // acknowledgement are all generic: none of them can own the run.
        let guest = FakeGuest::new(rig.dir.path(), GuestCli::Silent);
        rig.session.shared.set_launcher(guest.launcher.clone());
        let (b_id, b_gen, _) = rig.start_cli("Explicit CLI B").await;
        guest.outer_spawned().await;
        guest.run_guest();

        let mut generic = LoopbackClient::connect(rig.port).await;
        let listed = generic.rpc("tools/list", serde_json::json!({})).await;
        assert!(!listed["result"]["tools"].as_array().unwrap().is_empty());
        assert_loopback_blocked(&mut generic).await;
        let mut forger = LoopbackClient::connect_raw(rig.port).await;
        forger
            .send_raw("{\"mesa_launch_ack\":\"00000000000000000000000000000000\"}")
            .await;
        let init = forger.rpc("initialize", serde_json::json!({})).await;
        assert_eq!(init["result"]["serverInfo"]["name"], "mesa-pilot");
        assert_loopback_blocked(&mut forger).await;

        let saw_started = feed_events_for(
            &mut rig.session,
            &mut rig.gen_rx,
            std::time::Duration::from_millis(400),
            &b_id,
            b_gen,
        )
        .await;
        assert!(!saw_started, "no evidence, no start");
        let mut fresh = LoopbackClient::connect(rig.port).await;
        assert_loopback_blocked(&mut fresh).await;
        assert_loopback_blocked(&mut generic).await;
        assert_loopback_blocked(&mut client_a).await;
        assert_eq!(
            rig.commands(),
            vec![press_key_repeat_command("BACK", 1, None).unwrap()]
        );
        rig.finish().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn start_evidence_arriving_after_stop_never_reopens_the_bridge() {
        use crate::harness::fake_guest::{FakeGuest, GuestCli};
        use crate::pilot::input::press_key_repeat_command;

        let mut rig = CliRig::new().await;
        let mut client_a = rig.stop_and_retire_cli_a().await;

        // B's CLI runs but withholds its initialization record. The user
        // stops Pilot first; the success signal arrives afterwards.
        let guest = FakeGuest::new(rig.dir.path(), GuestCli::Withheld);
        rig.session.shared.set_launcher(guest.launcher.clone());
        let (b_id, b_gen, _) = rig.start_cli("Explicit CLI B").await;
        guest.outer_spawned().await;
        guest.run_guest();
        rig.session.on_app_command(ClientBody::StopPilot).await;

        guest.release_evidence();
        let saw_started = feed_events_for(
            &mut rig.session,
            &mut rig.gen_rx,
            std::time::Duration::from_millis(600),
            &b_id,
            b_gen,
        )
        .await;
        assert!(saw_started, "the late success signal did arrive");

        // It changed nothing: the permission it would have used was revoked.
        let mut fresh = LoopbackClient::connect(rig.port).await;
        assert_loopback_blocked(&mut fresh).await;
        assert_loopback_blocked(&mut client_a).await;
        assert_eq!(
            rig.commands(),
            vec![press_key_repeat_command("BACK", 1, None).unwrap()]
        );
        rig.finish().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn first_attempt_failing_before_authorization_then_automatic_retry_authorizes_once() {
        use crate::harness::fake_guest::{FakeGuest, GuestCli};
        use crate::pilot::input::press_key_repeat_command;

        let mut rig = CliRig::new().await;
        let mut client_a = rig.stop_and_retire_cli_a().await;

        // Attempt 1 dies of a transient network error before it produced any
        // evidence; the run retries automatically and attempt 2 does.
        let guest = FakeGuest::new(rig.dir.path(), GuestCli::FlakyThenInitRecord);
        rig.session.shared.set_launcher(guest.launcher.clone());
        let (b_id, b_gen, _) = rig.start_cli("Explicit CLI B").await;
        // Hold the run in the pause between its attempts (no elapsed time).
        let pause = crate::harness::spawn_gate::RetryGate::install(&b_id);
        guest.outer_spawned().await;
        // A socket accepted during attempt 1's startup belongs to the attempt
        // that is about to fail.
        let mut attempt_one = LoopbackClient::connect(rig.port).await;
        assert_loopback_blocked(&mut attempt_one).await;
        guest.run_guest();

        // Attempt 1 has ended unconfirmed and the retry has not begun: a
        // client accepted now (initialization completed) belongs to neither
        // attempt and must stay blocked after the retry succeeds.
        tokio::time::timeout(std::time::Duration::from_secs(10), pause.reached())
            .await
            .expect("the run reaches the pause between attempts");
        let mut between = LoopbackClient::connect(rig.port).await;
        assert_loopback_blocked(&mut between).await;
        pause.release();

        // Nothing authorizes during attempt 1 or the gap before the retry:
        // observe events until the retry's start signal arrives.
        let mut starts = 0;
        let mut finished = false;
        pump_gen_events(&mut rig.session, &mut rig.gen_rx, |ev| {
            if ev.message_id != b_id || ev.generation_id != b_gen {
                return false;
            }
            match &ev.kind {
                GenEventKind::Started => {
                    starts += 1;
                    true
                }
                GenEventKind::Finished { .. } => {
                    finished = true;
                    true
                }
                _ => false,
            }
        })
        .await;
        assert!(!finished, "the run was retried, not finished");
        assert_eq!(starts, 1, "exactly one start, from the retry");

        // Evidence of the retry authorizes it: the failed attempt's socket
        // stays dead and a fresh one acts.
        assert_loopback_blocked(&mut attempt_one).await;
        assert_loopback_blocked(&mut between).await;
        let mut fresh = LoopbackClient::connect(rig.port).await;
        assert_eq!(fresh.press("HOME").await["result"]["isError"], false);
        assert_loopback_blocked(&mut client_a).await;
        // Neither the failed attempt's nor the paused connection dispatched.
        assert_eq!(
            rig.commands(),
            vec![
                press_key_repeat_command("BACK", 1, None).unwrap(),
                press_key_repeat_command("HOME", 1, None).unwrap(),
            ]
        );
        rig.finish().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn stale_cancelled_or_replaced_cli_start_signals_cannot_reopen_but_a_live_start_does() {
        use crate::pilot::input::press_key_repeat_command;

        let mut rig = CliRig::new().await;
        let mut client_a = rig.stop_and_retire_cli_a().await;

        // C: explicit and eligible, but cancelled before its start signal
        // reaches the session.
        let (c_id, c_gen, c_session) = rig.start_cli("Cancelled before start").await;
        let started_c = next_gen_event(&mut rig.session, &mut rig.gen_rx, |ev| {
            ev.message_id == c_id && ev.generation_id == c_gen && ev.kind == GenEventKind::Started
        })
        .await;
        rig.session.on_cancel_generation(&c_session);
        rig.session.on_gen_event(started_c).await;
        let mut probe_c = LoopbackClient::connect(rig.port).await;
        assert_loopback_blocked(&mut probe_c).await;
        rig.session
            .finalize_gen(&c_id, MessageStatus::Cancelled, None)
            .await;

        // D: replaced by a newer generation before its start signal arrives.
        let (d_id, d_gen, d_session) = rig.start_cli("Replaced before start").await;
        let started_d = next_gen_event(&mut rig.session, &mut rig.gen_rx, |ev| {
            ev.message_id == d_id && ev.generation_id == d_gen && ev.kind == GenEventKind::Started
        })
        .await;
        let replacement = rig
            .session
            .insert_live_gen(&d_id, &d_session, "cli-agy", "default");
        assert_ne!(replacement.generation_id, d_gen);
        rig.session.on_gen_event(started_d).await;
        let mut probe_d = LoopbackClient::connect(rig.port).await;
        assert_loopback_blocked(&mut probe_d).await;
        rig.session
            .finalize_gen(&d_id, MessageStatus::Cancelled, None)
            .await;

        // E: an eligible new CLI. A socket that connects during startup is
        // denied until the positive start signal, then one fresh action works.
        let (e_id, e_gen, _) = rig.start_cli("Eligible CLI E").await;
        let mut startup_e = LoopbackClient::connect(rig.port).await;
        assert_loopback_blocked(&mut startup_e).await;
        pump_gen_events(&mut rig.session, &mut rig.gen_rx, |ev| {
            ev.message_id == e_id && ev.generation_id == e_gen && ev.kind == GenEventKind::Started
        })
        .await;
        let acted = startup_e.press("MENU").await;
        assert_eq!(acted["result"]["isError"], false, "{acted}");
        let mut fresh_e = LoopbackClient::connect(rig.port).await;
        let fresh = fresh_e.press("HOME").await;
        assert_eq!(fresh["result"]["isError"], false, "{fresh}");

        // Every earlier socket stays blocked.
        assert_loopback_blocked(&mut client_a).await;
        assert_loopback_blocked(&mut probe_c).await;
        assert_loopback_blocked(&mut probe_d).await;
        assert_eq!(
            rig.commands(),
            vec![
                press_key_repeat_command("BACK", 1, None).unwrap(),
                press_key_repeat_command("MENU", 1, None).unwrap(),
                press_key_repeat_command("HOME", 1, None).unwrap(),
            ]
        );
        rig.finish().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn stop_stays_available_across_model_pause_and_clears_after_stop_or_finalize() {
        use std::sync::Mutex;

        use crate::pilot::input::press_key_repeat_command;
        use crate::pilot::rish::DEFAULT_APP_ID;
        use crate::pilot::stop::STOPPED_BY_USER;
        use crate::pilot::PilotService;

        for use_notification_stop in [false, true] {
            let transport = Arc::new(RecordingTransport::new());
            let dir = tempfile::tempdir().expect("tempdir");
            let runner = Arc::new(SessionRunner {
                commands: Mutex::new(Vec::new()),
            });
            let pilot = Arc::new(PilotService::with_runner(
                dir.path(),
                DEFAULT_APP_ID,
                runner.clone(),
            ));
            let shared = Arc::new(Shared::with_pilot(
                transport.clone(),
                dir.path().to_path_buf(),
                Arc::clone(&pilot),
            ));
            let (writer_tx, writer_rx) = std_mpsc::channel();
            drop(writer_rx);
            let (outbound_tx, mut outbound_rx) = mpsc::channel(64);
            let mut session = Session::new(shared, writer_tx, outbound_tx);

            // Ordinary chat never lights up Pilot Stop.
            let _idle = session.insert_live_gen("msg-idle", "ses-idle", "anthropic", "claude-test");
            session.sync_pilot_status().await;
            session.send_app_snapshot().await;
            let bodies = drain_daemon_bodies(&mut outbound_rx);
            assert_eq!(latest_snapshot_pilot_active(&bodies), Some(false));

            // Request 1 completes its first call (zero live calls while model thinks).
            let gen1 = session.insert_live_gen("msg-1", "ses-1", "anthropic", "claude-test");
            let owner1 = PilotOwner::new("msg-1", gen1.generation_id, gen1.token.clone());
            let call1 = pilot
                .admit(&CallScope::Request(owner1.clone()))
                .expect("first call admitted");
            assert!(pilot
                .run(&call1, &press_key_repeat_command("BACK", 1, None).unwrap())
                .await
                .is_ok());
            drop(call1);
            assert!(!pilot.is_active(), "live call count is zero during pause");

            // UI status and snapshot both keep Stop reachable during the gap.
            session.sync_pilot_status().await;
            session.send_app_snapshot().await;
            let bodies = drain_daemon_bodies(&mut outbound_rx);
            assert_eq!(latest_pilot_active_from_frames(&bodies), Some(true));
            assert_eq!(latest_snapshot_pilot_active(&bodies), Some(true));

            // Trigger Stop (foreground or notification) during the gap.
            if use_notification_stop {
                session.on_pilot_action("stop".to_owned()).await;
            } else {
                session.on_app_command(ClientBody::StopPilot).await;
            }
            assert!(gen1.token.is_cancelled());
            let bodies = drain_daemon_bodies(&mut outbound_rx);
            assert_eq!(latest_pilot_active_from_frames(&bodies), Some(false));
            session.send_app_snapshot().await;
            let bodies = drain_daemon_bodies(&mut outbound_rx);
            assert_eq!(latest_snapshot_pilot_active(&bodies), Some(false));

            // Second dispatch on the stopped request is refused.
            let refused = pilot.admit(&CallScope::Request(owner1));
            assert_eq!(refused.err().as_deref(), Some(STOPPED_BY_USER));
            assert_eq!(runner.commands.lock().unwrap().len(), 1);

            session
                .finalize_gen("msg-1", MessageStatus::Cancelled, None)
                .await;

            // Fresh run works and clears cleanly on normal finalization.
            let gen2 = session.insert_live_gen("msg-2", "ses-1", "anthropic", "claude-test");
            let owner2 = PilotOwner::new("msg-2", gen2.generation_id, gen2.token.clone());
            let call2 = pilot
                .admit(&CallScope::Request(owner2))
                .expect("fresh run acts");
            assert!(pilot
                .run(&call2, &press_key_repeat_command("HOME", 1, None).unwrap())
                .await
                .is_ok());
            drop(call2);
            session.sync_pilot_status().await;
            let bodies = drain_daemon_bodies(&mut outbound_rx);
            assert_eq!(latest_pilot_active_from_frames(&bodies), Some(true));

            session
                .finalize_gen("msg-2", MessageStatus::Complete, None)
                .await;
            let bodies = drain_daemon_bodies(&mut outbound_rx);
            assert_eq!(latest_pilot_active_from_frames(&bodies), Some(false));
            session.send_app_snapshot().await;
            let bodies = drain_daemon_bodies(&mut outbound_rx);
            assert_eq!(latest_snapshot_pilot_active(&bodies), Some(false));
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn two_pilot_chats_stop_conservatively_preserving_text_chat_and_stale_finalizers() {
        let transport = Arc::new(RecordingTransport::new());
        let dir = tempfile::tempdir().expect("tempdir");
        let shared = Arc::new(Shared::new(transport.clone(), dir.path().to_path_buf()));
        let (writer_tx, writer_rx) = std_mpsc::channel();
        drop(writer_rx);
        let (outbound_tx, mut outbound_rx) = mpsc::channel(64);
        let mut session = Session::new(shared, writer_tx, outbound_tx);
        let pilot = session.shared.pilot();

        // Two chats have both used Pilot; a third chat is plain text.
        let chat1 = session.insert_live_gen("msg-1", "ses-1", "anthropic", "claude-test");
        let chat2 = session.insert_live_gen("msg-2", "ses-2", "anthropic", "claude-test");
        let text_chat = session.insert_live_gen("msg-text", "ses-3", "anthropic", "claude-test");

        let owner1 = PilotOwner::new("msg-1", chat1.generation_id, chat1.token.clone());
        let owner2 = PilotOwner::new("msg-2", chat2.generation_id, chat2.token.clone());
        drop(
            pilot
                .admit(&CallScope::Request(owner1))
                .expect("chat1 pilot"),
        );
        drop(
            pilot
                .admit(&CallScope::Request(owner2))
                .expect("chat2 pilot"),
        );

        // Global Stop cancels both Pilot-using runs conservatively and preserves plain text.
        session.on_app_command(ClientBody::StopPilot).await;
        assert!(chat1.token.is_cancelled());
        assert!(chat2.token.is_cancelled());
        assert!(!text_chat.token.is_cancelled());

        // Start a newer Pilot run (`msg-new`) BEFORE the stopped older runs finalize:
        // stale finalizers for `msg-1` / `msg-2` must NOT clear `msg-new`'s controls.
        let newer = session.insert_live_gen("msg-new", "ses-1", "anthropic", "claude-test");
        let owner_new = PilotOwner::new("msg-new", newer.generation_id, newer.token.clone());
        drop(
            pilot
                .admit(&CallScope::Request(owner_new))
                .expect("newer pilot"),
        );
        session.sync_pilot_status().await;
        let _ = drain_daemon_bodies(&mut outbound_rx);
        let clears_before = pilot_clears(&transport);

        session
            .finalize_gen("msg-1", MessageStatus::Cancelled, None)
            .await;
        session
            .finalize_gen("msg-2", MessageStatus::Cancelled, None)
            .await;
        assert_eq!(
            pilot_clears(&transport),
            clears_before,
            "stale finalizers must not send pilot_clear while a newer Pilot run is active"
        );
        session.send_app_snapshot().await;
        let bodies = drain_daemon_bodies(&mut outbound_rx);
        assert_eq!(latest_snapshot_pilot_active(&bodies), Some(true));

        session
            .finalize_gen("msg-new", MessageStatus::Complete, None)
            .await;
        assert_eq!(pilot_clears(&transport), clears_before + 1);
        session.send_app_snapshot().await;
        let bodies = drain_daemon_bodies(&mut outbound_rx);
        assert_eq!(latest_snapshot_pilot_active(&bodies), Some(false));
    }
}
