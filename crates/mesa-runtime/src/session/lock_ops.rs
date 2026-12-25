//! Which apps are locked for Mesa.
//!
//! Banks, payment and password apps are, until the user says otherwise. The phone tells
//! which apps it has, each time that one comes or goes.

use std::collections::BTreeMap;

use mesa_core::assistant::locked;
use mesa_proto::{DaemonBody, PhoneApp};

impl super::Session {
    /// `apps` has one app in each line, its package and its name with a tab between them.
    pub(super) async fn on_phone_apps(&mut self, apps: &str) {
        let apps = apps.lines().filter_map(|line| line.split_once('\t'));
        self.assistant.phone_apps = apps
            .map(|(package, name)| (package.to_owned(), name.trim().to_owned()))
            .collect();
        self.apply_locks().await;
        self.emit_phone_apps().await;
    }

    pub(super) async fn lock_app(&mut self, package: String, is_locked: bool) {
        let prev = self.assistant.settings.clone();
        let settings = &mut self.assistant.settings;
        settings.locked_apps.retain(|app| *app != package);
        settings.unlocked_apps.retain(|app| *app != package);
        let name = self.assistant.phone_apps.get(&package);
        let is_usual = name.is_some_and(|name| locked::kind(&package, name).is_some());
        // Only what differs from the usual is worth remembering.
        match (is_locked, is_usual) {
            (true, false) => settings.locked_apps.push(package),
            (false, true) => settings.unlocked_apps.push(package),
            _ => {}
        }
        self.keep_assistant_settings(prev).await;
        self.apply_locks().await;
        self.emit_phone_apps().await;
    }

    fn all_phone_apps(&self) -> Vec<PhoneApp> {
        let settings = &self.assistant.settings;
        let apps = self.assistant.phone_apps.iter().map(|(package, name)| {
            let kind = locked::kind(package, name).unwrap_or_default();
            PhoneApp {
                package: package.clone(),
                name: name.clone(),
                kind: kind.to_owned(),
                locked: settings.locked_apps.contains(package)
                    || !kind.is_empty() && !settings.unlocked_apps.contains(package),
            }
        });
        let mut apps: Vec<PhoneApp> = apps.collect();
        apps.sort_by_key(|app| app.name.to_lowercase());
        apps
    }

    /// Everything that looks at the phone or touches it keeps to this.
    async fn apply_locks(&self) {
        let locked = self.all_phone_apps().into_iter().filter(|app| app.locked);
        let locked: BTreeMap<_, _> = locked.map(|app| (app.package, app.name)).collect();
        self.shared.pilot().lock_apps(locked).await;
    }

    pub(super) async fn emit_phone_apps(&self) {
        self.emit(DaemonBody::PhoneApps(self.all_phone_apps()))
            .await;
    }
}
