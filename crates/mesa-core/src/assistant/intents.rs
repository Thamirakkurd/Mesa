//! Pure synchronous Android Intent, deep-link, and Settings shortcut router.
//!
//! Zero async runtimes, zero shell execution, zero secrets: validates allowlisted
//! intent actions and URI schemes so the planner and device adapter can open
//! Settings panels, URLs, and deep links in a single step instead of tapping
//! through multi-screen menus.

/// A validated Android intent ready for execution through `am start`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedIntent {
    /// Fully qualified Android action (e.g. `android.settings.WIFI_SETTINGS`).
    pub action: String,
    /// Optional validated data URI (e.g. `https://...`, `tel:...`, `geo:...`).
    pub data: Option<String>,
    /// Whether this intent contacts an external person / places a call and
    /// therefore requires Mesa's explicit confirmation card.
    pub requires_confirm: bool,
}

/// Curated Settings panel shortcuts (`settings:<panel>` -> Android action).
const SETTINGS_SHORTCUTS: &[(&str, &str)] = &[
    ("settings:wifi", "android.settings.WIFI_SETTINGS"),
    ("settings:bluetooth", "android.settings.BLUETOOTH_SETTINGS"),
    ("settings:display", "android.settings.DISPLAY_SETTINGS"),
    ("settings:sound", "android.settings.SOUND_SETTINGS"),
    (
        "settings:battery",
        "android.settings.BATTERY_SAVER_SETTINGS",
    ),
    ("settings:apps", "android.settings.APPLICATION_SETTINGS"),
    (
        "settings:location",
        "android.settings.LOCATION_SOURCE_SETTINGS",
    ),
    (
        "settings:notifications",
        "android.settings.ALL_APPS_NOTIFICATION_SETTINGS",
    ),
    (
        "settings:developer",
        "android.settings.APPLICATION_DEVELOPMENT_SETTINGS",
    ),
    (
        "settings:storage",
        "android.settings.INTERNAL_STORAGE_SETTINGS",
    ),
    (
        "settings:accessibility",
        "android.settings.ACCESSIBILITY_SETTINGS",
    ),
    ("settings:language", "android.settings.LOCALE_SETTINGS"),
    ("settings:security", "android.settings.SECURITY_SETTINGS"),
    ("settings:network", "android.settings.WIRELESS_SETTINGS"),
    ("settings:date", "android.settings.DATE_SETTINGS"),
    ("settings:about", "android.settings.DEVICE_INFO_SETTINGS"),
    ("settings:alarms", "android.intent.action.SHOW_ALARMS"),
    ("settings:silence", "android.settings.ZEN_MODE_SETTINGS"),
];

/// What people call the things on those pages.
const SETTINGS_NAMES: &[(&str, &[&str])] = &[
    ("settings:wifi", &["wifi", "wlan", "internet"]),
    ("settings:bluetooth", &["bluetooth"]),
    (
        "settings:network",
        &[
            "airplanemode",
            "flightmode",
            "mobiledata",
            "network",
            "hotspot",
        ],
    ),
    (
        "settings:display",
        &[
            "display",
            "darkmode",
            "darktheme",
            "brightness",
            "fontsize",
            "textsize",
            "screentimeout",
        ],
    ),
    ("settings:sound", &["sound", "ringtone", "vibration"]),
    (
        "settings:battery",
        &["battery", "batterysaver", "powersaving"],
    ),
    ("settings:location", &["location", "gps"]),
    ("settings:notifications", &["notifications"]),
    ("settings:storage", &["storage", "freestorage"]),
    ("settings:silence", &["donotdisturb", "dnd"]),
    ("settings:accessibility", &["accessibility"]),
    ("settings:language", &["language"]),
    ("settings:security", &["security"]),
    ("settings:date", &["date", "dateandtime", "timezone"]),
    ("settings:developer", &["developeroptions"]),
    ("settings:about", &["aboutphone", "androidversion"]),
];

/// The settings page behind a name such as "airplane mode" or "Wi-Fi settings".
/// Only useful once no app has that name.
pub fn settings_page(name: &str) -> Option<&'static str> {
    let name: String = name
        .chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect();
    let name = name.strip_suffix("settings").unwrap_or(&name);
    SETTINGS_NAMES
        .iter()
        .find(|(_, names)| names.contains(&name))
        .map(|(page, _)| *page)
}

/// URI schemes safe to hand to `android.intent.action.VIEW` / `DIAL` / `SENDTO`.
///
/// Explicitly rejects `file://`, `content://`, `javascript:`, `intent://`, etc.
const SAFE_VIEW_SCHEMES: &[&str] = &[
    "https://",
    "http://",
    "geo:",
    "market://",
    "whatsapp://",
    "tg://",
    "youtube://",
    "spotify:",
];

/// Communication schemes that are valid but always require confirmation.
const CONFIRM_SCHEMES: &[(&str, &str)] = &[
    ("tel:", "android.intent.action.DIAL"),
    ("mailto:", "android.intent.action.SENDTO"),
    ("sms:", "android.intent.action.SENDTO"),
    ("smsto:", "android.intent.action.SENDTO"),
];

/// Allowlisted explicit intent actions for the `intent <action> [uri]` command.
const ALLOWED_EXPLICIT_ACTIONS: &[&str] = &[
    "android.intent.action.VIEW",
    "android.intent.action.DIAL",
    "android.intent.action.SENDTO",
    "android.intent.action.WEB_SEARCH",
    "android.intent.action.SHOW_ALARMS",
    "android.intent.action.SET_ALARM",
    "android.intent.action.SET_TIMER",
];

/// Reject control characters or whitespace inside URIs/actions.
fn clean_token(raw: &str) -> Option<&str> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.len() > 2048
        || trimmed.chars().any(|c| c.is_control() || c == '\0')
    {
        return None;
    }
    Some(trimmed)
}

/// Whether `uri` uses an allowlisted safe URI scheme (never `file://`,
/// `content://`, `javascript:`, or `intent://`).
pub fn is_safe_uri(uri: &str) -> bool {
    let Some(trimmed) = clean_token(uri) else {
        return false;
    };
    let lower = trimmed.to_ascii_lowercase();
    SAFE_VIEW_SCHEMES.iter().any(|s| lower.starts_with(s))
        || CONFIRM_SCHEMES.iter().any(|(s, _)| lower.starts_with(s))
}

/// Resolve an `open <target>` shortcut or deep-link URI into a [`ResolvedIntent`].
///
/// Returns `None` for ordinary app names/packages so `open` falls through to
/// normal launcher resolution. Returns `Some(Err(..))` when `target` uses a
/// blocked URI scheme (e.g. `file://`, `content://`, `javascript:`).
pub fn resolve_open_intent(target: &str) -> Option<Result<ResolvedIntent, String>> {
    let trimmed = clean_token(target)?;
    let lower = trimmed.to_ascii_lowercase();
    for (shortcut, action) in SETTINGS_SHORTCUTS {
        if lower == *shortcut {
            return Some(Ok(ResolvedIntent {
                action: (*action).to_owned(),
                data: None,
                requires_confirm: false,
            }));
        }
    }
    for (scheme, action) in CONFIRM_SCHEMES {
        if lower.starts_with(scheme) {
            return Some(Ok(ResolvedIntent {
                action: (*action).to_owned(),
                data: Some(trimmed.to_owned()),
                requires_confirm: true,
            }));
        }
    }
    if SAFE_VIEW_SCHEMES.iter().any(|s| lower.starts_with(s)) {
        return Some(Ok(ResolvedIntent {
            action: "android.intent.action.VIEW".to_owned(),
            data: Some(trimmed.to_owned()),
            requires_confirm: false,
        }));
    }
    if lower.contains("://")
        || lower.starts_with("javascript:")
        || lower.starts_with("data:")
        || lower.starts_with("file:")
        || lower.starts_with("content:")
    {
        return Some(Err(format!("blocked URI scheme in open target: {trimmed}")));
    }
    None
}

/// Validate an explicit `intent <action> [data]` command.
///
/// Accepts short names (`VIEW`, `DIAL`, `SENDTO`, `SHOW_ALARMS`, `settings:wifi`)
/// or full allowlisted `android.intent.action.*` / `android.settings.*` strings.
pub fn validate_intent(action: &str, data: Option<&str>) -> Result<ResolvedIntent, String> {
    let raw_action = clean_token(action).ok_or_else(|| "intent requires an action".to_owned())?;
    let lower = raw_action.to_ascii_lowercase();
    if let Some((_, settings_action)) = SETTINGS_SHORTCUTS.iter().find(|(k, _)| *k == lower) {
        return Ok(ResolvedIntent {
            action: (*settings_action).to_owned(),
            data: None,
            requires_confirm: false,
        });
    }
    let canonical = match raw_action.to_ascii_uppercase().as_str() {
        "VIEW" => "android.intent.action.VIEW".to_owned(),
        "DIAL" => "android.intent.action.DIAL".to_owned(),
        "SENDTO" => "android.intent.action.SENDTO".to_owned(),
        "WEB_SEARCH" => "android.intent.action.WEB_SEARCH".to_owned(),
        "SHOW_ALARMS" => "android.intent.action.SHOW_ALARMS".to_owned(),
        "SET_ALARM" => "android.intent.action.SET_ALARM".to_owned(),
        "SET_TIMER" => "android.intent.action.SET_TIMER".to_owned(),
        _ => raw_action.to_owned(),
    };
    let is_settings_action = canonical.starts_with("android.settings.")
        && canonical.len() <= 96
        && canonical
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '_');
    let allowed = is_settings_action || ALLOWED_EXPLICIT_ACTIONS.contains(&canonical.as_str());
    if !allowed {
        return Err(format!("unsupported intent action: {raw_action}"));
    }
    let validated_data = match data.map(str::trim).filter(|s| !s.is_empty()) {
        Some(uri) => {
            if !is_safe_uri(uri) {
                return Err(format!("blocked or invalid intent URI: {uri}"));
            }
            Some(uri.to_owned())
        }
        None => None,
    };
    let requires_confirm = matches!(
        canonical.as_str(),
        "android.intent.action.DIAL" | "android.intent.action.SENDTO"
    ) || validated_data.as_deref().is_some_and(|uri| {
        let l = uri.to_ascii_lowercase();
        CONFIRM_SCHEMES.iter().any(|(s, _)| l.starts_with(s))
    });
    Ok(ResolvedIntent {
        action: canonical,
        data: validated_data,
        requires_confirm,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_are_found_by_their_everyday_names() {
        assert_eq!(settings_page("airplane mode"), Some("settings:network"));
        assert_eq!(settings_page("Wi-Fi settings"), Some("settings:wifi"));
        assert_eq!(settings_page("About phone"), Some("settings:about"));
        assert_eq!(settings_page("settings"), None);
        assert_eq!(settings_page("spotify"), None);
        for (page, _) in SETTINGS_NAMES {
            assert!(matches!(resolve_open_intent(page), Some(Ok(_))), "{page}");
        }
    }

    #[test]
    fn resolves_settings_shortcuts_without_confirmation() {
        let wifi = resolve_open_intent("settings:wifi")
            .expect("shortcut")
            .expect("valid");
        assert_eq!(wifi.action, "android.settings.WIFI_SETTINGS");
        assert_eq!(wifi.data, None);
        assert!(!wifi.requires_confirm);

        let bt = validate_intent("settings:bluetooth", None).expect("valid");
        assert_eq!(bt.action, "android.settings.BLUETOOTH_SETTINGS");
        assert!(!bt.requires_confirm);
    }

    #[test]
    fn communication_uris_require_confirmation_and_unsafe_schemes_fail_closed() {
        let call = resolve_open_intent("tel:+9647501234567")
            .expect("uri")
            .expect("valid");
        assert_eq!(call.action, "android.intent.action.DIAL");
        assert!(call.requires_confirm);

        let web = resolve_open_intent("https://example.com")
            .expect("uri")
            .expect("valid");
        assert_eq!(web.action, "android.intent.action.VIEW");
        assert!(!web.requires_confirm);

        for blocked in [
            "file:///etc/passwd",
            "content://settings/secure",
            "javascript:alert(1)",
            "intent://evil#Intent;end",
        ] {
            assert!(
                resolve_open_intent(blocked).is_some_and(|r| r.is_err()),
                "must reject {blocked}"
            );
            assert!(!is_safe_uri(blocked), "is_safe_uri must reject {blocked}");
        }
    }

    #[test]
    fn explicit_intent_allowlist_blocks_arbitrary_system_actions() {
        assert!(validate_intent("VIEW", Some("https://mesa.app")).is_ok());
        assert!(validate_intent("android.settings.WIFI_SETTINGS", None).is_ok());
        assert!(validate_intent("android.intent.action.DELETE", None).is_err());
        assert!(validate_intent("android.intent.action.CALL", Some("tel:911")).is_err());
        assert!(validate_intent("VIEW", Some("file:///data/local/tmp/a")).is_err());
    }

    #[test]
    fn plain_app_names_return_none_for_normal_launcher_lookup() {
        assert_eq!(resolve_open_intent("YouTube"), None);
        assert_eq!(resolve_open_intent("com.android.settings"), None);
    }
}
