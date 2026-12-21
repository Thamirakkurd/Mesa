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
/// Persistent loopback Whisper HTTP server built alongside `whisper-cli`.
pub const WHISPER_SERVER_BINARY: &str = "whisper-server";
/// Guest directory containing all downloaded preset and custom `.bin` models.
pub const WHISPER_MODELS_DIR: &str = "/root/.local/share/whisper";

/// Guest model path used by the Whisper transcription script. The binary
/// and model are user-installed inside PRoot on demand, never bundled into
/// the APK.
pub const WHISPER_MODEL_PATH: &str = "/root/.local/share/whisper/ggml-base.bin";

/// Official `whisper.cpp` source repository and pinned tag built on demand.
pub const WHISPER_CPP_REPO: &str = "https://github.com/ggml-org/whisper.cpp.git";
pub const WHISPER_CPP_TAG: &str = "v1.9.6";

/// Multilingual `ggml-base.bin` weights (~148 MiB) and verified SHA-256.
pub const WHISPER_MODEL_URL: &str =
    "https://huggingface.co/ggerganov/whisper.cpp/resolve/main/ggml-base.bin";
pub const WHISPER_MODEL_SHA256: &str =
    "60ed5bc3dd14eea856493d334349b405782ddcaf0028d4b5df4088345fba2efe";

/// Success sentinel printed by [`whisper_install_script`].
pub const WHISPER_INSTALL_SENTINEL: &str = "MESA_WHISPER_INSTALL_OK";

/// Guest-side scratch WAV the recorder output is staged at before
/// transcription (guest `/tmp` maps into the PRoot rootfs on the host).
pub const WHISPER_GUEST_WAV_PATH: &str = "/tmp/mesa-voice.wav";

/// Specification for one downloadable `whisper.cpp` GGML model.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WhisperModelSpec {
    pub id: &'static str,
    pub label: &'static str,
    pub size_label: &'static str,
    pub path: &'static str,
    pub url: &'static str,
    pub sha256: &'static str,
}

/// Curated multilingual and fast English Whisper models verified against
/// Hugging Face SHA-256 (users may also install any custom GGML URL).
pub const WHISPER_MODELS: [WhisperModelSpec; 6] = [
    WhisperModelSpec {
        id: "tiny",
        label: "Tiny",
        size_label: "~77 MB · fastest multilingual",
        path: "/root/.local/share/whisper/ggml-tiny.bin",
        url: "https://huggingface.co/ggerganov/whisper.cpp/resolve/main/ggml-tiny.bin",
        sha256: "be07e048e1e599ad46341c8d2a135645097a538221678b7acdd1b1919c6e1b21",
    },
    WhisperModelSpec {
        id: "tiny.en",
        label: "Tiny (English)",
        size_label: "~75 MB · fastest English",
        path: "/root/.local/share/whisper/ggml-tiny.en.bin",
        url: "https://huggingface.co/ggerganov/whisper.cpp/resolve/main/ggml-tiny.en.bin",
        sha256: "921e4cf8686fdd993dcd081a5da5b6c365bfde1162e72b08d75ac75289920b1f",
    },
    WhisperModelSpec {
        id: "base",
        label: "Base",
        size_label: "~148 MB · balanced",
        path: WHISPER_MODEL_PATH,
        url: WHISPER_MODEL_URL,
        sha256: WHISPER_MODEL_SHA256,
    },
    WhisperModelSpec {
        id: "small-q5_1",
        label: "Small Q5_1",
        size_label: "~190 MB · fast + accurate",
        path: "/root/.local/share/whisper/ggml-small-q5_1.bin",
        url: "https://huggingface.co/ggerganov/whisper.cpp/resolve/main/ggml-small-q5_1.bin",
        sha256: "ae85e4a935d7a567bd102fe55afc16bb595bdb618e11b2fc7591bc08120411bb",
    },
    WhisperModelSpec {
        id: "small",
        label: "Small",
        size_label: "~488 MB · high accuracy",
        path: "/root/.local/share/whisper/ggml-small.bin",
        url: "https://huggingface.co/ggerganov/whisper.cpp/resolve/main/ggml-small.bin",
        sha256: "1be3a9b2063867b937e64e2ec7483364a79917e157fa98c5d94b5c1fffea987b",
    },
    WhisperModelSpec {
        id: "large-v3-turbo-q5_0",
        label: "Large v3 Turbo Q5_0",
        size_label: "~574 MB · best multilingual",
        path: "/root/.local/share/whisper/ggml-large-v3-turbo-q5_0.bin",
        url:
            "https://huggingface.co/ggerganov/whisper.cpp/resolve/main/ggml-large-v3-turbo-q5_0.bin",
        sha256: "394221709cd5ad1f40c46e6031ca61bce88931e6e088c188294c6d5a55ffa7e2",
    },
];

/// Look up a Whisper model by id, defaulting unknown values to `base`.
pub fn whisper_model_spec(id: &str) -> &'static WhisperModelSpec {
    let trimmed = id.trim();
    WHISPER_MODELS
        .iter()
        .find(|spec| spec.id.eq_ignore_ascii_case(trimmed))
        .unwrap_or(&WHISPER_MODELS[2])
}

/// Sanitize a custom GGML `.bin` filename (prevents directory traversal).
pub fn sanitize_whisper_filename(raw: &str) -> Option<String> {
    let base = raw.rsplit(['/', '\\']).next()?.trim();
    if base.is_empty() || base == "." || base == ".." {
        return None;
    }
    if !base.to_ascii_lowercase().ends_with(".bin") {
        return None;
    }
    let stem = &base[..base.len() - 4];
    if stem.is_empty() || stem == "." || stem == ".." {
        return None;
    }
    let cleaned: String = base
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | '-') {
                ch
            } else {
                '_'
            }
        })
        .collect();
    Some(cleaned)
}

/// Resolve a preset id OR custom `.bin` filename to its guest path.
pub fn whisper_model_guest_path(id_or_file: &str) -> String {
    let trimmed = id_or_file.trim();
    if let Some(spec) = WHISPER_MODELS
        .iter()
        .find(|spec| spec.id.eq_ignore_ascii_case(trimmed))
    {
        return spec.path.to_owned();
    }
    if let Some(file) = sanitize_whisper_filename(trimmed) {
        return format!("{WHISPER_MODELS_DIR}/{file}");
    }
    WHISPER_MODEL_PATH.to_owned()
}

/// Build the detection script: `command -v whisper-cli` and a non-empty
/// model file at [`WHISPER_MODEL_PATH`] pick the OK sentinel.
pub fn whisper_detect_script() -> String {
    format!(
        "command -v {WHISPER_BINARY} >/dev/null 2>&1 \
         && [ -s {} ] \
         && echo MESA_WHISPER_OK || echo MESA_WHISPER_MISSING\n",
        shell_quote(WHISPER_MODEL_PATH),
    )
}

/// Probe `whisper-cli` (and `whisper-server`) and emit one `MODEL:<id_or_file>`
/// line for every installed preset AND custom `.bin` model in
/// [`WHISPER_MODELS_DIR`], plus `MESA_WHISPER_OK` when at least one exists.
pub fn whisper_detect_models_script() -> String {
    let mut script = format!(
        "if command -v {WHISPER_BINARY} >/dev/null 2>&1; then\n\
         \x20 found=0\n"
    );
    for spec in WHISPER_MODELS {
        let quoted = shell_quote(spec.path);
        script.push_str(&format!(
            "\x20 if [ -s {quoted} ]; then echo MODEL:{}; found=1; fi\n",
            spec.id
        ));
    }
    script.push_str(&format!(
        "\x20 if [ -d {WHISPER_MODELS_DIR} ]; then\n\
         \x20   for f in {WHISPER_MODELS_DIR}/*.bin; do\n\
         \x20     [ -s \"$f\" ] || continue\n\
         \x20     base=$(basename \"$f\")\n\
         \x20     echo \"CUSTOM:$base\"\n\
         \x20     found=1\n\
         \x20   done\n\
         \x20 fi\n\
         \x20 if command -v {WHISPER_SERVER_BINARY} >/dev/null 2>&1; then echo MESA_WHISPER_SERVER_OK; fi\n\
         \x20 if [ \"$found\" = 1 ]; then echo MESA_WHISPER_OK; \
         else echo MESA_WHISPER_MISSING; fi\n\
         else\n\
         \x20 echo MESA_WHISPER_MISSING\n\
         fi\n"
    ));
    script
}

/// Parse the output of [`whisper_detect_models_script`] into
/// `(cli_plus_model_available, installed_model_ids_and_custom_files)`.
pub fn parse_whisper_models_detection(raw: &str) -> (bool, Vec<String>) {
    let mut installed = Vec::new();
    for line in raw.lines() {
        let cleaned = strip_ansi(line).trim().to_owned();
        if let Some(id) = cleaned.strip_prefix("MODEL:") {
            let id = id.trim();
            if WHISPER_MODELS.iter().any(|spec| spec.id == id)
                && !installed.iter().any(|item: &String| item == id)
            {
                installed.push(id.to_owned());
            }
        } else if let Some(file) = cleaned.strip_prefix("CUSTOM:") {
            let file = file.trim();
            // Skip files already reported under a preset id.
            let is_preset = WHISPER_MODELS
                .iter()
                .any(|spec| spec.path.ends_with(&format!("/{file}")));
            if !is_preset {
                if let Some(clean) = sanitize_whisper_filename(file) {
                    if !installed.iter().any(|item: &String| item == &clean) {
                        installed.push(clean);
                    }
                }
            }
        }
    }
    let available = parse_whisper_detection(raw) || !installed.is_empty();
    (available, installed)
}

/// Build the idempotent guest installer for `whisper-cli` and
/// `ggml-base.bin`. Compiles a static `whisper-cli` into `/root/.local/bin`
/// only when missing, and downloads/verifies the model only when missing or
/// mismatched (resuming interrupted transfers).
pub fn whisper_install_script() -> String {
    whisper_install_model_script("base")
}

/// Build the idempotent guest installer for `whisper-cli`, `whisper-server`
/// (when either is missing) and the chosen model from [`WHISPER_MODELS`].
pub fn whisper_install_model_script(model_id: &str) -> String {
    let spec = whisper_model_spec(model_id);
    let model = shell_quote(spec.path);
    let url = spec.url;
    let sha256 = spec.sha256;
    format!(
        "set -e\n\
         export DEBIAN_FRONTEND=noninteractive\n\
         if ! command -v {WHISPER_BINARY} >/dev/null 2>&1 \
            || ! command -v {WHISPER_SERVER_BINARY} >/dev/null 2>&1; then\n\
         \x20 apt-get -o DPkg::Lock::Timeout=60 update\n\
         \x20 apt-get -o DPkg::Lock::Timeout=60 install -y --no-install-recommends \\\n\
         \x20   git cmake build-essential curl ca-certificates\n\
         \x20 rm -rf /tmp/mesa-whisper-cpp\n\
         \x20 git clone --depth 1 --branch {WHISPER_CPP_TAG} \\\n\
         \x20   '{WHISPER_CPP_REPO}' /tmp/mesa-whisper-cpp\n\
         \x20 jobs=$(nproc 2>/dev/null || echo 2)\n\
         \x20 if [ \"$jobs\" -gt 4 ] 2>/dev/null; then jobs=4; fi\n\
         \x20 cmake -S /tmp/mesa-whisper-cpp -B /tmp/mesa-whisper-cpp/build \\\n\
         \x20   -DCMAKE_BUILD_TYPE=Release \\\n\
         \x20   -DBUILD_SHARED_LIBS=OFF \\\n\
         \x20   -DWHISPER_BUILD_TESTS=OFF \\\n\
         \x20   -DWHISPER_BUILD_EXAMPLES=ON \\\n\
         \x20   -DWHISPER_BUILD_SERVER=ON\n\
         \x20 cmake --build /tmp/mesa-whisper-cpp/build \
             --target {WHISPER_BINARY} {WHISPER_SERVER_BINARY} -j\"$jobs\"\n\
         \x20 mkdir -p /root/.local/bin\n\
         \x20 cp /tmp/mesa-whisper-cpp/build/bin/{WHISPER_BINARY} \\\n\
         \x20   /root/.local/bin/{WHISPER_BINARY}\n\
         \x20 cp /tmp/mesa-whisper-cpp/build/bin/{WHISPER_SERVER_BINARY} \\\n\
         \x20   /root/.local/bin/{WHISPER_SERVER_BINARY}\n\
         \x20 chmod 0755 /root/.local/bin/{WHISPER_BINARY} \
             /root/.local/bin/{WHISPER_SERVER_BINARY}\n\
         \x20 rm -rf /tmp/mesa-whisper-cpp\n\
         \x20 hash -r\n\
         fi\n\
         model={model}\n\
         if [ ! -s \"$model\" ] || ! printf '%s  %s\\n' '{sha256}' \"$model\" \
         \x20 | sha256sum -c - >/dev/null 2>&1; then\n\
         \x20 if ! command -v curl >/dev/null 2>&1; then\n\
         \x20   apt-get -o DPkg::Lock::Timeout=60 update\n\
         \x20   apt-get -o DPkg::Lock::Timeout=60 install -y --no-install-recommends \\\n\
         \x20     curl ca-certificates\n\
         \x20 fi\n\
         \x20 mkdir -p \"$(dirname \"$model\")\"\n\
         \x20 part=\"${{model}}.part\"\n\
         \x20 curl -fL -C - -o \"$part\" '{url}'\n\
         \x20 if ! printf '%s  %s\\n' '{sha256}' \"$part\" | sha256sum -c -; then\n\
         \x20   rm -f \"$part\"\n\
         \x20   exit 1\n\
         \x20 fi\n\
         \x20 mv \"$part\" \"$model\"\n\
         fi\n\
         command -v {WHISPER_BINARY} >/dev/null\n\
         [ -s \"$model\" ]\n\
         echo {WHISPER_INSTALL_SENTINEL}\n"
    )
}

/// Download a custom GGML `.bin` model from an HTTPS URL (e.g. Hugging Face).
/// Returns `(model_filename, shell_script)` or an error for invalid URLs.
pub fn whisper_install_custom_url_script(url: &str) -> Result<(String, String), String> {
    let trimmed = url.trim();
    if !trimmed.starts_with("https://") {
        return Err("URL must start with https://".to_owned());
    }
    let without_query = trimmed.split(['?', '#']).next().unwrap_or(trimmed);
    let file = sanitize_whisper_filename(without_query)
        .ok_or_else(|| "URL must point to a .bin GGML model file".to_owned())?;
    let dest = format!("{WHISPER_MODELS_DIR}/{file}");
    let script = format!(
        "set -e\n\
         if ! command -v curl >/dev/null 2>&1; then\n\
         \x20 export DEBIAN_FRONTEND=noninteractive\n\
         \x20 apt-get -o DPkg::Lock::Timeout=60 update\n\
         \x20 apt-get -o DPkg::Lock::Timeout=60 install -y --no-install-recommends \\\n\
         \x20   curl ca-certificates\n\
         fi\n\
         mkdir -p {WHISPER_MODELS_DIR}\n\
         dest={}\n\
         part=\"${{dest}}.part\"\n\
         curl -fL -C - -o \"$part\" {}\n\
         [ -s \"$part\" ]\n\
         mv \"$part\" \"$dest\"\n\
         echo {WHISPER_INSTALL_SENTINEL}\n",
        shell_quote(&dest),
        shell_quote(trimmed),
    );
    Ok((file, script))
}

/// Safely delete one installed Whisper model file inside [`WHISPER_MODELS_DIR`].
pub fn whisper_delete_model_script(id_or_file: &str) -> Result<String, String> {
    let path = if let Some(spec) = WHISPER_MODELS
        .iter()
        .find(|spec| spec.id.eq_ignore_ascii_case(id_or_file.trim()))
    {
        spec.path.to_owned()
    } else if let Some(file) = sanitize_whisper_filename(id_or_file) {
        format!("{WHISPER_MODELS_DIR}/{file}")
    } else {
        return Err("Invalid Whisper model name".to_owned());
    };
    Ok(format!(
        "rm -f {}\necho MESA_WHISPER_DELETED\n",
        shell_quote(&path)
    ))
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
        whisper_detect_script, whisper_install_script, whisper_transcribe_script, DevToolSpec,
        SENTINEL, WHISPER_CPP_TAG, WHISPER_GUEST_WAV_PATH, WHISPER_INSTALL_SENTINEL,
        WHISPER_MODEL_PATH, WHISPER_MODEL_SHA256, WHISPER_MODEL_URL,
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
        assert!(whisper_detect_script().contains(WHISPER_MODEL_PATH));
    }

    #[test]
    fn whisper_install_script_is_idempotent_verified_and_sentinel_terminated() {
        let script = whisper_install_script();
        assert!(script.starts_with("set -e\n"));
        assert!(script.contains("export DEBIAN_FRONTEND=noninteractive"));
        assert!(script.contains("DPkg::Lock::Timeout=60"));
        assert!(script.contains(WHISPER_CPP_TAG));
        assert!(script.contains("-DBUILD_SHARED_LIBS=OFF"));
        assert!(script.contains("--target whisper-cli"));
        assert!(script.contains("/root/.local/bin/whisper-cli"));
        assert!(script.contains(WHISPER_MODEL_PATH));
        assert!(script.contains(WHISPER_MODEL_URL));
        assert!(script.contains(WHISPER_MODEL_SHA256));
        assert!(script.contains("sha256sum -c -"));
        assert!(script.contains("curl -fL -C -"));
        assert!(script
            .trim_end()
            .ends_with(&format!("echo {WHISPER_INSTALL_SENTINEL}")));
    }

    #[test]
    fn whisper_transcribe_script_quotes_model_and_wav() {
        let script = whisper_transcribe_script(WHISPER_MODEL_PATH, WHISPER_GUEST_WAV_PATH);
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

    #[test]
    fn whisper_model_picker_supports_tiny_base_and_small() {
        assert_eq!(super::whisper_model_spec("tiny").id, "tiny");
        assert_eq!(super::whisper_model_spec("small").id, "small");
        assert_eq!(super::whisper_model_spec("unknown").id, "base");
        let (ok, installed) = super::parse_whisper_models_detection(
            "MODEL:tiny\nMODEL:base\nMODEL:bogus\nMESA_WHISPER_OK\n",
        );
        assert!(ok);
        assert_eq!(installed, vec!["tiny".to_owned(), "base".to_owned()]);
        let small = super::whisper_install_model_script("small");
        assert!(small.contains("ggml-small.bin"));
        assert!(small.contains("1be3a9b2063867b937e64e2ec7483364a79917e157fa98c5d94b5c1fffea987b"));
    }
}
