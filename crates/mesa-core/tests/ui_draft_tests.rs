//! Unit tests for Phase 5 Draft UI framework detection, change classification
//! and SQLite V18 persistence.

use mesa_core::ui_draft::{classify_changes, detect_framework, DraftAction};
use mesa_core::ConversationStore;
use mesa_core::{SqliteStore, SCHEMA_VERSION};
use mesa_proto::{UiDraftEngine, UiDraftInfo, UiDraftRevision, UiDraftStatus, UiFramework};

#[test]
fn detects_dioxus_with_version() {
    let cargo = r#"
[package]
name = "demo"
version = "0.1.0"

[dependencies]
dioxus = { version = "0.7.1", features = ["web"] }
"#;
    let res = detect_framework(&[("Cargo.toml", cargo)]);
    assert_eq!(res.framework, UiFramework::Dioxus);
    assert_eq!(res.version_hint.as_deref(), Some("0.7.1"));
}

#[test]
fn detects_kotlin_compose_and_compile_sdk() {
    let gradle = r#"
plugins {
    id("com.android.application")
}
android {
    compileSdk = 35
    buildFeatures {
        compose = true
    }
}
"#;
    let res = detect_framework(&[("app/build.gradle.kts", gradle)]);
    assert_eq!(res.framework, UiFramework::KotlinCompose);
    assert_eq!(res.version_hint.as_deref(), Some("35"));
}

#[test]
fn detects_kotlin_xml_views() {
    let res = detect_framework(&[
        ("app/build.gradle", "android { compileSdk 34 }"),
        (
            "app/src/main/res/layout/activity_main.xml",
            "<LinearLayout/>",
        ),
    ]);
    assert_eq!(res.framework, UiFramework::KotlinViews);
    assert_eq!(res.version_hint.as_deref(), Some("34"));
}

#[test]
fn classifies_dioxus_and_kotlin_changes() {
    assert_eq!(
        classify_changes(UiFramework::Dioxus, &["src/app.rs", "assets/main.css"]),
        DraftAction::Noop
    );
    assert_eq!(
        classify_changes(UiFramework::Dioxus, &["src/app.rs", "Cargo.toml"]),
        DraftAction::RestartDioxus
    );
    assert_eq!(
        classify_changes(
            UiFramework::KotlinCompose,
            &["app/src/main/java/MainScreen.kt"]
        ),
        DraftAction::TranslateAndBuild
    );
    assert_eq!(
        classify_changes(
            UiFramework::KotlinCompose,
            &["app/src/main/java/MainScreen.kt", "app/build.gradle.kts"]
        ),
        DraftAction::FullRealBuild
    );
}

#[test]
fn sqlite_v18_ui_draft_crud() {
    let mut store = SqliteStore::open_in_memory().expect("open");
    assert_eq!(store.schema_version().unwrap(), SCHEMA_VERSION);
    // V19 cascades `ui_drafts` from `projects`, so the parent row must
    // exist before a draft can be upserted.
    store
        .create_project(&mesa_proto::ProjectSummary {
            id: "proj-1".to_owned(),
            name: "Proj".to_owned(),
            root_path: "/tmp/proj-1".to_owned(),
            git_remote: String::new(),
            default_branch: "main".to_owned(),
            created_at_ms: 1,
            last_opened_at_ms: 1,
            auto_commit: Some(false),
        })
        .unwrap();
    let info = UiDraftInfo {
        project_id: "proj-1".to_owned(),
        framework: UiFramework::Dioxus,
        status: UiDraftStatus::Ready,
        active_engine: UiDraftEngine::DioxusLive,
        current_rev: 1,
        last_build_ok: true,
        last_build_ms: 850,
        last_error: String::new(),
        preview_port: None,
        updated_at_ms: 1234,
        ..UiDraftInfo::default()
    };
    store.upsert_ui_draft(&info).unwrap();
    assert_eq!(store.get_ui_draft("proj-1").unwrap(), Some(info.clone()));
    assert_eq!(store.list_ui_drafts().unwrap().len(), 1);

    let rev = UiDraftRevision {
        project_id: "proj-1".to_owned(),
        rev: 1,
        summary: "Header colour".to_owned(),
        session_id: "s-1".to_owned(),
        message_id: "m-1".to_owned(),
        files_changed: 1,
        insertions: 3,
        deletions: 1,
        screenshot_path: String::new(),
        created_at_ms: 1235,
    };
    store.record_ui_draft_revision(&rev).unwrap();
    let revs = store.list_ui_draft_revisions("proj-1").unwrap();
    assert_eq!(revs, vec![rev]);

    store.delete_ui_draft("proj-1").unwrap();
    assert!(store.get_ui_draft("proj-1").unwrap().is_none());
    assert!(store.list_ui_draft_revisions("proj-1").unwrap().is_empty());
}

#[test]
fn kotlin_translator_renders_compose_anim_theme_and_xml_fixtures() {
    let color_kt = "val Primary = Color(0xFFD97757)\n";
    let main_kt = r#"
@Composable
fun HomeScreen() {
    Scaffold {
        TopAppBar(title = "Notes")
        AnimatedVisibility(enter = slideInVertically { -it }) {
            Card(modifier = Modifier.fillMaxWidth().padding(16.dp)) {
                Text("Slide from top")
            }
        }
        LazyColumn {
        }
        MyCustomBadge("v1")
    }
}
"#;
    let layout_xml = r#"
<LinearLayout xmlns:android="http://schemas.android.com/apk/res/android"
    android:layout_width="match_parent">
    <TextView android:text="@string/hello" />
</LinearLayout>
"#;
    let strings_xml = r#"<resources><string name="hello">Hello XML</string></resources>"#;

    let bundle = mesa_core::ui_draft::translate_project(&[
        ("app/src/main/java/Color.kt", color_kt),
        ("app/src/main/java/HomeScreen.kt", main_kt),
        ("app/src/main/res/layout/activity_main.xml", layout_xml),
        ("app/src/main/res/values/strings.xml", strings_xml),
    ]);

    assert_eq!(bundle.screen_count, 2);
    assert_eq!(bundle.warning_count, 1);
    let html = bundle.files.get("index.html").expect("index.html");
    let css = bundle.files.get("style.css").expect("style.css");
    assert!(html.contains("Approximate · instant"));
    assert!(html.contains("mesa-from-top"));
    assert!(html.contains("Sample item 1"));
    assert!(html.contains("[MyCustomBadge]"));
    assert!(html.contains("Hello XML"));
    assert!(css.contains("--primary: #D97757;"));
}

#[test]
fn translator_maps_xml_views_to_real_widgets() {
    let layout_xml = r#"<LinearLayout xmlns:android="http://schemas.android.com/apk/res/android"
    android:orientation="vertical">
    <com.google.android.material.button.MaterialButton android:text="Mark Sent" />
    <EditText android:hint="Search places" />
    <com.google.android.material.switchmaterial.SwitchMaterial android:text="Local only" />
    <org.osmdroid.views.MapView android:layout_height="240dp" />
    <TextView android:text="Hidden" android:visibility="gone" />
</LinearLayout>
"#;
    let files = [("app/src/main/res/layout/activity_main.xml", layout_xml)];
    let bundle = mesa_core::ui_draft::translate_project(&files);
    let html = bundle.files.get("index.html").expect("index.html");
    assert!(html.contains("class=\"k-btn\""));
    assert!(html.contains("placeholder='Search places'"));
    assert!(html.contains("class='k-toggle'"));
    assert!(html.contains("class=\"k-native\""));
    assert!(html.contains("height:240px"));
    assert!(html.contains("display:none"));
    assert!(html.contains("activity_main.xml:3"));
}

#[test]
fn deleting_project_cascades_to_ui_draft_revisions() {
    let mut store = SqliteStore::open_in_memory().expect("open");
    store
        .create_project(&mesa_proto::ProjectSummary {
            id: "proj-c".to_owned(),
            name: "Cascade".to_owned(),
            root_path: "/tmp/proj-c".to_owned(),
            git_remote: String::new(),
            default_branch: "main".to_owned(),
            created_at_ms: 1,
            last_opened_at_ms: 1,
            auto_commit: Some(false),
        })
        .unwrap();
    store
        .upsert_ui_draft(&UiDraftInfo {
            project_id: "proj-c".to_owned(),
            framework: UiFramework::Dioxus,
            status: UiDraftStatus::Ready,
            active_engine: UiDraftEngine::DioxusLive,
            updated_at_ms: 2,
            ..UiDraftInfo::default()
        })
        .unwrap();
    for rev in 0..3_u32 {
        store
            .record_ui_draft_revision(&UiDraftRevision {
                project_id: "proj-c".to_owned(),
                rev,
                summary: format!("rev {rev}"),
                created_at_ms: 3 + i64::from(rev),
                ..UiDraftRevision::default()
            })
            .unwrap();
    }
    assert_eq!(store.list_ui_draft_revisions("proj-c").unwrap().len(), 3);
    assert!(store.delete_project("proj-c").unwrap());
    assert!(store.get_ui_draft("proj-c").unwrap().is_none());
    assert!(store.list_ui_draft_revisions("proj-c").unwrap().is_empty());
}

#[test]
fn revision_rows_survive_reopen_and_are_never_replaced() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("mesa.db");
    let row = |rev: u32, summary: &str| UiDraftRevision {
        project_id: "proj-f".to_owned(),
        rev,
        summary: summary.to_owned(),
        files_changed: 1,
        created_at_ms: 10 + i64::from(rev),
        ..UiDraftRevision::default()
    };
    {
        let mut store = SqliteStore::open(&path).expect("open");
        store
            .create_project(&mesa_proto::ProjectSummary {
                id: "proj-f".to_owned(),
                name: "Fixture".to_owned(),
                root_path: "/tmp/proj-f".to_owned(),
                git_remote: String::new(),
                default_branch: "main".to_owned(),
                created_at_ms: 1,
                last_opened_at_ms: 1,
                auto_commit: Some(false),
            })
            .expect("project");
        store
            .upsert_ui_draft(&UiDraftInfo {
                project_id: "proj-f".to_owned(),
                framework: UiFramework::Dioxus,
                status: UiDraftStatus::Ready,
                active_engine: UiDraftEngine::DioxusLive,
                updated_at_ms: 1,
                ..UiDraftInfo::default()
            })
            .expect("draft");
        store
            .record_ui_draft_revision(&row(0, "base"))
            .expect("rev 0");
        store
            .record_ui_draft_revision(&row(2, "original"))
            .expect("rev 2");
        // An identical retry after a lost acknowledgement is accepted.
        store
            .record_ui_draft_revision(&row(2, "original"))
            .expect("retry");
        // A different row at a taken number is refused, and the saved one stays.
        assert!(store
            .record_ui_draft_revision(&row(2, "replacement"))
            .is_err());
    }
    let store = SqliteStore::open(&path).expect("reopen");
    let saved: Vec<(u32, String)> = store
        .list_ui_draft_revisions("proj-f")
        .expect("list")
        .into_iter()
        .map(|r| (r.rev, r.summary))
        .collect();
    assert_eq!(
        saved,
        vec![(2, "original".to_owned()), (0, "base".to_owned())]
    );
}
