//! Apps in which Mesa neither looks nor touches anything, whoever asks for it.
//!
//! The driver and the accessibility service refuse it themselves, in the same moment in which
//! they would do it. Only where a shell command has to do instead, Mesa asks for the app in
//! front before.

use std::collections::BTreeMap;
use std::sync::{Mutex, MutexGuard, PoisonError};

use super::hands::HandsError;
use super::{PilotCall, PilotService};

/// What a helper answers for a locked app, before its package.
const REFUSAL: &str = "locked ";

/// The apps that can be seen, also behind a dialog, and the one in front.
const SEEN_COMMAND: &str = "am stack list | grep visible=true; \
    dumpsys activity activities | grep -E \"mResumedActivity|topResumedActivity\"";

/// Keys that only leave the app, or have nothing to do with it.
const LEAVING: [&str; 14] = [
    "home",
    "back",
    "recents",
    "app_switch",
    "volume_up",
    "volume_down",
    "mute",
    "volume_mute",
    "power",
    "lock",
    "sleep",
    "wakeup",
    "play",
    "pause",
];

/// Whether a key may be pressed in a locked app.
pub fn is_leaving(key: &str) -> bool {
    let key = key.trim().to_lowercase();
    LEAVING.contains(&key.trim_start_matches("keycode_"))
}

/// The locked apps: package and name.
#[derive(Default)]
pub struct Locks(Mutex<BTreeMap<String, String>>);

impl Locks {
    fn all(&self) -> MutexGuard<'_, BTreeMap<String, String>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn is_empty(&self) -> bool {
        self.all().is_empty()
    }

    /// The error for what a helper refused.
    pub(super) fn refused(&self, reason: &str) -> HandsError {
        match reason.strip_prefix(REFUSAL) {
            Some(package) => HandsError::Locked(self.name(package)),
            None => HandsError::Refused(reason.to_owned()),
        }
    }

    fn name(&self, package: &str) -> String {
        let name = self.all().get(package).cloned();
        name.unwrap_or_else(|| package.to_owned())
    }

    /// One of them in the list of running activities.
    fn first_in(&self, activities: &str) -> Option<String> {
        let all = self.all();
        let mut running = activities
            .split_whitespace()
            .filter_map(|word| word.split_once('/'))
            .map(|(package, _)| package.rsplit(['{', '=']).next().unwrap_or(package));
        running.find_map(|package| all.get(package).cloned())
    }
}

impl PilotService {
    /// From now on these are locked: package and name.
    pub async fn lock_apps(&self, apps: BTreeMap<String, String>) {
        if *self.locks.all() == apps {
            return;
        }
        let packages: Vec<&str> = apps.keys().map(String::as_str).collect();
        let packages = packages.join(",");
        *self.locks.all() = apps;
        // The accessibility service lives in the app itself.
        self.emit_host_request("locked_apps", &packages);
        self.driver().lock_apps(packages).await;
    }

    /// The name of a locked app that can be seen now.
    pub async fn locked_in_front(
        &self,
        call: &PilotCall,
        display: Option<u32>,
    ) -> Result<Option<String>, String> {
        if self.locks.is_empty() {
            return Ok(None);
        }
        if let Some(hands) = self.hands_on(display) {
            let front = hands.locked_in_front(display).await;
            return front.map_err(|err| err.to_string());
        }
        let output = self.run(call, SEEN_COMMAND).await?;
        Ok(self.locks.first_in(&output.stdout_text()))
    }

    /// Whether a picture of the phone's screen from somewhere else may be used. Without hands
    /// nobody can tell which app is in front.
    pub async fn may_be_seen(&self) -> bool {
        match self.hands() {
            Some(hands) if !self.locks.is_empty() => {
                matches!(hands.locked_in_front(None).await, Ok(None))
            }
            _ => true,
        }
    }

    /// Ask this before a shell command that looks at the screen or touches it.
    pub async fn refuse_locked(
        &self,
        call: &PilotCall,
        display: Option<u32>,
    ) -> Result<(), String> {
        match self.locked_in_front(call, display).await? {
            Some(name) => Err(HandsError::Locked(name).to_string()),
            None => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn locks() -> Locks {
        let locks = Locks::default();
        let fib = ("com.example.fib".to_owned(), "FIB".to_owned());
        locks.all().extend([fib]);
        locks
    }

    #[test]
    fn a_refusal_names_the_app_as_the_user_knows_it() {
        let refused = locks().refused("locked com.example.fib");
        assert_eq!(refused, HandsError::Locked("FIB".to_owned()));
        assert!(!refused.may_retry(), "the shell must not do it instead");
        assert_eq!(
            refused.to_string(),
            "FIB is locked. Mesa does not look, tap or type in it."
        );
        let other = locks().refused("no text box took the text");
        assert!(other.may_retry());
    }

    #[test]
    fn a_locked_app_is_found_among_the_running_ones() {
        let line = "mResumedActivity: ActivityRecord{1 u0 com.example.fib/.Main t1}";
        assert_eq!(locks().first_in(line).as_deref(), Some("FIB"));
        let line = "mResumedActivity: ActivityRecord{1 u0 com.example.fibre/.Main t1}";
        assert_eq!(locks().first_in(line), None);
        // Android asks for a permission, and the app can be seen behind the question.
        let line = "  taskId=24: com.example.fib/com.example.fib.Main bounds=[0,0][1080,2400] \
                    userId=0 visible=true \
                    topActivity=ComponentInfo{com.android.permissioncontroller/.GrantPermissions}";
        assert_eq!(locks().first_in(line).as_deref(), Some("FIB"));
        let line = "topActivity=ComponentInfo{com.example.fib/com.example.fib.Main}";
        assert_eq!(locks().first_in(line).as_deref(), Some("FIB"));
    }

    #[test]
    fn a_locked_app_can_be_left() {
        for key in ["home", "KEYCODE_BACK", "Recents"] {
            assert!(is_leaving(key), "{key}");
        }
        assert!(!is_leaving("enter"));
    }
}
