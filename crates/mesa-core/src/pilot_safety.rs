//! Protected-package blocklist for destructive `mesa-pilot` operations.
//!
//! Pure and synchronous: the comparison is trim + ASCII-lowercase against a
//! fixed list, with no dependency on the running app id. Uninstalling Mesa
//! itself, the Shizuku/Shevery manager, or Android system packages would
//! brick the pilot (or the device's ability to recover it), so these
//! packages are refused unconditionally — no tool argument can override.

/// Why `pkg` is protected, or `None` when it is not.
///
/// Comparison is after trimming and lowercasing. Protected:
/// `com.thamir.mesa` and anything under `com.thamir.mesa.` (covers the dev
/// flavor), `moe.shizuku.privileged.api`, any package containing `shizuku`
/// or `shevery`, `android`, and anything under `com.android.`.
pub fn protected_reason(pkg: &str) -> Option<&'static str> {
    let normalized = pkg.trim().to_ascii_lowercase();
    if normalized == "com.thamir.mesa" || normalized.starts_with("com.thamir.mesa.") {
        Some("Mesa package")
    } else if normalized == "moe.shizuku.privileged.api" {
        Some("Shizuku package")
    } else if normalized.contains("shizuku") || normalized.contains("shevery") {
        Some("Shizuku/Shevery manager package")
    } else if normalized == "android" || normalized.starts_with("com.android.") {
        Some("Android system package")
    } else {
        None
    }
}

/// Whether `pkg` must never be uninstalled through `mesa-pilot`.
pub fn is_protected_package(pkg: &str) -> bool {
    protected_reason(pkg).is_some()
}

#[cfg(test)]
mod tests {
    use super::{is_protected_package, protected_reason};

    #[test]
    fn protected_packages_are_rejected() {
        for pkg in [
            "com.thamir.mesa",
            "com.thamir.mesa.dev",
            "com.thamir.mesa.debug.alpha",
            "moe.shizuku.privileged.api",
            "xyz.shevery.manager",
            "com.android.settings",
            "com.android.systemui",
            "android",
        ] {
            assert!(is_protected_package(pkg), "{pkg} must be protected");
            assert!(protected_reason(pkg).is_some(), "{pkg} needs a reason");
        }
    }

    #[test]
    fn blocklist_is_case_insensitive_and_trims() {
        assert!(is_protected_package("  COM.THAmir.Mesa.Dev  "));
        assert!(is_protected_package("MOE.SHIZUKU.PRIVILEGED.API"));
        assert!(is_protected_package("\tXyz.SheVery.Manager\n"));
        assert!(is_protected_package("Com.Android.Settings"));
        assert!(is_protected_package(" ANDROID "));
        assert_eq!(
            protected_reason("com.thamir.mesa.dev"),
            Some("Mesa package")
        );
        assert_eq!(
            protected_reason("com.android.settings"),
            Some("Android system package")
        );
    }

    #[test]
    fn ordinary_packages_are_allowed() {
        for pkg in [
            "com.bim.kmlgenerator",
            "com.example.app",
            "org.mozilla.firefox",
            // Shares a prefix string but not the `com.thamir.mesa.` segment.
            "com.thamir.mesafoo",
            "com.thamir.mes",
            "",
            "   ",
        ] {
            assert!(!is_protected_package(pkg), "{pkg} must not be protected");
            assert_eq!(protected_reason(pkg), None, "{pkg}");
        }
    }
}
