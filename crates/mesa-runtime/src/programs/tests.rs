use std::collections::HashSet;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

use serde_json::json;

use super::debian::{read_madison, read_status, version_in, versions_from_refs};
use super::runner::{parent, project_of, workspace_of};
use super::work::read_line;
use super::*;

#[test]
fn every_command_leads_to_one_program() {
    let mut seen = HashSet::new();
    for entry in known() {
        assert!(seen.insert(entry.id), "{} twice", entry.id);
        assert!(entry.size_mb > 0 && !entry.packages.is_empty());
        for command in entry.commands {
            assert_eq!(by_command(command).map(|entry| entry.id), Some(entry.id));
        }
    }
    assert!(by_command("ls").is_none());
}

#[test]
fn debian_names_reuse_the_catalog_entry_without_merging_dependencies() {
    for (package, id) in [
        ("mesa-bob", "bob"),
        ("mesa-godot", "godot"),
        ("mesa-turnip", "turnip"),
        ("bob", "bob"),
        ("bobby", "bobby"),
        ("python3-numpy", "python3-numpy"),
        ("libreoffice-writer", "libreoffice-writer"),
    ] {
        assert_eq!(program_id(package), id);
    }
}

#[test]
fn previously_saved_debian_aliases_keep_one_install_record() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path();
    fs::create_dir_all(folder(data)).unwrap();
    let record = |id: &str, size_mb| Kept {
        id: id.to_owned(),
        size_mb,
        ..Kept::default()
    };
    let alias = record("mesa-bob", 1);
    let bob = record("bob", 2);
    let other = record("bobby", 5);
    Kept::write(data, std::slice::from_ref(&alias)).unwrap();
    assert_eq!(Kept::read(data), [record("bob", 1)]);
    Kept::write(data, &[alias, bob.clone(), other.clone()]).unwrap();
    assert_eq!(Kept::read(data), [bob, other]);
}

#[test]
fn the_graphics_chip_as_people_know_it() {
    assert_eq!(
        chip::read("1 2\nready Turnip Adreno (TM) 830\n"),
        "Adreno 830"
    );
    assert_eq!(chip::read("1 2\nno the driver crashed\n"), "Not used");
    assert_eq!(chip::read(""), "");
    let dir = tempfile::tempdir().expect("a folder");
    assert_eq!(chip_of(dir.path(), "gimp"), "");
}

#[test]
fn what_debian_says_about_its_packages() {
    let status = "Package: blender\nStatus: install ok installed\nVersion: 5.3.1+dfsg-1\n\n\
                  Package: gone\nStatus: deinstall ok config-files\nVersion: 1\n\n\
                  Package: gimp\nStatus: install ok installed\nDescription: photos\n Version: x\n\
                  Version: 3.2.8-1\n";
    let found = read_status(status);
    assert_eq!(found.len(), 2);
    assert_eq!(found["gimp"], "3.2.8-1");

    let answer = json!([
        { "blender": { "unstable": { "5.3.0-1": {}, "5.3.1+dfsg-9": {}, "5.3.1+dfsg-10": {} } } },
        { "krita": { "unstable": { "1:5.3.5+dfsg-1": {} } } },
        { "kicad": { "unstable": { "9.0.1-1": {}, "10.0.9+dfsg-1": {} } } }
    ]);
    let newest = read_madison(&answer);
    assert_eq!(newest["krita"], "1:5.3.5+dfsg-1");
    assert_eq!(newest["blender"], "5.3.1+dfsg-10");
    assert_eq!(newest["kicad"], "10.0.9+dfsg-1");
    assert!(read_madison(&json!({})).is_empty());
    let page = "/godotengine/godot-builds/releases/tag/4.8.1-stable";
    assert_eq!(version_in(page).as_deref(), Some("4.8.1"));
    for odd in [
        "/a/releases/latest",
        "/a/tag/4.9-beta2",
        "/a/tag/-stable",
        "/a/tag/4.8.-stable",
        "",
    ] {
        assert_eq!(version_in(odd), None, "{odd}");
    }

    let refs = b"001e# service=git-upload-pack\n\
                 00000090aaaa refs/tags/bob-v1.3.1\0symref=HEAD:refs/heads/main\n\
                 003fbbbb refs/tags/bob-v1.3.1^{}\n\
                 003fcccc refs/tags/bob-v1.3.9\n\
                 0040dddd refs/tags/bob-v1.3.10\n\
                 0044eeee refs/tags/bob-v1.4.0-rc1\n\
                 0042ffff refs/tags/turnip-v26.3.3\n\
                 00421111 refs/tags/turnip-v26.3.10\n\
                 00422222 refs/tags/turnip-v26.3.9\n\
                 00383333 refs/tags/v9.10\n";
    let mesa_tags = versions_from_refs(refs, &catalog::MESA_PACKAGES);
    assert_eq!(
        mesa_tags.get("mesa-bob").map(String::as_str),
        Some("1.3.10")
    );
    assert_eq!(
        mesa_tags.get("mesa-turnip").map(String::as_str),
        Some("26.3.10")
    );
    assert_eq!(mesa_tags.len(), 2);
}

#[test]
fn bob_is_only_offered_after_its_arm64_build_is_published() {
    let mut check = VersionCheck {
        bob_upstream: debian::bob_version_in("/Bndrwe/bob/releases/tag/v1.4"),
        ..VersionCheck::default()
    };
    assert_eq!(check.bob_upstream.as_deref(), Some("1.4"));
    for bad in [
        "/releases/latest",
        "/releases/tag/v1.4-rc1",
        "/releases/tag/v1..4",
    ] {
        assert_eq!(debian::bob_version_in(bad), None);
    }

    let mut bob = by_id("bob").unwrap().program();
    bob.version = "1.3.3".into();
    let notice = |check: &VersionCheck, bob: &mesa_proto::Program| {
        check.note(std::slice::from_ref(bob), true)
    };
    let refs = b"abcd refs/tags/bob-v1.3.3\n";
    bob.newest = versions_from_refs(refs, &catalog::MESA_PACKAGES)["mesa-bob"].clone();
    assert!(!bob.has_update());
    assert!(notice(&check, &bob).contains("Bob 1.4"));
    let refs = b"abcd refs/tags/bob-v1.3.3\n1234 refs/tags/bob-v1.4\n";
    bob.newest = versions_from_refs(refs, &catalog::MESA_PACKAGES)["mesa-bob"].clone();
    assert!(bob.has_update());
    assert_eq!(notice(&check, &bob), "1 program update available.");
    check.failed.push("Debian");
    let partial = notice(&check, &bob);
    assert!(partial.contains("1 program update") && partial.contains("Debian"));
    bob.version = "1.4".into();
    assert!(!bob.has_update());
    assert!(!notice(&check, &bob).contains("No program updates"));
    check.failed.clear();
    assert_eq!(notice(&check, &bob), "No program updates found.");
}

#[test]
fn an_already_installed_package_does_not_mask_a_failed_update() {
    // Run the guest script with a stub apt and package database. Real dpkg
    // compares the versions, but all package operations stay in the stub.
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path();
    let tools = r#"
say() { echo "@@ $*"; }
fail() { say "fail $*"; exit 1; }
apt() { [[ $1 != install || $result != failed ]]; }
missing() { :; }
mend() { return 1; }
dpkg() { [[ $1 != --compare-versions ]] || command dpkg "$@"; }
dpkg-query() { echo "$installed"; }
"#;
    fs::write(path.join("tools.sh"), tools).unwrap();
    let script = include_str!("guest/apt.sh")
        .replace("/usr/local/share/mesa", ".")
        .replace("/var/lib/mesa", "./lib")
        .replace("/var/cache/", "./cache/");
    let run = |result: &str, version: &str| {
        let output = std::process::Command::new("bash")
            .current_dir(path)
            .env("result", result)
            .env("installed", version)
            .args([
                "-c",
                &script,
                "apt.sh",
                "update",
                "8:7.1.2.38+dfsg1-3",
                "imagemagick",
            ])
            .output()
            .unwrap();
        String::from_utf8(output.stdout).unwrap()
    };
    let old = "8:7.1.2.38+dfsg1-2";
    assert!(run("failed", old).contains("@@ fail Debian could not update"));
    assert!(run("ok", old).contains("@@ fail imagemagick is still at"));
    assert_eq!(run("ok", "8:7.1.2.38+dfsg1-3"), "@@ done\n");
    assert_eq!(run("ok", "8:7.1.2.38+dfsg1-4"), "@@ done\n");
}

#[test]
fn how_far_apt_is() {
    let percent = |line| match read_line(line) {
        Some(News::Percent(percent)) => percent,
        other => panic!("{line}: {other:?}"),
    };
    assert_eq!(percent("dlstatus:2:50.0000:Retrieving file 2 of 30"), 22);
    assert_eq!(percent("pmstatus:blender:0:Preparing blender"), 45);
    assert_eq!(percent("pmstatus:dpkg-exec:100.0000:Running dpkg"), 99);
    let grows = |line| match read_line(line) {
        Some(News::Grows(megabytes)) => megabytes,
        other => panic!("{line}: {other:?}"),
    };
    let more = "After this operation, 1,074 MB of additional disk space will be used.";
    assert_eq!(grows(more), 1074);
    assert_eq!(
        grows("After this operation, 2 GB disk space will be freed."),
        -2000
    );
    assert_eq!(read_line("@@ done"), Some(News::Done(Ok(()))));
    let failed = read_line("@@ fail It could not be removed");
    assert_eq!(
        failed,
        Some(News::Done(Err("It could not be removed".to_owned())))
    );
    let found = News::Found("gimp".to_owned(), "GNU image editor".to_owned());
    assert_eq!(read_line("@@ found gimp - GNU image editor"), Some(found));
    assert_eq!(read_line("Setting up blender (5.3.1) ..."), None);
}

#[test]
fn a_program_sees_what_its_caller_sees() {
    let data = Path::new("/data/user/0/com.thamir.mesa/files");
    let shop = "/data/user/0/com.thamir.mesa/files/workspace/shop:/workspace/shop";
    let command = format!("libvroot.so\0-w\0/\0-b\0/sys\0-r\0/x\0-b\0{shop}\0/bin/bash\0");
    assert_eq!(workspace_of(command.as_bytes()).as_deref(), Some(shop));
    assert_eq!(workspace_of(b"bash\0-c\0ls\0"), None);

    let here = Path::new("/data/data/com.thamir.mesa/files/workspace/shop/art");
    let home = data.join("ubuntu/root/draw");
    let found = project_of(here, &data.join("workspace"));
    assert_eq!(found.as_deref(), Some(shop));
    assert_eq!(project_of(&home, &data.join("workspace")), None);
    assert_eq!(parent("812 (a) b (c)) S 77 812 812 0 -1"), Some(77));
}

#[test]
fn doors_come_and_go_with_the_programs() {
    let dir = tempfile::tempdir().expect("a folder");
    let (data, ubuntu) = (dir.path(), dir.path().join("ubuntu"));
    let bin = ubuntu.join("usr/local/bin");
    fs::create_dir_all(ubuntu.join("usr/bin")).expect("folders");
    fs::create_dir_all(&bin).expect("folders");
    fs::write(ubuntu.join("usr/bin/ffmpeg"), "Ubuntu's own").expect("a file");
    fs::write(bin.join("gimp"), "#!/bin/sh\nmine").expect("a file");
    write_doors(data, &ubuntu, 4711, "secret").expect("doors");

    let read = |name: &str| fs::read_to_string(bin.join(name)).unwrap_or_default();
    assert!(read("blender").contains("mesa-run blender"));
    assert!(read("bob").contains("mesa-run bob"));
    assert!(read("mesa-run").contains("127.0.0.1/4711") && read("mesa-run").contains("secret"));
    let mode = fs::metadata(bin.join("mesa-run"))
        .expect("there")
        .permissions();
    assert_eq!(mode.mode() & 0o777, 0o700);
    // Ubuntu has its own, and the user put one there.
    assert_eq!(read("ffmpeg"), "");
    assert_eq!(read("gimp"), "#!/bin/sh\nmine");

    // The newer one is installed now, and a program that Mesa did not know.
    let debian = folder(data);
    fs::create_dir_all(debian.join("usr/bin")).expect("folders");
    fs::create_dir_all(debian.join("var/lib/dpkg/info")).expect("folders");
    fs::write(debian.join("usr/bin/ffmpeg"), "").expect("a file");
    let list = "/.\n/usr\n/usr/bin\n/usr/bin/lmms\n/usr/share/lmms/a\n";
    fs::write(debian.join("var/lib/dpkg/info/lmms.list"), list).expect("a file");
    // It is also behind a name of Debian, and behind one that Ubuntu has itself.
    let shared = debian.join("var/lib/dpkg/alternatives");
    fs::create_dir_all(&shared).expect("folders");
    for name in ["studio", "awk"] {
        let about = format!("auto\n/usr/bin/{name}\n\n/usr/bin/lmms\n20\n\n");
        fs::write(shared.join(name), about).expect("a file");
    }
    std::os::unix::fs::symlink("/etc/alternatives/awk", ubuntu.join("usr/bin/awk")).expect("link");
    let kept = Kept {
        id: "lmms".to_owned(),
        ..Kept::default()
    };
    Kept::write(data, &[kept]).expect("written");
    write_doors(data, &ubuntu, 4711, "secret").expect("doors");
    assert!(read("ffmpeg").contains("mesa-run ffmpeg"));
    assert!(read("lmms").contains("mesa-run lmms"));
    assert!(read("studio").contains("mesa-run studio"));
    assert_eq!(read("awk"), "");
    Kept::write(data, &[]).expect("written");
    write_doors(data, &ubuntu, 4711, "secret").expect("doors");
    assert_eq!(read("lmms") + &read("studio"), "");

    // Mesa's own commands stand in Debian, with what they read.
    // A stale Mesa door for Bob from an older build is removed, while a user's own file stays.
    let debian_bin = debian.join("usr/local/bin");
    fs::create_dir_all(&debian_bin).expect("folders");
    fs::write(
        debian_bin.join("bob"),
        "#!/bin/bash\n# Mesa: a door.\nexec -a bob /usr/local/share/mesa/libbob.so \"$@\"\n",
    )
    .expect("stale door");
    assert!(!debian::is_there(data, "bob"));
    fs::write(debian.join("usr/bin/bob"), "packaged").expect("Bob package");
    assert!(debian::is_there(data, "bob"));
    furnish(data).expect("furnished");
    assert!(!debian_bin.join("bob").exists());
    assert_eq!(fs::read(debian.join("usr/bin/bob")).unwrap(), b"packaged");
    fs::write(debian_bin.join("bob"), "#!/bin/sh\nmine\n").expect("user bob");
    furnish(data).expect("furnished");
    assert_eq!(
        fs::read_to_string(debian_bin.join("bob")).unwrap(),
        "#!/bin/sh\nmine\n"
    );
    for command in ["mesa-3d", "mesa-game", "mesa-chip"] {
        assert!(debian_bin.join(command).is_file());
    }
    for file in [
        "bob.sh",
        "turnip.sh",
        "game.md",
        "game_app.py",
        "game_tune.gd",
        "godot.sh",
        "start/project.godot",
    ] {
        assert!(debian.join("usr/local/share/mesa").join(file).is_file());
    }
}
