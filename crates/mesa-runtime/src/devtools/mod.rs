//! Static descriptions and guest command builders for the seven managed
//! developer tools inside the Ubuntu PRoot rootfs.
//!
//! Everything here is pure: callers feed the returned scripts to
//! [`crate::shell::build_exec_plan`] and parse the in-band sentinel themselves.
//! No script reads credentials and the probe script prints only report lines.

use mesa_proto::DevToolInfo;

use crate::harness::strip_ansi;
use crate::util::shell::shell_quote;

pub const SENTINEL: &str = "MESA_DEVTOOLS_OK";

/// One non-secret developer tool, addressed by its stable protocol id.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DevToolSpec {
    pub id: &'static str,
    pub name: &'static str,
    pub description: &'static str,
    /// Candidate binaries, tried in order; the first one found is reported.
    pub binaries: &'static [&'static str],
}

const SPECS: [DevToolSpec; 7] = [
    DevToolSpec {
        id: "gh",
        name: "GitHub CLI (gh)",
        description: "Create and review GitHub pull requests and issues",
        binaries: &["gh"],
    },
    DevToolSpec {
        id: "rustup",
        name: "Rustup / Cargo",
        description: "Manage the Rust toolchain, rustc and cargo",
        binaries: &["rustup", "cargo"],
    },
    DevToolSpec {
        id: "node",
        name: "Node.js / npm",
        description: "Run JavaScript and install npm packages",
        binaries: &["node", "npm"],
    },
    DevToolSpec {
        id: "python3",
        name: "Python 3",
        description: "Python 3 interpreter and standard library",
        binaries: &["python3"],
    },
    DevToolSpec {
        id: "ripgrep",
        name: "Ripgrep (rg)",
        description: "Fast recursive text search from the terminal",
        binaries: &["rg"],
    },
    DevToolSpec {
        id: "jq",
        name: "jq",
        description: "Command-line JSON processor",
        binaries: &["jq"],
    },
    DevToolSpec {
        id: "ffmpeg",
        name: "FFmpeg / ffprobe",
        description: "Convert and inspect audio and video files",
        binaries: &["ffmpeg", "ffprobe"],
    },
];

/// The seven tools in the exact order used by the UI and control frames.
pub fn tool_specs() -> Vec<DevToolSpec> {
    SPECS.to_vec()
}

/// Bash preamble for the quiet probe: one helper emits one tab-separated line.
/// `LC_ALL=C` keeps `tr` byte-oriented so the 120-character cut is stable.
const PROBE_PREAMBLE: &str = r#"set +e
export LC_ALL=C
report() {
  id=$1
  shift
  found=0
  ver=''
  for bin in "$@"; do
    if command -v "$bin" >/dev/null 2>&1; then
      found=1
      ver=$(command -v "$bin" >/dev/null 2>&1 && "$bin" --version 2>&1 | head -n 1)
      break
    fi
  done
  ver=$(printf '%s' "$ver" | tr -d '\r\n\t' 2>/dev/null |
    tr -c '[:print:]' '?' 2>/dev/null | head -c 120)
  printf '%s\t%s\t%s\n' "$id" "$found" "$ver"
}
"#;

/// Build the single probe script: one report line per spec, then the sentinel.
pub fn probe_all_script() -> String {
    let mut script = String::from(PROBE_PREAMBLE);
    for spec in SPECS {
        script.push_str("report ");
        script.push_str(spec.id);
        for bin in spec.binaries {
            script.push(' ');
            script.push_str(bin);
        }
        script.push('\n');
    }
    script.push_str("echo ");
    script.push_str(SENTINEL);
    script.push('\n');
    script
}

/// Keep printable characters only, bounded to 120 characters.
fn clean_version(raw: &str) -> String {
    strip_ansi(raw)
        .chars()
        .filter(|ch| !matches!(ch, '\r' | '\n' | '\t'))
        .take(120)
        .map(|ch| if ch.is_control() { '?' } else { ch })
        .collect()
}

/// Parse probe stdout into one record per spec, in spec order.
///
/// Malformed, blank, unknown and duplicate report lines are ignored. Anything
/// after the success sentinel is discarded, and a missing report means the
/// tool is not installed with an empty version.
pub fn parse_probe_output(raw: &str) -> Vec<DevToolInfo> {
    let mut reports: Vec<Option<(bool, String)>> = vec![None; SPECS.len()];
    for line in raw.lines() {
        let line = strip_ansi(line);
        let line = line.trim();
        if line == SENTINEL {
            break;
        }
        let mut fields = line.split('\t');
        let (Some(id), Some(flag)) = (fields.next(), fields.next()) else {
            continue;
        };
        let installed = match flag {
            "1" => true,
            "0" => false,
            _ => continue,
        };
        let version = clean_version(fields.next().unwrap_or_default());
        if let Some(index) = SPECS.iter().position(|spec| spec.id == id) {
            if reports[index].is_none() {
                reports[index] = Some((installed, version));
            }
        }
    }
    SPECS
        .iter()
        .zip(reports)
        .map(|(spec, report)| {
            let (installed, version) = report.unwrap_or((false, String::new()));
            DevToolInfo {
                id: spec.id.to_owned(),
                name: spec.name.to_owned(),
                description: spec.description.to_owned(),
                installed,
                version,
                busy: false,
            }
        })
        .collect()
}

/// Shared apt preamble: noninteractive, lock-tolerant, sentinel-terminated.
fn apt_script(packages: &str) -> String {
    format!(
        "set -e\n\
         export DEBIAN_FRONTEND=noninteractive\n\
         apt-get -o DPkg::Lock::Timeout=60 update\n\
         apt-get -o DPkg::Lock::Timeout=60 install -y {packages}\n\
         echo {SENTINEL}\n"
    )
}

/// Install (or refresh) one tool inside the guest. Unknown ids are rejected.
const RUSTUP_SCRIPT: &str = r#"set -e
export DEBIAN_FRONTEND=noninteractive
export PATH="$HOME/.cargo/bin:$PATH"
if ! command -v curl >/dev/null 2>&1; then
  apt-get -o DPkg::Lock::Timeout=60 update
  apt-get -o DPkg::Lock::Timeout=60 install -y ca-certificates curl
fi
if command -v rustup >/dev/null 2>&1; then
  rustup update
else
  curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y --profile minimal
fi
echo MESA_DEVTOOLS_OK
"#;

/// Binary probed for the optional local Whisper voice engine.
pub const WHISPER_BINARY: &str = "whisper-cli";

/// Guest model path used by the Whisper transcription script. The binary
/// and model are user-installed inside PRoot (Developer Tools), never
/// bundled into the APK.
pub const WHISPER_MODEL_PATH: &str = "/root/.local/share/whisper/ggml-base.bin";

/// The guest path of one staged recording: a file in guest `/tmp` (which maps
/// into the PRoot rootfs on the host). The caller names it, so two recordings
/// never share a staged copy.
pub fn guest_wav_path(file_name: &str) -> String {
    format!("/tmp/{file_name}")
}

/// Build the detection script. Both the binary and the model file must exist,
/// since transcription needs both; either one missing reports MISSING, so the
/// setup message can say what to install.
pub fn whisper_detect_script() -> String {
    format!(
        "command -v {WHISPER_BINARY} >/dev/null 2>&1 \
         && test -f {} \
         && echo MESA_WHISPER_OK || echo MESA_WHISPER_MISSING\n",
        shell_quote(WHISPER_MODEL_PATH)
    )
}

/// Probe the guest for `whisper-cli` alone. The model is inspected from the host,
/// so the probe only answers whether the binary is on the guest PATH.
pub fn whisper_cli_probe_script() -> String {
    format!(
        "command -v {WHISPER_BINARY} >/dev/null 2>&1 \
         && echo MESA_WHISPER_OK || echo MESA_WHISPER_MISSING\n"
    )
}

/// Parse detection output: true only for the OK sentinel or a resolved
/// `whisper-cli` path line; the MISSING sentinel and junk never match.
pub fn parse_whisper_detection(raw: &str) -> bool {
    raw.lines().any(|line| {
        let line = strip_ansi(line).trim().to_owned();
        line == "MESA_WHISPER_OK"
            || (line.len() > WHISPER_BINARY.len()
                && line.ends_with(WHISPER_BINARY)
                && line.as_bytes()[line.len() - WHISPER_BINARY.len() - 1] == b'/')
    })
}

/// Build the transcription script: `whisper-cli -m <model> -f <wav> -nt`.
/// `-nt` suppresses timestamps so stdout is the bare transcript.
pub fn whisper_transcribe_script(model: &str, guest_wav: &str) -> String {
    format!(
        "{WHISPER_BINARY} -m {} -f {} -nt\n",
        shell_quote(model),
        shell_quote(guest_wav)
    )
}

/// Install (or refresh) one tool inside the guest. Unknown ids are rejected.
pub fn install_script(id: &str) -> Option<String> {
    match id {
        "gh" => Some(apt_script("gh")),
        "rustup" => Some(RUSTUP_SCRIPT.to_owned()),
        "node" => Some(apt_script("nodejs npm")),
        "python3" => Some(apt_script("python3")),
        "ripgrep" => Some(apt_script("ripgrep")),
        "jq" => Some(apt_script("jq")),
        "ffmpeg" => Some(apt_script("ffmpeg")),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::{
        install_script, parse_probe_output, parse_whisper_detection, probe_all_script, tool_specs,
        whisper_detect_script, whisper_transcribe_script, DevToolSpec, SENTINEL,
        guest_wav_path, WHISPER_MODEL_PATH,
    };

    #[test]
    fn specs_are_seven_in_stable_order() {
        let specs: Vec<DevToolSpec> = tool_specs();
        let ids: Vec<&str> = specs.iter().map(|spec| spec.id).collect();
        assert_eq!(
            ids,
            vec!["gh", "rustup", "node", "python3", "ripgrep", "jq", "ffmpeg"]
        );
        for spec in &specs {
            assert!(!spec.name.is_empty(), "{}", spec.id);
            assert!(!spec.description.is_empty(), "{}", spec.id);
            assert!(!spec.binaries.is_empty(), "{}", spec.id);
        }
        assert_eq!(specs[1].binaries, &["rustup", "cargo"]);
        assert_eq!(specs[2].binaries, &["node", "npm"]);
        assert_eq!(specs[6].binaries, &["ffmpeg", "ffprobe"]);
    }

    #[test]
    fn parser_handles_crlf_ansi_junk_duplicates_and_sentinel() {
        let raw = concat!(
            "junk before\r\n",
            "\x1b[31mgh\x1b[0m\t1\tgh version 2.50.0 (2024-12-12)\r\n",
            "rustup\t1\trustup 1.27.1 (1990-01-01)\r\n",
            "node\t1\t\x1b[1mv22.11.0\x1b[0m\r\n",
            "python3\t1\tPython 3.12.3\r\n",
            "ripgrep\t0\t\r\n",
            "jq\t1\tjq-1.7.1\r\n",
            "ffmpeg\t1\tffmpeg version 6.1.1 Copyright\r\n",
            "bogus\t1\tv9\r\n",
            "jq\t0\tduplicate ignored\r\n",
            "gh\t1\ttrailing duplicate\r\n",
            "\r\n",
            "MESA_DEVTOOLS_OK\r\n",
            "ffmpeg\t0\tafter sentinel ignored\r\n",
        );
        let infos = parse_probe_output(raw);
        assert_eq!(infos.len(), 7);
        assert_eq!(infos[0].id, "gh");
        assert_eq!(infos[0].name, "GitHub CLI (gh)");
        assert_eq!(infos[0].version, "gh version 2.50.0 (2024-12-12)");
        assert!(infos[0].installed);
        assert_eq!(infos[2].version, "v22.11.0");
        assert!(!infos[4].installed);
        assert_eq!(infos[4].version, "");
        assert_eq!(infos[5].version, "jq-1.7.1");
        assert_eq!(infos[6].version, "ffmpeg version 6.1.1 Copyright");
        assert!(infos.iter().all(|info| !info.busy));
        assert_eq!(infos[5].description, "Command-line JSON processor");

        let long = format!("jq\t1\t{}\n{SENTINEL}\n", "x".repeat(200));
        assert_eq!(parse_probe_output(&long)[5].version.len(), 120);
    }

    #[test]
    fn install_scripts_are_lock_tolerant_and_sentinel_terminated() {
        let ids = ["gh", "rustup", "node", "python3", "ripgrep", "jq", "ffmpeg"];
        for id in ids {
            let script = install_script(id).unwrap_or_else(|| panic!("missing {id}"));
            assert!(script.starts_with("set -e\n"), "{id}");
            assert!(
                script.contains("export DEBIAN_FRONTEND=noninteractive"),
                "{id}"
            );
            assert!(
                script.trim_end().ends_with(&format!("echo {SENTINEL}")),
                "{id}"
            );
            if id != "rustup" {
                assert!(script.contains("DPkg::Lock::Timeout=60"), "{id}");
                assert!(
                    script.contains("apt-get -o DPkg::Lock::Timeout=60 install -y"),
                    "{id}"
                );
            }
        }
        let rustup = install_script("rustup").unwrap();
        assert!(rustup.contains(
            "curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | \
             sh -s -- -y --profile minimal"
        ));
        assert!(rustup.contains("rustup update"));
        assert!(install_script("gh")
            .unwrap()
            .contains("apt-get -o DPkg::Lock::Timeout=60 install -y gh"));
        assert_eq!(install_script("unknown"), None);
        assert_eq!(install_script(""), None);
    }

    #[test]
    fn probe_script_reports_each_spec_once() {
        let script = probe_all_script();
        assert!(script.contains(concat!(
            "command -v \"$bin\" >/dev/null 2>&1 && ",
            "\"$bin\" --version 2>&1 | head -n 1"
        )));
        assert!(script.contains("head -c 120"));
        assert!(script.contains("printf '%s\\t%s\\t%s\\n'"));
        assert!(script.trim_end().ends_with(&format!("echo {SENTINEL}")));
        for spec in tool_specs() {
            assert_eq!(script.matches(&format!("report {}", spec.id)).count(), 1);
        }
    }

    #[test]
    fn whisper_detection_parser_accepts_only_ok_sentinel_or_path() {
        assert!(parse_whisper_detection("MESA_WHISPER_OK\n"));
        assert!(parse_whisper_detection(
            "junk\r\n/usr/local/bin/whisper-cli\r\n"
        ));
        assert!(parse_whisper_detection(
            "\u{1b}[32mMESA_WHISPER_OK\u{1b}[0m\n"
        ));
        assert!(!parse_whisper_detection("MESA_WHISPER_MISSING\n"));
        assert!(!parse_whisper_detection("whisper-cli not found\n"));
        assert!(!parse_whisper_detection(""));
        assert!(whisper_detect_script().contains("command -v whisper-cli"));
        assert!(
            whisper_detect_script().contains("test -f"),
            "the model file is part of readiness"
        );
    }

    #[test]
    fn whisper_cli_probe_checks_only_the_binary_on_the_guest_path() {
        let script = super::whisper_cli_probe_script();
        assert!(script.contains("command -v whisper-cli"));
        assert!(
            !script.contains("test -f"),
            "the model is checked from the host"
        );
        assert!(parse_whisper_detection("MESA_WHISPER_OK\n"));
        assert!(!parse_whisper_detection("MESA_WHISPER_MISSING\n"));
    }

    #[test]
    fn whisper_transcribe_script_quotes_model_and_wav() {
        let script = whisper_transcribe_script(
            WHISPER_MODEL_PATH,
            &guest_wav_path("mesa-voice.wav"),
        );
        assert_eq!(
            script,
            "whisper-cli -m '/root/.local/share/whisper/ggml-base.bin' \
             -f '/tmp/mesa-voice.wav' -nt\n"
        );
        let quoted = whisper_transcribe_script("/tmp/a'b.bin", "/tmp/x y.wav");
        assert!(quoted.contains("-m '/tmp/a'\\''b.bin'"), "{quoted}");
        assert!(quoted.contains("-f '/tmp/x y.wav'"), "{quoted}");
        assert!(quoted.ends_with("-nt\n"), "{quoted}");
    }
}
