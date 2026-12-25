//! Starting apps, links and settings pages.

use std::time::Duration;

use mesa_core::assistant::intents;
use tokio::time::Instant;

use super::PilotPlannerDevice;
use crate::assistant::planner::ExecOutcome;
use crate::pilot::apps;

/// How long the list of installed apps stays good.
const PACKAGES_FRESH: Duration = Duration::from_secs(60);
const SETTINGS: &str = "com.android.settings";
/// Longest wait for an app to come to the front. A cold start can take seconds.
const OPEN_TIMEOUT: Duration = Duration::from_secs(8);
/// After this long without a change, something covers the app.
const COVERED: Duration = Duration::from_secs(3);
/// How long something else may be in front before it counts as part of the start, such
/// as a question for permission.
const DETOUR: Duration = Duration::from_millis(1200);

impl PilotPlannerDevice {
    pub(super) async fn open(&self, target: &str) -> ExecOutcome {
        match self.try_open(target.trim()).await {
            Ok(()) => ExecOutcome::Executed,
            Err(err) => ExecOutcome::Failed(err),
        }
    }

    async fn try_open(&self, target: &str) -> Result<(), String> {
        if target.is_empty() {
            return Err("open: empty target".to_owned());
        }
        if let Some(intent) = intents::resolve_open_intent(target) {
            return self.open_intent(intent).await;
        }
        if apps::looks_like_url(target) {
            return self
                .start_and_wait("android.intent.action.VIEW", Some(target))
                .await;
        }
        // Android knows the names under the icons, so its answer comes first.
        let named = self.resolve_app_on_host(target).await;
        let direct = self
            .pilot
            .hands_on(self.display())
            .filter(|hands| !hands.has_shizuku());
        let package = match named {
            Some(package) => package,
            None if intents::settings_page(target).is_some() => {
                let page = intents::settings_page(target).unwrap_or_default();
                let intent = intents::resolve_open_intent(page).ok_or("no such page")?;
                return self.open_intent(intent).await;
            }
            None if apps::looks_like_site(target) => {
                let address = format!("https://{target}");
                return self
                    .start_and_wait("android.intent.action.VIEW", Some(&address))
                    .await;
            }
            None => {
                let found = if direct.is_some() {
                    apps::known_app_package(target)
                        .or_else(|| apps::looks_like_package(target).then_some(target))
                        .map(str::to_owned)
                        .ok_or_else(|| format!("App '{target}' is not installed."))
                } else {
                    apps::resolve_open_target(target, &self.installed_packages().await)
                };
                match found {
                    Ok(package) => package,
                    Err(missing) => return Err(self.advice(target).await.unwrap_or(missing)),
                }
            }
        };
        if package == SETTINGS && !target.contains('.') {
            return self.start_and_wait("android.settings.SETTINGS", None).await;
        }
        let before = match self.display() {
            None => self.front().await,
            Some(_) => String::new(),
        };
        if before == package {
            return Ok(());
        }
        let opened = match &direct {
            Some(hands) => hands.open_app(&package).await,
            None => None,
        };
        match (opened, self.display()) {
            (Some(opened), _) => opened.map_err(|err| err.to_string())?,
            (None, Some(display)) => {
                let command = apps::launch_app_on_display_command(&package, display)?;
                return self.run_checked(&command).await;
            }
            (None, None) => {
                let mut command = apps::launch_app_command(&package, None, None)?;
                if self.reads_quickly() {
                    // `-W` holds the shell until the app has drawn. Watching is faster.
                    command = command.replace("am start -W", "am start");
                }
                self.run_checked(&command).await?;
                if !before.is_empty() && !before.contains("launcher") {
                    // A page of another app, such as a link in the browser, may lie on top
                    // of the app that is meant, and comes back with it. Take that away.
                    if self.wait_for_app(&package, &before, COVERED).await.is_ok() {
                        return Ok(());
                    }
                    let command = command.replace("am start", "am start --activity-clear-top");
                    self.run_checked(&command).await?;
                }
            }
        }
        self.wait_for_app(&package, &before, OPEN_TIMEOUT).await
    }

    async fn open_intent(
        &self,
        intent: Result<intents::ResolvedIntent, String>,
    ) -> Result<(), String> {
        let intent = intent?;
        self.start_and_wait(&intent.action, intent.data.as_deref())
            .await
    }

    pub(super) async fn intent(&self, action: &str, data: Option<&str>) -> ExecOutcome {
        let started = match intents::validate_intent(action, data) {
            Ok(intent) => self.start(&intent.action, intent.data.as_deref()).await,
            Err(err) => Err(err),
        };
        match started {
            Ok(()) => ExecOutcome::Executed,
            Err(err) => ExecOutcome::Failed(err),
        }
    }

    /// Start an intent that has already been checked.
    pub(super) async fn start(&self, action: &str, data: Option<&str>) -> Result<(), String> {
        if let Some(hands) = self.pilot.hands_on(self.display()) {
            if let Some(started) = hands.start(action, data).await {
                return started.map_err(|err| err.to_string());
            }
        }
        self.run_checked(&apps::intent_command_on_display(
            action,
            data,
            self.display(),
        ))
        .await
    }

    /// Start an intent, and wait until its app has taken over from Mesa or the home
    /// screen. Which app that will be is not known.
    async fn start_and_wait(&self, action: &str, data: Option<&str>) -> Result<(), String> {
        let before = match self.display() {
            None => self.front().await,
            Some(_) => String::new(),
        };
        self.start(action, data).await?;
        if before.starts_with("com.thamir.mesa") || before.contains("launcher") {
            let deadline = Instant::now() + OPEN_TIMEOUT;
            while Instant::now() < deadline && self.pause(Duration::from_millis(60)).await {
                let front = self.front().await;
                if !front.is_empty() && front != before {
                    break;
                }
            }
        }
        Ok(())
    }

    /// The package in front.
    async fn front(&self) -> String {
        let activity = self.read_activity().await;
        activity.split('/').next().unwrap_or_default().to_owned()
    }

    async fn wait_for_app(
        &self,
        package: &str,
        before: &str,
        limit: Duration,
    ) -> Result<(), String> {
        let mut before = before.to_owned();
        let deadline = Instant::now() + limit;
        // Reading through the shell is slow, and must not slow the start down.
        let gap = if self.reads_quickly() { 60 } else { 250 };
        let mut detour: Option<Instant> = None;
        loop {
            let front = self.front().await;
            if front == package {
                return Ok(());
            }
            if before.is_empty() {
                before.clone_from(&front);
            }
            // An app that crashes leaves the home screen behind.
            if front.is_empty() || front == before || front.contains("launcher") {
                detour = None;
            } else if detour.get_or_insert_with(Instant::now).elapsed() >= DETOUR {
                return Ok(());
            }
            if Instant::now() >= deadline || !self.pause(Duration::from_millis(gap)).await {
                return Err(format!("{package} was started, but it did not appear"));
            }
        }
    }

    /// Every app that can be opened, remembered for a minute.
    async fn installed_packages(&self) -> Vec<String> {
        let mut known = self.packages.lock().await;
        if let Some((at, packages)) = known.as_ref() {
            if at.elapsed() < PACKAGES_FRESH {
                return packages.clone();
            }
        }
        let listing = self
            .shell(apps::LIST_APPS_COMMAND)
            .await
            .unwrap_or_default();
        let packages = apps::parse_apps(&listing);
        if !packages.is_empty() {
            *known = Some((Instant::now(), packages.clone()));
        }
        packages
    }

    /// "facebook marketplace" is no app, but a place in one. Say so to the model.
    async fn advice(&self, target: &str) -> Option<String> {
        for (app, rest) in apps::app_and_rest(target) {
            if self.resolve_app_on_host(&app).await.is_some() {
                return Some(format!(
                    "There is no app '{target}'. Open '{app}' and look for '{rest}' there."
                ));
            }
        }
        None
    }

    /// Ask Android which app carries this name. The name is never put into a shell
    /// command.
    async fn resolve_app_on_host(&self, target: &str) -> Option<String> {
        let (id, answer) = apps::register_label_lookup_correlated();
        self.pilot
            .emit_host_request(apps::RESOLVE_APP_HOST_REQUEST, &format!("{id}\t{target}"));
        let package = tokio::select! {
            biased;
            () = self.cancel.cancelled() => None,
            answer = tokio::time::timeout(apps::LABEL_LOOKUP_TIMEOUT, answer) => {
                answer.ok().and_then(Result::ok)
            }
        };
        apps::forget_label_lookup(&id);
        package.filter(|package| apps::looks_like_package(package))
    }
}

/// Whether a launcher command failed. `am start` and `monkey` print their errors and
/// still exit with success, so the words decide.
///
/// Bringing a running app to the front also prints "Activity not started". That is a
/// success.
pub(super) fn launch_output_failed(output: &str) -> bool {
    let lower = output.to_ascii_lowercase();
    let failed = [
        "error:",
        "error type",
        "no activities found",
        "exception",
        "unable to resolve intent",
        "does not exist",
    ];
    if failed.iter().any(|marker| lower.contains(marker)) {
        return true;
    }
    let already_running = lower.contains("current task has been brought to the front")
        || lower.contains("intent has been delivered to currently running top-most instance");
    lower.contains("activity not started") && !already_running
}
