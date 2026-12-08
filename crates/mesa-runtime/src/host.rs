//! Host lifecycle state collected from Kotlin for the Spike 2 verification HUD.

/// Host flags owned by the Android shell and mirrored into the daemon.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct HostStatus {
    /// Whether the WebView activity is currently in the foreground.
    pub ui_foreground: bool,
    /// Whether `PowerManager.isIgnoringBatteryOptimizations` is true.
    pub battery_exempt: bool,
    /// Whether the special-use foreground service is running.
    pub fgs_active: bool,
}

/// Last OS-reported historical process exit reason seen on cold start.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OsExitReason {
    /// `ApplicationExitInfo.getReason()` value.
    pub reason: i32,
    /// `ApplicationExitInfo.getStatus()` value.
    pub status: i32,
    /// Wall-clock timestamp in milliseconds when the exit was observed.
    pub at_ms: u64,
    /// Human-readable summary shown in the verification HUD.
    pub description: String,
}
