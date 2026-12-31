use super::{
    app_and_rest, best_package_match, bounded_log, crashes_of, dumpsys_package_command,
    force_stop_command, install_apk_stdin_command, install_apk_stdin_command_at,
    install_staged_command, install_staging_path, is_update_incompatible, known_app_package,
    launch_app_command, log_report, looks_like_package, looks_like_site, looks_like_url,
    parse_apps, parse_dumpsys_version, parse_incompatible_package, parse_installed_package,
    parse_packages, parse_pids, parse_resumed_activity, pidof_command, resolve_open_target,
    return_to_mesa_command, return_to_mesa_component, uninstall_command, valid_package,
    validate_apk_path, watch_logs_command, CURRENT_ACTIVITY_COMMAND, MAX_LOG_BYTES,
};
use crate::pilot::rish::RishOutput;
use crate::util::shell::shell_quote;

#[test]
fn install_requires_an_apk_file_and_streams_over_stdin() {
    assert_eq!(
        validate_apk_path("/workspace/app-release.apk"),
        Ok("/workspace/app-release.apk")
    );
    assert!(validate_apk_path("/tmp/app.zip").is_err());
    assert!(validate_apk_path("  ").is_err());
    assert!(validate_apk_path("/tmp/x.apk\nrm -rf /").is_err());
    // Exact stdin install command: bytes land on the shell-owned staging
    // path, never on an app-private path handed to `pm`.
    let staging = install_staging_path();
    assert_eq!(
        install_apk_stdin_command_at(&staging),
        format!(
            "umask 077; cat > {staging} && pm install -r -t {staging}; \
             rc=$?; rm -f {staging}; exit $rc"
        )
    );
    // Each install gets its own random staging path.
    let command = install_apk_stdin_command();
    let own = command
        .strip_prefix("umask 077; cat > ")
        .and_then(|rest| rest.split(' ').next())
        .expect("staging path");
    assert_ne!(own, staging);
    assert_eq!(command, install_apk_stdin_command_at(own));
    // The persistent runner's staged variant installs the already
    // uploaded file at the same staging path and always removes it.
    assert_eq!(
        install_staged_command(&staging),
        format!("pm install -r -t {staging}; rc=$?; rm -f {staging}; exit $rc")
    );
    assert_eq!(
        dumpsys_package_command("com.thamir.mesa.dev").expect("dumpsys command"),
        "dumpsys package 'com.thamir.mesa.dev' | grep -E \"versionName|versionCode\""
    );
    assert!(dumpsys_package_command("bad package").is_err());
}

#[test]
fn dumpsys_version_and_installed_package_parse() {
    let text = "versionCode=42 minSdk=24 targetSdk=35\nversionName=1.2.3\n";
    assert_eq!(
        parse_dumpsys_version(text),
        Some(("1.2.3".to_owned(), "42".to_owned()))
    );
    assert_eq!(parse_dumpsys_version("versionName=1.2.3\n"), None);
    assert_eq!(parse_dumpsys_version(""), None);

    assert_eq!(
        parse_installed_package("Success\npackage:com.thamir.mesa.dev\n", None),
        Some("com.thamir.mesa.dev".to_owned())
    );
    assert_eq!(
        parse_installed_package("Success", Some("com.example.app")),
        Some("com.example.app".to_owned())
    );
    assert_eq!(parse_installed_package("Success", Some("bad pkg")), None);
    assert_eq!(parse_installed_package("Success", None), None);
}

#[test]
fn resumed_activity_and_return_to_mesa_parse() {
    let top = "topResumedActivity=ActivityRecord{9f2c u0 \
               com.example.app/.MainActivity t42}\n";
    assert_eq!(
        parse_resumed_activity(top),
        Some("com.example.app/.MainActivity".to_owned())
    );
    let resumed = "mResumedActivity: ActivityRecord{9f2c u0 \
                   com.thamir.mesa.dev/com.thamir.mesa.MainActivity t42}\n";
    assert_eq!(
        parse_resumed_activity(resumed),
        Some("com.thamir.mesa.dev/com.thamir.mesa.MainActivity".to_owned())
    );
    assert_eq!(parse_resumed_activity("nothing here"), None);
    assert!(CURRENT_ACTIVITY_COMMAND.contains("dumpsys activity activities"));
    assert!(CURRENT_ACTIVITY_COMMAND.contains("mResumedActivity|topResumedActivity"));

    // The dev flavor keeps its own application id but the fully
    // qualified release activity class.
    assert_eq!(
        return_to_mesa_component("com.thamir.mesa.dev"),
        "com.thamir.mesa.dev/com.thamir.mesa.MainActivity"
    );
    assert_eq!(
        return_to_mesa_command("com.thamir.mesa.dev"),
        "am start -n com.thamir.mesa.dev/com.thamir.mesa.MainActivity \
         --activity-reorder-to-front"
    );
    assert_eq!(
        return_to_mesa_command("com.thamir.mesa"),
        "am start -n com.thamir.mesa/com.thamir.mesa.MainActivity \
         --activity-reorder-to-front"
    );
}

#[test]
fn launch_start_and_monkey_commands() {
    assert_eq!(
        launch_app_command("com.thamir.mesa.dev", Some(".MainActivity"), Some(2)),
        Ok("am start -W --display 2 -n 'com.thamir.mesa.dev/.MainActivity'".to_owned())
    );
    // No activity: resolve the launcher activity on-device, start it
    // with `am start -W` (honouring the display) and only fall back to
    // `monkey` when nothing resolves.
    let resolved = "c=$(cmd package resolve-activity --brief -a android.intent.action.MAIN \
         -c android.intent.category.LAUNCHER 'com.thamir.mesa' 2>/dev/null | tail -n 1); \
         case \"$c\" in */*) am start -W -n \"$c\";; \
         *) monkey -p 'com.thamir.mesa' -c android.intent.category.LAUNCHER 1;; esac";
    assert_eq!(
        launch_app_command("com.thamir.mesa", None, None),
        Ok(resolved.to_owned())
    );
    assert_eq!(
        launch_app_command("com.thamir.mesa", None, Some(1)),
        Ok("am start --display 1 -a android.intent.action.MAIN -c android.intent.category.LAUNCHER -p com.thamir.mesa".to_owned())
    );
    assert_eq!(
        force_stop_command("com.thamir.mesa.dev"),
        Ok("am force-stop 'com.thamir.mesa.dev'".to_owned())
    );
    assert!(launch_app_command("bad package", None, None).is_err());
    assert!(launch_app_command("com.thamir.mesa", Some(".Main; rm"), None).is_err());
}

#[test]
fn package_listing_filters_in_rust() {
    let output = "package:com.thamir.mesa\npackage:com.thamir.mesa.dev\n\
                  package:com.android.settings\npackage:com.thamir.mesa\n";
    assert_eq!(
        parse_packages(output, None),
        vec![
            "com.android.settings".to_owned(),
            "com.thamir.mesa".to_owned(),
            "com.thamir.mesa.dev".to_owned(),
        ]
    );
    assert_eq!(
        parse_packages(output, Some("MESA")),
        vec![
            "com.thamir.mesa".to_owned(),
            "com.thamir.mesa.dev".to_owned(),
        ]
    );
    assert_eq!(
        parse_packages(output, Some("nothing")),
        Vec::<String>::new()
    );
    assert!(valid_package("com.thamir.mesa.dev"));
    assert!(!valid_package("com.thamir.mesa;id"));
}

#[test]
fn incompatible_detection_and_package_parsing() {
    let failure = "Failure [INSTALL_FAILED_UPDATE_INCOMPATIBLE: Package \
                   com.bim.kmlgenerator signatures do not match previously \
                   installed version; ignoring!]";
    assert!(is_update_incompatible(failure));
    assert!(!is_update_incompatible("Success"));
    assert!(!is_update_incompatible(""));
    assert_eq!(
        parse_incompatible_package(failure),
        Some("com.bim.kmlgenerator".to_owned())
    );
    assert_eq!(
        parse_incompatible_package(
            "INSTALL_FAILED_UPDATE_INCOMPATIBLE: Existing package \
             com.example.app has a different signature"
        ),
        Some("com.example.app".to_owned())
    );
    assert_eq!(parse_incompatible_package("INSTALL_FAILED_OTHER"), None);
    assert_eq!(parse_incompatible_package(""), None);
}

#[test]
fn uninstall_command_validates_and_refuses_protected_packages() {
    let expected = format!("pm {} {}", "uninstall", shell_quote("com.bim.kmlgenerator"));
    assert_eq!(
        uninstall_command("com.bim.kmlgenerator"),
        Ok(expected.clone())
    );
    assert_eq!(uninstall_command("  com.bim.kmlgenerator  "), Ok(expected));
    for pkg in [
        "com.thamir.mesa",
        "com.thamir.mesa.dev",
        "moe.shizuku.privileged.api",
        "xyz.shevery.manager",
        "com.android.settings",
        "android",
    ] {
        let err = uninstall_command(pkg).expect_err("protected package refused");
        assert!(
            err.starts_with(&format!("refused: {pkg} is protected (")),
            "{pkg}: {err}"
        );
    }
    assert!(uninstall_command("bad package").is_err());
    assert!(uninstall_command("com.example.app; rm -rf /").is_err());
    assert!(uninstall_command("").is_err());
}

#[test]
fn watch_logs_resolves_pids_in_rust_then_reads_each_pid() {
    assert_eq!(
        pidof_command("com.thamir.mesa.dev"),
        Ok("pidof 'com.thamir.mesa.dev'".to_owned())
    );
    assert!(pidof_command("bad package").is_err());
    assert_eq!(parse_pids("1234\n"), vec![1234]);
    assert_eq!(parse_pids("1234 5678\n"), vec![1234, 5678]);
    assert_eq!(parse_pids(""), Vec::<u32>::new());
    assert_eq!(parse_pids("nope 42 x\n"), vec![42]);

    // One pid: direct `--pid` read, no shell command substitution and no
    // suppressed stderr.
    let single = watch_logs_command("com.thamir.mesa.dev", &[1234], 500);
    assert_eq!(single, "logcat -d -t 500 --pid=1234 | tail -n 500");
    assert!(!single.contains("$("));
    assert!(!single.contains("2>/dev/null"));

    // Several pids: one read per pid, each under its own header.
    let multi = watch_logs_command("com.thamir.mesa.dev", &[1234, 5678], 500);
    assert_eq!(
        multi,
        "echo '--- pid 1234 ---'; logcat -d -t 500 --pid=1234 | tail -n 500; \
         echo '--- pid 5678 ---'; logcat -d -t 500 --pid=5678 | tail -n 500"
    );

    // Zero pids (already crashed/exited): the main buffer filtered by
    // package name, under a not-running header.
    let none = watch_logs_command("com.thamir.mesa.dev", &[], 12);
    assert_eq!(
        none,
        "echo '--- com.thamir.mesa.dev is not running (no pid found) ---'; \
         logcat -d -t 2000 | grep -F 'com.thamir.mesa.dev' | tail -n 12"
    );
    assert!(!none.contains("2>/dev/null"));

    assert_eq!(
        watch_logs_command("com.thamir.mesa", &[7], 99_999),
        "logcat -d -t 2000 --pid=7 | tail -n 2000"
    );
    assert_eq!(
        watch_logs_command("com.thamir.mesa", &[7], 0),
        "logcat -d -t 1 --pid=7 | tail -n 1"
    );
}

/// The crash log of a phone with three apps in it.
const CRASHES: &str = "--------- beginning of crash
12-27 10:00:00.000  500  500 E AndroidRuntime: FATAL EXCEPTION: main
12-27 10:00:00.000  500  500 E AndroidRuntime: Process: com.bank.app, PID: 500
12-27 10:00:00.000  500  500 E AndroidRuntime: java.lang.Exception: account of com.example.app
12-27 11:00:00.000  600  600 E AndroidRuntime: FATAL EXCEPTION: main
12-27 11:00:00.000  600  600 E AndroidRuntime: Process: com.example.app, PID: 600
12-27 11:00:00.000  600  600 E AndroidRuntime: java.lang.Exception: first
12-27 11:00:00.000  600  600 E AndroidRuntime: \tat com.example.app.Main.run(Main.kt:1)
12-27 12:00:00.000  700  712 F libc    : Fatal signal 11 (SIGSEGV), code 1 in tid 712 (Render)
12-27 12:00:00.500  799  799 F DEBUG   : *** *** *** *** *** *** *** ***
12-27 12:00:00.500  799  799 F DEBUG   : Cmdline: com.example.app:gpu
12-27 12:00:00.500  799  799 F DEBUG   : pid: 700, tid: 712, name: Render  >>> com.example.app:gpu <<<
12-27 12:00:00.500  799  799 F DEBUG   : signal 11 (SIGSEGV)
12-27 13:00:00.000  800  800 E AndroidRuntime: FATAL EXCEPTION: main
12-27 13:00:00.000  800  800 E AndroidRuntime: Process: com.example.app2, PID: 800
12-27 13:00:00.000  900  901 F libc    : Fatal signal 6 (SIGABRT) in tid 901 (Chat)
";

#[test]
fn only_the_crashes_of_the_asked_app_are_told() {
    let told = crashes_of(CRASHES, "com.example.app", &[], 200);
    for own in [
        "java.lang.Exception: first",
        "Main.kt:1",
        "Fatal signal 11",
        "signal 11 (SIGSEGV)",
    ] {
        assert!(told.contains(own), "{own}: {told}");
    }
    for other in ["bank", "app2", "SIGABRT", "beginning"] {
        assert!(!told.contains(other), "{other}: {told}");
    }
    assert!(told.starts_with("12-27 11:00") && told.ends_with("signal 11 (SIGSEGV)"));
    // An app that still runs is known by its process.
    let running = crashes_of(CRASHES, "org.chat", &[900], 200);
    assert!(running.contains("SIGABRT") && running.lines().count() == 1);
    assert_eq!(crashes_of(CRASHES, "org.nobody", &[], 200), "");
    assert_eq!(crashes_of("", "com.example.app", &[], 200), "");
}

#[test]
fn few_lines_show_the_beginning_of_the_newest_crash() {
    let told = crashes_of(CRASHES, "com.example.app", &[], 2);
    assert_eq!(told.lines().count(), 3, "{told}");
    assert!(
        told.contains("*** ***") && told.ends_with("… 2 more lines"),
        "{told}"
    );
}

#[test]
fn logs_are_bounded_and_keep_the_newest_tail() {
    let huge = "x".repeat(MAX_LOG_BYTES + 100);
    let text = bounded_log(&huge, MAX_LOG_BYTES);
    assert_eq!(text.len(), MAX_LOG_BYTES);
    // A multi-byte boundary is never split.
    let unicode = "ڕ".repeat(MAX_LOG_BYTES);
    let bounded = bounded_log(&unicode, 1000);
    assert!(bounded.len() <= 1000);
    assert!(bounded.chars().all(|ch| ch == 'ڕ'));

    let empty = RishOutput {
        code: 0,
        stdout: Vec::new(),
        stderr: String::new(),
    };
    let report = |log: &RishOutput| log_report(Some(log), &empty, "com.example.app", &[], 200);
    assert!(report(&empty).contains("no output"));
    assert!(report(&empty).ends_with("no crash of com.example.app is in the log"));
    let visible = RishOutput {
        code: 0,
        stdout: b"FATAL EXCEPTION: main\n".to_vec(),
        stderr: "W WebView: console error".to_owned(),
    };
    assert!(report(&visible).contains("FATAL EXCEPTION"));
    assert!(report(&visible).contains("WebView"));
    let crashed = RishOutput {
        code: 0,
        stdout: CRASHES.as_bytes().to_vec(),
        stderr: String::new(),
    };
    let only = log_report(None, &crashed, "com.example.app", &[], 200);
    assert!(
        only.starts_with("--- crashes of com.example.app ---\n12-27 11:00"),
        "{only}"
    );
    let failed = RishOutput {
        code: 1,
        ..empty.clone()
    };
    assert!(log_report(None, &failed, "com.example.app", &[], 9).contains("(exit 1)"));
}

#[test]
fn watch_logs_output_keeps_head_and_tail_within_the_bound() {
    let body: String = (0..5000)
        .map(|index| format!("log line {index}\n"))
        .collect();
    let output = RishOutput {
        code: 0,
        stdout: body.into_bytes(),
        stderr: String::new(),
    };
    let none = RishOutput {
        code: 0,
        stdout: Vec::new(),
        stderr: String::new(),
    };
    let text = log_report(Some(&output), &none, "com.example.app", &[], 2000);
    assert!(text.len() <= MAX_LOG_BYTES, "len {}", text.len());
    assert!(text.starts_with("log line 0\n"), "{:.40}", text);
    assert!(
        text.contains("log line 4999\nno crash of"),
        "{:.60}",
        &text[text.len().saturating_sub(60)..]
    );
    assert!(text.contains("5001 lines total"), "{:.200}", text);
}

#[test]
fn friendly_names_map_to_real_packages() {
    assert_eq!(
        known_app_package("YouTube"),
        Some("com.google.android.youtube")
    );
    assert_eq!(
        known_app_package("  settings "),
        Some("com.android.settings")
    );
    assert_eq!(known_app_package("Play Store"), Some("com.android.vending"));
    assert_eq!(known_app_package("WhatsApp"), Some("com.whatsapp"));
    assert_eq!(known_app_package("Zzz"), None);
    assert!(!looks_like_package("YouTube"));
    assert!(looks_like_package("com.google.android.youtube"));
    assert!(looks_like_url("https://youtube.com"));
    assert!(!looks_like_url("youtube.com"));
    for site in ["bbc.com", "news.bbc.co.uk/sport", "rudaw.net", "claude.ai"] {
        assert!(looks_like_site(site), "{site}");
    }
    for other in [
        "com.bbc.app",
        "io.github.dev",
        "clock",
        "my site.com",
        ".com",
    ] {
        assert!(!looks_like_site(other), "{other}");
    }
}

#[test]
fn open_target_resolves_labels_not_substrings() {
    let installed = vec![
        "com.facebook.katana".to_owned(),
        "com.facebook.orca".to_owned(),
        "com.twitter.android".to_owned(),
        "com.zhiliaoapp.musically".to_owned(),
        "com.google.android.youtube".to_owned(),
    ];
    // "Facebook" must never fall through to Messenger.
    assert_eq!(
        resolve_open_target("Facebook", &installed).as_deref(),
        Ok("com.facebook.katana")
    );
    assert_eq!(
        resolve_open_target("Messenger", &installed).as_deref(),
        Ok("com.facebook.orca")
    );
    assert_eq!(
        resolve_open_target("X", &installed).as_deref(),
        Ok("com.twitter.android")
    );
    assert_eq!(
        resolve_open_target("TikTok", &installed).as_deref(),
        Ok("com.zhiliaoapp.musically")
    );
    assert_eq!(
        resolve_open_target("YouTube", &installed).as_deref(),
        Ok("com.google.android.youtube")
    );
    // A package id that is not installed is an error, not a guess.
    assert_eq!(
        resolve_open_target("com.facebook.katana", &[]),
        Err("App 'com.facebook.katana' is not installed.".to_owned())
    );
}

#[test]
fn open_target_reports_uninstalled_apps() {
    let installed = vec!["com.android.settings".to_owned()];
    assert_eq!(
        resolve_open_target("YouTube", &installed),
        Err("App 'YouTube' is not installed.".to_owned())
    );
    assert_eq!(
        resolve_open_target("TikTok", &installed),
        Err("App 'TikTok' is not installed.".to_owned())
    );
    assert_eq!(
        resolve_open_target("Zzz", &installed),
        Err("App 'Zzz' is not installed.".to_owned())
    );
    assert_eq!(
        resolve_open_target("  ", &installed),
        Err("open: empty target".to_owned())
    );
}

#[test]
fn tiktok_prefers_the_first_installed_alias() {
    let installed = vec!["com.ss.android.ugc.trill".to_owned()];
    assert_eq!(
        resolve_open_target("TikTok", &installed).as_deref(),
        Ok("com.ss.android.ugc.trill")
    );
}

#[test]
fn best_package_match_prefers_the_shortest_hit() {
    let installed = vec![
        "com.spotify.music".to_owned(),
        "com.spotify.music.widget".to_owned(),
        "com.android.settings".to_owned(),
    ];
    assert_eq!(
        best_package_match(&installed, "Spotify").as_deref(),
        Some("com.spotify.music")
    );
    assert_eq!(
        best_package_match(&installed, "Settings").as_deref(),
        Some("com.android.settings")
    );
    assert_eq!(best_package_match(&installed, "Nope"), None);
}

#[test]
fn one_word_of_a_name_never_opens_another_app() {
    let installed: Vec<String> = [
        "com.facebook.orca",
        "com.facebook.katana",
        "com.android.settings",
        "com.google.android.play.games",
    ]
    .map(str::to_owned)
    .to_vec();
    for name in ["Facebook Marketplace", "x settings", "x"] {
        assert_eq!(best_package_match(&installed, name), None, "{name}");
    }
    assert_eq!(
        best_package_match(&installed, "Play Games").as_deref(),
        Some("com.google.android.play.games")
    );
}

#[test]
fn a_place_in_an_app_is_told_apart_from_the_app() {
    let pair = |app: &str, rest: &str| (app.to_owned(), rest.to_owned());
    assert_eq!(
        app_and_rest("facebook marketplace"),
        [
            pair("facebook", "marketplace"),
            pair("marketplace", "facebook")
        ]
    );
    assert_eq!(
        app_and_rest("settings of the x app")[0],
        pair("x", "settings")
    );
    assert!(app_and_rest("maps").is_empty());
}

#[test]
fn display_targeted_launch_and_intent_commands_include_display_flag() {
    let launch = super::launch_app_on_display_command("com.android.settings", 7).expect("launch");
    assert!(launch.contains("am start --display 7"));
    assert!(launch.contains("-p com.android.settings"));

    let intent = super::intent_command_on_display("android.settings.WIFI_SETTINGS", None, Some(7));
    assert_eq!(
        intent,
        "am start --display 7 --activity-clear-task -a android.settings.WIFI_SETTINGS"
    );
    assert_eq!(
        super::intent_command_on_display("android.settings.WIFI_SETTINGS", None, Some(0)),
        "am start --activity-clear-task -a android.settings.WIFI_SETTINGS"
    );
}

/// "Open notes" once started `com.android.role.notes.enabled`, a part of Android.
#[test]
fn only_apps_with_an_icon_can_be_opened() {
    let output = "2 activities found:\n  priority=0 match=0x108000 isDefault=true\n  \
                  com.android.settings/.Settings\n  priority=0 match=0x108000\n  \
                  com.android.chrome/com.google.android.apps.chrome.Main\n";
    let apps = ["com.android.chrome", "com.android.settings"];
    assert_eq!(parse_apps(output), apps);
    assert!(parse_apps("Error: unknown command\n").is_empty());
}

#[test]
fn the_camera_of_any_maker_is_the_camera() {
    let packages = ["com.hihonor.camera", "com.facebook.orca"].map(str::to_owned);
    let opened = resolve_open_target("Camera", &packages);
    assert_eq!(opened.as_deref(), Ok("com.hihonor.camera"));
    assert!(resolve_open_target("facebook", &packages).is_err());
}

#[test]
fn patched_youtube_and_google_apps_resolve_cleanly() {
    let packages = [
        "app.morphe.android.youtube",
        "com.google.android.apps.youtube.music",
        "com.google.android.apps.maps",
        "app.organicmaps",
        "com.google.android.apps.translate",
        "com.hihonor.notepad",
        "com.google.android.keep",
    ]
    .map(str::to_owned);
    assert_eq!(
        resolve_open_target("YouTube", &packages).as_deref(),
        Ok("app.morphe.android.youtube")
    );
    assert_eq!(
        resolve_open_target("Google Maps", &packages).as_deref(),
        Ok("com.google.android.apps.maps")
    );
    assert_eq!(
        resolve_open_target("Google Translate", &packages).as_deref(),
        Ok("com.google.android.apps.translate")
    );
    assert_eq!(
        resolve_open_target("Notes", &packages).as_deref(),
        Ok("com.hihonor.notepad")
    );
    assert_eq!(
        resolve_open_target("Google Keep", &packages).as_deref(),
        Ok("com.google.android.keep")
    );
    // Custom patched YouTube forks ending in `.youtube` resolve without matching YouTube Music.
    let fork = [
        "app.custom.android.youtube",
        "com.google.android.apps.youtube.music",
    ]
    .map(str::to_owned);
    assert_eq!(
        resolve_open_target("YouTube", &fork).as_deref(),
        Ok("app.custom.android.youtube")
    );
    let only_music = ["com.google.android.apps.youtube.music"].map(str::to_owned);
    assert!(resolve_open_target("YouTube", &only_music).is_err());
}
