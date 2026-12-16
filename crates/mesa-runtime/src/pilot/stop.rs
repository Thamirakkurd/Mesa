//! User Stop policy for the pilot plane.
//!
//! Two different cancellations live here and must stay apart:
//!
//! * **User Stop** ([`PilotService::user_stop`]): the user pressed Pilot Stop
//!   (foreground button, notification or overlay). The request that owned the
//!   automation is stopped for good: its cancellation token is cancelled, so no
//!   later call, fresh call token, model response, retry or automatic
//!   continuation can start another device action for it. Cancelling the token
//!   is sticky, which is what makes the stop outlive the individual calls.
//! * **Low-level recovery**: the priority `return_to_mesa` path frees a stuck
//!   shell so it can be recycled. It never marks a request stopped. The manual
//!   Back to Mesa button uses [`PilotService::stop_active`], which cancels every
//!   live call. An agent `return_to_mesa` instead cancels only the call that
//!   actually holds the serialized shell slot (`recover_shell_holder`, see
//!   [`ShellGuard`]) plus the input still queued behind it; unrelated live
//!   calls (a CI watch polling without the shell) and the waiting agent keep
//!   their own cancellation state, so only a real Stop or request cancellation
//!   can end them.
//!
//! Ownership is reliable only where the caller knows its request. API tool-loop
//! calls carry a [`PilotOwner`] (message id + generation id + the generation's
//! own token). The loopback CLI bridge is shared by every connection and has no
//! owner, so a user Stop latches it: every connection that existed at that
//! point is dead forever and new connections stay blocked until an explicit
//! user-authorized run is confirmed started
//! ([`PilotService::confirm_harness_started`]) or Pilot is explicitly
//! re-enabled ([`PilotService::arm_bridge`]). Registering a run
//! ([`PilotService::register_harness`]) only tracks its cancellation and
//! records whether it may reopen the bridge; the child process may still fail
//! to start, so registration alone never opens anything. Each eligible launch
//! owns its own startup window (a bridge epoch minted at its registration), so
//! sockets accepted for an earlier request that failed, was cancelled or
//! overlapped another start are never lent to the request that succeeds.

use std::collections::HashMap;
use std::fmt;
use std::sync::atomic::Ordering;
use std::sync::{Arc, MutexGuard, PoisonError};

use tokio_util::sync::CancellationToken;

use super::{PilotCall, PilotService};

/// Tool-result text for a call refused because its request was stopped.
pub const STOPPED_BY_USER: &str = "mesa-pilot automation was stopped by the user; no device \
     action was sent. Do not retry this action; wait for the user's next instruction.";

/// Tool-result text for a bridge call refused until the user starts a new run.
pub const BRIDGE_BLOCKED: &str = "mesa-pilot automation was stopped by the user and stays \
     blocked for this connection; no device action was sent. Wait for the user to start a \
     new request.";

/// The request (API generation) that owns a stream of pilot calls.
///
/// `token` is the generation's own cancellation token, so Stop, a chat Stop
/// and a replaced generation all stop the same way and never un-stop.
#[derive(Clone)]
pub struct PilotOwner {
    tag: String,
    generation_id: u64,
    token: CancellationToken,
}

impl PilotOwner {
    /// Owner for generation `generation_id` of message `tag`.
    pub fn new(tag: &str, generation_id: u64, token: CancellationToken) -> Self {
        Self {
            tag: tag.to_owned(),
            generation_id,
            token,
        }
    }

    /// Owning message id (also the left-Mesa attribution tag).
    pub fn tag(&self) -> &str {
        &self.tag
    }

    /// Whether the owning request was cancelled (Stop, replaced or finished).
    pub fn is_stopped(&self) -> bool {
        self.token.is_cancelled()
    }
}

impl fmt::Debug for PilotOwner {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PilotOwner")
            .field("tag", &self.tag)
            .field("generation_id", &self.generation_id)
            .finish()
    }
}

impl PartialEq for PilotOwner {
    fn eq(&self, other: &Self) -> bool {
        self.tag == other.tag && self.generation_id == other.generation_id
    }
}

/// One loopback bridge connection's right to act, minted at accept time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BridgeLease {
    epoch: u64,
}

/// Who a [`super::mcp::PilotServer`] acts for.
#[derive(Debug, Clone, Default, PartialEq)]
pub enum CallScope {
    /// No stop memory beyond the per-call token (standalone binary, probes).
    #[default]
    Direct,
    /// One loopback bridge connection (CLI harnesses; ownership unknown).
    Bridge(BridgeLease),
    /// One API request that owns its calls.
    Request(PilotOwner),
}

/// What kind of caller a live call belongs to (decides who a Stop reaches).
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum CallKind {
    Direct,
    Bridge,
    Request,
}

/// One registered in-flight call.
pub(super) struct LiveCall {
    token: CancellationToken,
    kind: CallKind,
}

/// A request that has issued pilot calls and so can be user-stopped.
struct OwnerEntry {
    generation_id: u64,
    token: CancellationToken,
    user_stopped: bool,
}

/// An accepted, Pilot-capable CLI harness run (single chat or writable
/// orchestrator stage).
///
/// The loopback bridge has no per-request identity, so tracking active and
/// stopped-but-unretired harness runs keeps Stop reachable between tool calls
/// and prevents a fresh run from unblocking the bridge while a stopped CLI
/// client is still alive.
struct HarnessEntry {
    generation_id: u64,
    token: CancellationToken,
    user_stopped: bool,
    /// This run was explicitly requested by the user and may reopen a
    /// stopped bridge, but only once its CLI process is confirmed started
    /// ([`PilotService::confirm_harness_started`]). Registration alone never
    /// opens anything, so a launch that fails before the process exists
    /// leaves the bridge blocked. Consumed by the first start signal and
    /// revoked by Stop or by disabling `mesa-pilot`.
    launch_pending: bool,
    /// This launch's own startup window on the blocked bridge, minted when
    /// it registered. Present only while the launch is pending.
    launch: Option<LaunchWindow>,
}

/// The startup window of one pending launch on a blocked bridge.
///
/// Sockets accepted while `epoch` is current were accepted during this
/// request's startup. Which request they belong to is only known when no
/// other launch was pending at the same time.
#[derive(Clone, Copy)]
struct LaunchWindow {
    /// Bridge epoch minted for this window.
    epoch: u64,
    /// Another launch was pending while this one started, so a socket from
    /// the window cannot be attributed to one request and must stay blocked.
    overlapped: bool,
}

/// The call that holds the serialized shell slot right now.
struct ShellHolder {
    /// Monotonic id of this hold (never reused), so a recovery attempt that
    /// observed one holder can never cancel the next one.
    serial: u64,
    token: CancellationToken,
}

/// Everything the Stop policy needs, behind one lock so admission and Stop
/// are atomic with respect to each other.
#[derive(Default)]
pub(super) struct StopState {
    next_call: u64,
    live: HashMap<u64, LiveCall>,
    owners: HashMap<String, OwnerEntry>,
    harnesses: HashMap<String, HarnessEntry>,
    bridge_epoch: u64,
    bridge_blocked: bool,
    /// A bridge call was admitted since the last re-arm / latch.
    bridge_engaged: bool,
    /// The call holding the serialized shell slot (see [`ShellGuard`]).
    shell_holder: Option<ShellHolder>,
    next_hold: u64,
    /// Calls queued for the shell slot, by wait id.
    shell_waiters: HashMap<u64, CancellationToken>,
    next_wait: u64,
}

impl StopState {
    /// A pending launch ended without opening the bridge (spawn or launch
    /// failure, cancellation, replacement, revoked permission). Its entry or
    /// window must already be gone, so only the other launches are counted.
    ///
    /// While the bridge is blocked the epoch rotates, so every socket
    /// accepted during the ended window dies, and each remaining launch gets
    /// a fresh window of its own (unambiguous again when only one is left).
    /// When the bridge is already open (another request confirmed first) no
    /// working connection is touched: nothing is rotated, only the stale
    /// windows are dropped.
    fn retire_launch_window(&mut self) {
        if !self.bridge_blocked {
            for entry in self.harnesses.values_mut() {
                entry.launch = None;
            }
            return;
        }
        self.bridge_epoch = self.bridge_epoch.wrapping_add(1);
        let epoch = self.bridge_epoch;
        let remaining = self
            .harnesses
            .values()
            .filter(|entry| entry.launch.is_some())
            .count();
        for entry in self.harnesses.values_mut() {
            if entry.launch.is_some() {
                entry.launch = Some(LaunchWindow {
                    epoch,
                    overlapped: remaining > 1,
                });
            }
        }
    }

    /// Revoke every launch permission that is still waiting for its process.
    fn revoke_pending_launches(&mut self) {
        let mut had_window = false;
        for entry in self.harnesses.values_mut() {
            entry.launch_pending = false;
            had_window |= entry.launch.take().is_some();
        }
        if had_window {
            self.retire_launch_window();
        }
    }
}

/// The serialized `rish` slot, with its holder recorded for the lifetime of
/// the guard (warm-up and command execution included).
///
/// Recovery cancels exactly this holder instead of every live call. The record
/// is cleared in `Drop` before the slot itself is released, so it can never
/// name a call that no longer holds the slot, and a new holder always gets a
/// new serial.
pub(super) struct ShellGuard<'a> {
    service: &'a PilotService,
    serial: u64,
    _slot: tokio::sync::MutexGuard<'a, ()>,
}

impl Drop for ShellGuard<'_> {
    fn drop(&mut self) {
        let mut state = self.service.stop_state();
        if state
            .shell_holder
            .as_ref()
            .is_some_and(|holder| holder.serial == self.serial)
        {
            state.shell_holder = None;
        }
    }
}

/// A call queued for the shell slot; unregisters on every exit path.
pub(super) struct ShellWait<'a> {
    service: &'a PilotService,
    id: u64,
}

impl Drop for ShellWait<'_> {
    fn drop(&mut self) {
        self.service.stop_state().shell_waiters.remove(&self.id);
    }
}

impl PilotService {
    fn stop_state(&self) -> MutexGuard<'_, StopState> {
        self.stop.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Begin one cancellable, ownerless call (status probes, self-tests,
    /// priority return). User Stop and low-level recovery both reach it.
    pub fn begin_call(self: &Arc<Self>) -> PilotCall {
        let mut state = self.stop_state();
        self.register_call(&mut state, CallKind::Direct, CancellationToken::new())
    }

    /// Begin one direct call bound as a child of `parent` (nested operations
    /// such as agent `return_to_mesa` primary/fallback execution).
    pub(super) fn begin_child_call(self: &Arc<Self>, parent: &CancellationToken) -> PilotCall {
        let mut state = self.stop_state();
        self.register_call(&mut state, CallKind::Direct, parent.child_token())
    }

    fn register_call(
        self: &Arc<Self>,
        state: &mut StopState,
        kind: CallKind,
        token: CancellationToken,
    ) -> PilotCall {
        state.next_call = state.next_call.wrapping_add(1);
        let id = state.next_call;
        let stop_epoch = self.stop_epoch();
        state.live.insert(
            id,
            LiveCall {
                token: token.clone(),
                kind,
            },
        );
        PilotCall::new(Arc::clone(self), id, token, stop_epoch)
    }

    pub(super) fn unregister_call(&self, id: u64) {
        self.stop_state().live.remove(&id);
    }

    /// Admit one tool call for `scope`, or refuse it because its request was
    /// stopped. Runs before anything is marked, announced or sent, and under
    /// the same lock [`Self::user_stop`] takes, so a call is either admitted
    /// (and then reached by a later Stop) or refused.
    pub fn admit(self: &Arc<Self>, scope: &CallScope) -> Result<PilotCall, String> {
        let mut state = self.stop_state();
        match scope {
            CallScope::Direct => {
                Ok(self.register_call(&mut state, CallKind::Direct, CancellationToken::new()))
            }
            CallScope::Bridge(lease) => {
                if state.bridge_blocked || lease.epoch != state.bridge_epoch {
                    return Err(BRIDGE_BLOCKED.to_owned());
                }
                state.bridge_engaged = true;
                Ok(self.register_call(&mut state, CallKind::Bridge, CancellationToken::new()))
            }
            CallScope::Request(owner) => {
                if owner.token.is_cancelled() {
                    return Err(STOPPED_BY_USER.to_owned());
                }
                let held = state
                    .owners
                    .get(&owner.tag)
                    .map(|entry| entry.generation_id);
                match held {
                    // A newer generation already owns this message id: this
                    // one was replaced and must not act.
                    Some(held) if held > owner.generation_id => {
                        return Err(STOPPED_BY_USER.to_owned());
                    }
                    Some(held) if held == owner.generation_id => {}
                    _ => {
                        state.owners.insert(
                            owner.tag.clone(),
                            OwnerEntry {
                                generation_id: owner.generation_id,
                                token: owner.token.clone(),
                                user_stopped: false,
                            },
                        );
                    }
                }
                // A child of the request token: cancelling the request
                // cancels the call, and `stop_active` can still cancel it
                // alone for recovery.
                let token = owner.token.child_token();
                Ok(self.register_call(&mut state, CallKind::Request, token))
            }
        }
    }

    /// Mint a lease for a newly accepted bridge connection.
    pub fn bridge_lease(&self) -> BridgeLease {
        BridgeLease {
            epoch: self.stop_state().bridge_epoch,
        }
    }

    /// Re-arm the CLI bridge when Pilot is explicitly re-enabled. A CLI run
    /// reopens it only through [`Self::confirm_harness_started`].
    ///
    /// Every connection that existed while the bridge was blocked stays dead
    /// (a reconnect made after the Stop could still be the stopped run's
    /// client); only connections accepted from now on may act. Arming an
    /// unblocked bridge changes nothing, so a second user message cannot
    /// kill the connection of the run the first one just started. While any
    /// stopped CLI harness run is still live/unretired, the bridge stays
    /// blocked so a still-running old client can never regain access.
    pub fn arm_bridge(&self) {
        let mut state = self.stop_state();
        if state.bridge_blocked && !state.harnesses.values().any(|entry| entry.user_stopped) {
            state.bridge_blocked = false;
            state.bridge_epoch = state.bridge_epoch.wrapping_add(1);
            // The rotation above supersedes every pending startup window.
            for entry in state.harnesses.values_mut() {
                entry.launch = None;
            }
        }
    }

    /// Latch the CLI bridge if it was engaged (used when `mesa-pilot` is
    /// explicitly disabled in MCP settings). Disabling it also revokes every
    /// launch permission that is still waiting for its process to start.
    pub fn latch_bridge_if_engaged(&self) {
        let mut state = self.stop_state();
        if state.bridge_engaged {
            state.bridge_blocked = true;
            state.bridge_epoch = state.bridge_epoch.wrapping_add(1);
            state.bridge_engaged = false;
        }
        state.revoke_pending_launches();
    }

    /// Register an accepted Pilot-capable CLI harness run for cancellation
    /// tracking, and record whether it may reopen a stopped bridge.
    ///
    /// Registration never opens the bridge: the child process does not exist
    /// yet, and command construction or spawn can still fail. `allow_arm` is
    /// only permission, granted to an explicitly requested run (never a
    /// queue drain, retry or unrelated message); it takes effect through
    /// [`Self::confirm_harness_started`]. When that permission is pending
    /// on a blocked bridge and no stopped harness remains unretired, the
    /// epoch rotates so every socket that existed before the request is
    /// dead, and the run gets a startup window of its own: sockets accepted
    /// during it keep working after the confirmed start. When another launch
    /// is already pending, the windows overlap and none of their sockets can
    /// be attributed to one request, so they are marked ambiguous.
    pub fn register_harness(
        &self,
        tag: &str,
        generation_id: u64,
        token: CancellationToken,
        allow_arm: bool,
    ) {
        let mut state = self.stop_state();
        if state
            .harnesses
            .get(tag)
            .is_some_and(|entry| entry.generation_id >= generation_id)
        {
            return;
        }
        // A replaced run's unconfirmed launch ends here; its startup window
        // is never lent to the run that replaces it.
        if let Some(replaced) = state.harnesses.remove(tag) {
            if replaced.launch.is_some() {
                state.retire_launch_window();
            }
        }
        let mut launch = None;
        if allow_arm
            && state.bridge_blocked
            && !state.harnesses.values().any(|entry| entry.user_stopped)
        {
            state.bridge_epoch = state.bridge_epoch.wrapping_add(1);
            let epoch = state.bridge_epoch;
            let overlapped = state.harnesses.values().any(|entry| entry.launch.is_some());
            if overlapped {
                for entry in state.harnesses.values_mut() {
                    if entry.launch.is_some() {
                        entry.launch = Some(LaunchWindow {
                            epoch,
                            overlapped: true,
                        });
                    }
                }
            }
            launch = Some(LaunchWindow { epoch, overlapped });
        }
        state.harnesses.insert(
            tag.to_owned(),
            HarnessEntry {
                generation_id,
                token,
                user_stopped: false,
                launch_pending: allow_arm,
                launch,
            },
        );
    }

    /// The CLI process of harness run `tag`/`generation_id` was confirmed
    /// started: the only thing that may reopen a stopped bridge for a run.
    ///
    /// Everything is validated together under the Stop lock: the run is the
    /// registered one for this message/section id and generation, it was
    /// explicitly requested (`launch_pending`, consumed here so a duplicate
    /// or retried start signal cannot re-authorize), it is neither stopped
    /// nor cancelled, and no stopped harness run is still unretired. A
    /// stale, cancelled, superseded or late signal changes nothing. Returns
    /// whether the bridge was reopened.
    pub fn confirm_harness_started(&self, tag: &str, generation_id: u64) -> bool {
        let mut state = self.stop_state();
        let (eligible, window) = match state.harnesses.get_mut(tag) {
            Some(entry) if entry.generation_id == generation_id && entry.launch_pending => {
                entry.launch_pending = false;
                let eligible = !entry.user_stopped && !entry.token.is_cancelled();
                (eligible, entry.launch.take())
            }
            _ => return false,
        };
        if !eligible
            || !state.bridge_blocked
            || state.harnesses.values().any(|entry| entry.user_stopped)
        {
            // Refused: this launch's startup window ends without opening.
            if window.is_some() {
                state.retire_launch_window();
            }
            return false;
        }
        state.bridge_blocked = false;
        // Only this request's own, unambiguous startup window survives: its
        // sockets keep their lease. Anything else (no window, an overlapping
        // start, an epoch rotated since) rotates now, so nothing accepted
        // before the confirmation can act and only fresh connections do.
        let own_window = match window {
            Some(own) => !own.overlapped && own.epoch == state.bridge_epoch,
            None => false,
        };
        if !own_window {
            state.bridge_epoch = state.bridge_epoch.wrapping_add(1);
        }
        for entry in state.harnesses.values_mut() {
            entry.launch = None;
        }
        true
    }

    /// Retire a finished or replaced CLI harness run, returning whether the
    /// user stopped it via Pilot Stop.
    ///
    /// When the last live harness finishes, any bridge engagement it held is
    /// cleared and the bridge epoch rotates so idle or leftover sockets from
    /// that run cannot act after finalization.
    pub fn release_harness(&self, tag: &str, generation_id: u64) -> bool {
        let mut state = self.stop_state();
        let (stopped, had_window) = match state.harnesses.get(tag) {
            Some(entry) if entry.generation_id == generation_id => {
                let stopped = entry.user_stopped;
                let had_window = entry.launch.is_some();
                state.harnesses.remove(tag);
                (stopped, had_window)
            }
            _ => return false,
        };
        if !state
            .harnesses
            .values()
            .any(|entry| !entry.user_stopped && !entry.token.is_cancelled())
            && state.bridge_engaged
        {
            state.bridge_engaged = false;
            state.bridge_epoch = state.bridge_epoch.wrapping_add(1);
        }
        // A launch that ended without ever starting (spawn or command
        // failure, cancellation, replacement): while the bridge stays blocked
        // every socket accepted during its window dies and any other pending
        // launch starts a clean window. A bridge another request already
        // opened is left alone, so a late finalizer never invalidates a
        // newer working connection.
        if had_window {
            state.retire_launch_window();
        }
        stopped
    }

    /// Forget a finished request. Returns whether the user stopped it, so the
    /// finalizer can skip the automatic return to Mesa. Only the matching
    /// generation releases its entry: a replaced generation's late cleanup
    /// never clears its replacement.
    pub fn release_owner(&self, tag: &str, generation_id: u64) -> bool {
        let mut state = self.stop_state();
        match state.owners.get(tag) {
            Some(entry) if entry.generation_id == generation_id => {
                let stopped = entry.user_stopped;
                state.owners.remove(tag);
                stopped
            }
            _ => false,
        }
    }

    /// The user pressed Pilot Stop (foreground, notification or overlay).
    ///
    /// Global Pilot Stop carries no per-chat owner id, so when multiple chats
    /// have used Pilot, it stops device activity conservatively across every
    /// Pilot-using request and engaged CLI harness while leaving unrelated
    /// plain-text generations untouched. Latches the CLI bridge when it was
    /// in use, cancels ownerless live calls, bumps [`Self::stop_epoch`] under
    /// the Stop lock, and forgets the left-Mesa records of what was stopped.
    /// Safe to repeat. Returns whether anything was running or armed.
    pub fn user_stop(&self) -> bool {
        let mut stopped = false;
        let mut owner_tags: Vec<String> = Vec::new();
        let bridge_latched;
        {
            let mut state = self.stop_state();
            for (tag, entry) in &mut state.owners {
                entry.user_stopped = true;
                entry.token.cancel();
                owner_tags.push(tag.clone());
                stopped = true;
            }
            // A Stop after the request but before its process started revokes
            // the launch permission: the run may still start, but it can no
            // longer reopen the bridge.
            state.revoke_pending_launches();
            let live_bridge = state
                .live
                .values()
                .any(|call| call.kind == CallKind::Bridge && !call.token.is_cancelled());
            bridge_latched = state.bridge_engaged || live_bridge;
            if bridge_latched {
                state.bridge_blocked = true;
                state.bridge_epoch = state.bridge_epoch.wrapping_add(1);
                state.bridge_engaged = false;
                for entry in state.harnesses.values_mut() {
                    entry.user_stopped = true;
                    entry.token.cancel();
                }
                stopped = true;
            }
            for call in state.live.values() {
                if call.kind != CallKind::Request && !call.token.is_cancelled() {
                    call.token.cancel();
                    stopped = true;
                }
            }
            if stopped {
                self.stop_epoch.fetch_add(1, Ordering::SeqCst);
            }
        }
        let mut left = self
            .left_mesa
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        left.tagged.retain(|tag| !owner_tags.contains(tag));
        if bridge_latched {
            left.untagged = false;
        }
        stopped
    }

    /// Record a left-Mesa dispatch for `call`, unless Stop already reached it.
    ///
    /// Checked and written under the Stop lock, so a Stop can never be
    /// followed by a record it did not clear.
    pub fn mark_left_mesa_for_call(&self, call: &PilotCall, tag: Option<&str>) {
        let _state = self.stop_state();
        if call.is_cancelled() || call.stop_epoch != self.stop_epoch() {
            return;
        }
        self.mark_left_mesa_for(tag);
    }

    /// Publish a live-progress update for `call`, unless Stop already reached
    /// it or a newer Stop epoch superseded it.
    ///
    /// Acquires `status_gate` (never `self.stop`) so status delivery and
    /// `pilot_clear` are strictly ordered without holding the Stop mutex
    /// across host callbacks.
    pub fn emit_call_status(&self, call: &PilotCall, update: super::PilotStatusUpdate) {
        #[cfg(test)]
        self.run_pre_status_hook();
        let _gate = self
            .status_gate
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if call.is_cancelled() || call.stop_epoch != self.stop_epoch() {
            return;
        }
        self.emit_status_locked(update);
    }

    /// Counter bumped by every user Stop; overlay guards compare it.
    pub(crate) fn stop_epoch(&self) -> u64 {
        self.stop_epoch.load(Ordering::SeqCst)
    }

    /// Cancel every live call for low-level recovery (the manual Back to Mesa
    /// button and explicit global callers). Does not stop any request and does
    /// not latch anything (see the module docs).
    ///
    /// Returns whether anything was actually running.
    pub fn stop_active(&self) -> bool {
        let state = self.stop_state();
        let mut cancelled = false;
        for call in state.live.values() {
            call.token.cancel();
            cancelled = true;
        }
        cancelled
    }

    /// Record `token`'s call as the holder of the shell slot `slot` for as
    /// long as the returned guard lives (warm-up and command included).
    pub(super) fn hold_shell<'a>(
        &'a self,
        slot: tokio::sync::MutexGuard<'a, ()>,
        token: &CancellationToken,
    ) -> ShellGuard<'a> {
        let mut state = self.stop_state();
        state.next_hold = state.next_hold.wrapping_add(1);
        let serial = state.next_hold;
        state.shell_holder = Some(ShellHolder {
            serial,
            token: token.clone(),
        });
        ShellGuard {
            service: self,
            serial,
            _slot: slot,
        }
    }

    /// Register a call as queued for the shell slot until the guard drops.
    pub(super) fn wait_for_shell(&self, token: &CancellationToken) -> ShellWait<'_> {
        let mut state = self.stop_state();
        state.next_wait = state.next_wait.wrapping_add(1);
        let id = state.next_wait;
        state.shell_waiters.insert(id, token.clone());
        ShellWait { service: self, id }
    }

    /// Serial of the current shell holder, if any. Sampled when a recovery
    /// wait begins and compared again when it expires.
    pub(super) fn shell_holder_serial(&self) -> Option<u64> {
        self.stop_state()
            .shell_holder
            .as_ref()
            .map(|holder| holder.serial)
    }

    /// Low-level recovery on behalf of a waiting agent `return_to_mesa`.
    ///
    /// `observed` is the holder serial seen when the wait began. Only that
    /// same holder, still holding the slot, is stuck: it is cancelled, so its
    /// runner kills and respawns the shell and frees the slot, together with
    /// the calls still queued behind it (stale input that would otherwise run
    /// against whatever screen is in front once the slot frees). A late
    /// attempt whose holder already changed cancels nothing, so it can never
    /// hit the call that took over, and no other live call is touched: the
    /// waiting agent and unrelated work (a CI watch that never held the
    /// shell) keep their own cancellation state. The check and the
    /// cancellation happen under one lock, which is never held across an
    /// await. Returns whether a holder was cancelled.
    pub(super) fn recover_shell_holder(&self, observed: Option<u64>) -> bool {
        let state = self.stop_state();
        let Some(holder) = state.shell_holder.as_ref() else {
            return false;
        };
        if observed != Some(holder.serial) {
            return false;
        }
        holder.token.cancel();
        for queued in state.shell_waiters.values() {
            queued.cancel();
        }
        true
    }

    /// Whether at least one tool call is running right now (internal live-call
    /// count). For UI Stop availability across model pauses, see
    /// [`Self::is_stoppable`].
    pub fn is_active(&self) -> bool {
        !self.stop_state().live.is_empty()
    }

    /// Whether a stoppable Pilot run or call is currently live.
    ///
    /// True from the first Pilot action across model pauses until user Stop,
    /// generation cancellation/replacement, or finalization. Idle sockets,
    /// stale bridge leases, and plain chats never make this true.
    pub fn is_stoppable(&self) -> bool {
        let state = self.stop_state();
        let live_call = state.live.values().any(|call| !call.token.is_cancelled());
        let active_owner = state
            .owners
            .values()
            .any(|entry| !entry.user_stopped && !entry.token.is_cancelled());
        let active_bridge = state.bridge_engaged
            && (state.harnesses.is_empty()
                || state
                    .harnesses
                    .values()
                    .any(|entry| !entry.user_stopped && !entry.token.is_cancelled()));
        live_call || active_owner || active_bridge
    }

    /// Number of registered live calls (tests wait on it, never on sleeps).
    #[cfg(test)]
    pub(super) fn live_call_count(&self) -> usize {
        self.stop_state().live.len()
    }

    /// Number of calls queued for the shell slot (tests wait on it).
    #[cfg(test)]
    pub(super) fn shell_waiter_count(&self) -> usize {
        self.stop_state().shell_waiters.len()
    }
}
