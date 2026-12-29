//! On-demand open-source local Neural TTS powered by a single ARM64
//! `sherpa-onnx-offline-tts` binary inside the Ubuntu guest.
//!
//! Supports installing and switching between multiple Piper (fast, compact,
//! English & Arabic) and Kokoro-82M (studio-grade English) voices, plus any
//! custom HTTPS voice archive URL. Nothing large is bundled into the APK.

mod server;
pub use server::VekolServerService;

use crate::harness::strip_ansi;
use crate::util::shell::shell_quote;

/// Guest binary name for `sherpa-onnx` offline synthesis.
pub const TTS_BINARY: &str = "sherpa-onnx-offline-tts";
/// Built-in voice id for Vekol Central Kurdish (Sorani) offline TTS.
pub const VEKOL_VOICE_ID: &str = "vekol-ckb";
/// Dedicated Python virtual environment for Vekol ONNX Runtime synthesis.
const VEKOL_VENV: &str = "/root/.local/opt/mesa-vekol-venv";
const VEKOL_REPO_REV: &str = "ff18e20e0d298e2798d40c8b27191123c1bdd61a";
const VEKOL_HF_BASE: &str = "https://huggingface.co/RevgeAI/vekol-tts-ckb-edge/resolve/main";
const VEKOL_ONNX_SHA256: &str = "4a53c39a3d5ac6a68ecbd49bec489547d64405a01a11182b376ed97bf0700109";
const VEKOL_VOICE_NPY_SHA256: &str =
    "dfd00f73fe4c79115fead00a7470cb3a56bfbbd456808290f9917864f09e8d12";
const VEKOL_JSON_SHA256: &str = "c3f316b85d5b8ddc3b7872481f17071a0b5a1067842d971e768633d0197cf0c9";
/// Guest root directory containing one subfolder per installed voice.
pub const TTS_VOICES_DIR: &str = "/root/.local/share/mesa-tts/voices";
/// Success sentinel printed by voice installers.
pub const TTS_INSTALL_SENTINEL: &str = "MESA_TTS_INSTALL_OK";
/// Delete sentinel printed after removing a voice directory.
pub const TTS_DELETE_SENTINEL: &str = "MESA_TTS_DELETED";
/// Use the ARM64 CLI with its built-in Piper phonemizer. The v2 CLI
/// ignores --vits-data-dir and requires an external phonemizer.
const SPEECH_SHA256: &str = "6cfdc6d905cc2a3d972b433c103c937120f6d555c233f9660b71b63941456311";
pub const SHERPA_TTS_ARCHIVE_URL: &str = concat!(
    "https://github.com/k2-fsa/sherpa-onnx/releases/download/",
    "v1.12.23/sherpa-onnx-v1.12.23-linux-aarch64-shared-cpu.tar.bz2"
);

/// Specification for one curated Neural TTS voice.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TtsVoiceSpec {
    pub id: &'static str,
    pub label: &'static str,
    pub engine: &'static str,
    pub size_label: &'static str,
    pub url: &'static str,
    pub sha256: &'static str,
    /// Inner directory name expected inside the downloaded tar.bz2.
    pub archive_dir: &'static str,
}

/// Curated open-source voices hosted on official releases (`sherpa-onnx` & Vekol).
pub const TTS_VOICES: [TtsVoiceSpec; 6] = [
    TtsVoiceSpec {
        id: "piper-en-amy",
        label: "Amy (US English · Piper)",
        engine: "piper",
        size_label: "~60 MB · fast & warm",
        url: "https://github.com/k2-fsa/sherpa-onnx/releases/download/tts-models/vits-piper-en_US-amy-medium.tar.bz2",
        sha256: "9a5d1fc497f85e8022b785bff5f8105203b1e33099ee6265203efc70b0cb0264",
        archive_dir: "vits-piper-en_US-amy-medium",
    },
    TtsVoiceSpec {
        id: "piper-en-lessac",
        label: "Lessac (US English · Piper)",
        engine: "piper",
        size_label: "~60 MB · crisp & natural",
        url: "https://github.com/k2-fsa/sherpa-onnx/releases/download/tts-models/vits-piper-en_US-lessac-medium.tar.bz2",
        sha256: "9e3febfacf0abf4270172d2958bcec246032b7e88efc2720840cc80c93de334e",
        archive_dir: "vits-piper-en_US-lessac-medium",
    },
    TtsVoiceSpec {
        id: "piper-en-alba",
        label: "Alba (UK English · Piper)",
        engine: "piper",
        size_label: "~60 MB · British natural",
        url: "https://github.com/k2-fsa/sherpa-onnx/releases/download/tts-models/vits-piper-en_GB-alba-medium.tar.bz2",
        sha256: "fcd45962906933eec4431d3688f7d74aaac8713c87c6717f91fd3b23463aa1a1",
        archive_dir: "vits-piper-en_GB-alba-medium",
    },
    TtsVoiceSpec {
        id: "piper-ar-kareem",
        label: "Kareem (Arabic · Piper)",
        engine: "piper",
        size_label: "~60 MB · Arabic natural",
        url: "https://github.com/k2-fsa/sherpa-onnx/releases/download/tts-models/vits-piper-ar_JO-kareem-medium.tar.bz2",
        sha256: "9ebbcea30e0fbd588f7b2cb45ee897d6aeb1bf5791cbc037a7b5a3f641e3dbce",
        archive_dir: "vits-piper-ar_JO-kareem-medium",
    },
    TtsVoiceSpec {
        id: VEKOL_VOICE_ID,
        label: "Vekol (Kurdish Sorani · Kokoro)",
        engine: "vekol",
        size_label: "~87 MB · Sorani Kurdish",
        url: "https://huggingface.co/RevgeAI/vekol-tts-ckb-edge/resolve/main/vekol-edge-v4.onnx",
        sha256: VEKOL_ONNX_SHA256,
        archive_dir: VEKOL_VOICE_ID,
    },
    TtsVoiceSpec {
        id: "kokoro-en-v1",
        label: "Kokoro 82M (English · Multi-speaker)",
        engine: "kokoro",
        size_label: "~320 MB · studio quality",
        url: "https://github.com/k2-fsa/sherpa-onnx/releases/download/tts-models/kokoro-en-v0_19.tar.bz2",
        sha256: "912804855a04745fa77a30be545b3f9a5d15c4d66db00b88cbcd4921df605ac7",
        archive_dir: "kokoro-en-v0_19",
    },
];

/// Look up a curated voice by id, defaulting to `piper-en-amy`.
pub fn tts_voice_spec(id: &str) -> &'static TtsVoiceSpec {
    let trimmed = id.trim();
    TTS_VOICES
        .iter()
        .find(|spec| spec.id.eq_ignore_ascii_case(trimmed))
        .unwrap_or(&TTS_VOICES[0])
}

/// Sanitize a voice folder id (prevents path traversal).
pub fn sanitize_voice_id(raw: &str) -> Option<String> {
    let trimmed = raw.trim().trim_matches('/');
    let base = trimmed.rsplit(['/', '\\']).next()?.trim();
    let stem = base
        .strip_suffix(".tar.bz2")
        .or_else(|| base.strip_suffix(".tar.gz"))
        .or_else(|| base.strip_suffix(".tgz"))
        .unwrap_or(base);
    if stem.is_empty() || stem == "." || stem == ".." {
        return None;
    }
    let cleaned: String = stem
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-' | '.') {
                ch
            } else {
                '_'
            }
        })
        .collect();
    Some(cleaned)
}

/// Normalize the persisted TTS engine choice (`"android"` default, `"neural"` opt-in).
pub fn normalize_tts_engine(raw: &str) -> String {
    if raw.trim().eq_ignore_ascii_case("neural") {
        "neural".to_owned()
    } else {
        "android".to_owned()
    }
}

/// Probe `sherpa-onnx-offline-tts`, the Vekol Python runtime, and installed voice folders.
pub fn tts_detect_script() -> String {
    format!(
        "export PATH=/root/.local/bin:$PATH\n\
         if command -v {TTS_BINARY} >/dev/null 2>&1; then\n\
         \x20 echo MESA_TTS_BIN_OK\n\
         fi\n\
         if [ -x {VEKOL_VENV}/bin/python ] && [ -x {VEKOL_VENV}/bin/pip ]; then\n\
         \x20 echo MESA_TTS_VEKOL_OK\n\
         fi\n\
         if [ -d {TTS_VOICES_DIR} ]; then\n\
         \x20 for d in {TTS_VOICES_DIR}/*; do\n\
         \x20   [ -d \"$d\" ] || continue\n\
         \x20   if [ -f \"$d/vekol_tts.py\" ] && [ -s \"$d/vekol-edge-v4.onnx\" ]; then\n\
         \x20     if [ -x {VEKOL_VENV}/bin/python ] && [ -x {VEKOL_VENV}/bin/pip ]; then\n\
         \x20       echo \"VOICE:$(basename \"$d\")\"\n\
         \x20     fi\n\
         \x20   elif ls \"$d\"/*.onnx >/dev/null 2>&1; then\n\
         \x20     echo \"VOICE:$(basename \"$d\")\"\n\
         \x20   fi\n\
         \x20 done\n\
         fi\n"
    )
}

/// Parse [`tts_detect_script`] output into `(engine_installed, installed_voice_ids)`.
pub fn parse_tts_detection(raw: &str) -> (bool, Vec<String>) {
    let mut bin_ok = false;
    let mut vekol_ok = false;
    let mut voices = Vec::new();
    for line in raw.lines() {
        let cleaned = strip_ansi(line).trim().to_owned();
        if cleaned == "MESA_TTS_BIN_OK" {
            bin_ok = true;
        } else if cleaned == "MESA_TTS_VEKOL_OK" {
            vekol_ok = true;
        } else if let Some(id) = cleaned.strip_prefix("VOICE:") {
            if let Some(clean) = sanitize_voice_id(id) {
                if !voices.iter().any(|item: &String| item == &clean) {
                    voices.push(clean);
                }
            }
        }
    }
    ((bin_ok || vekol_ok) && !voices.is_empty(), voices)
}

/// Idempotent shell snippet installing `sherpa-onnx-offline-tts` if missing.
fn ensure_binary_snippet() -> String {
    format!(
        r#"export PATH="/root/.local/bin:$PATH"
export DEBIAN_FRONTEND=noninteractive
if ! command -v curl >/dev/null || ! command -v bzip2 >/dev/null; then
    apt-get -o DPkg::Lock::Timeout=60 update
    apt-get -o DPkg::Lock::Timeout=60 install -y --no-install-recommends curl ca-certificates tar bzip2
fi
if [ ! -x /root/.local/opt/mesa-speech-1.12.23/{TTS_BINARY} ] || [ ! -x /root/.local/bin/{TTS_BINARY} ]; then
    mkdir -p /root/.local/bin /root/.local/opt
    work=$(mktemp -d /root/.local/opt/speech.XXXXXX)
    trap 'rm -rf "$work"' EXIT
    curl -fsSL --retry 2 -o "$work/core.tar.bz2" '{SHERPA_TTS_ARCHIVE_URL}'
    echo "{SPEECH_SHA256}  $work/core.tar.bz2" | sha256sum -c -
    tar -xjf "$work/core.tar.bz2" -C "$work" --strip-components=1
    test -x "$work/bin/{TTS_BINARY}"
    mkdir "$work/engine"
    mv "$work/lib" "$work/engine/lib"
    mv "$work/bin/{TTS_BINARY}" "$work/engine/"
    LD_LIBRARY_PATH="$work/engine/lib" "$work/engine/{TTS_BINARY}" --help 2>&1 | grep -q 'vits-model'
    dest=/root/.local/opt/mesa-speech-1.12.23
    rm -rf "$dest"
    mv "$work/engine" "$dest"
    cat > "$work/start" <<'MESA_RUN'
#!/bin/sh
dir=/root/.local/opt/mesa-speech-1.12.23
export LD_LIBRARY_PATH="$dir/lib"
exec "$dir/{TTS_BINARY}" "$@"
MESA_RUN
    chmod 755 "$work/start"
    mv "$work/start" /root/.local/bin/{TTS_BINARY}
    rm -rf "$work"
    trap - EXIT
fi
"#
    )
}

/// Install the runtime (if missing) and one curated voice.
pub fn tts_install_voice_script(voice_id: &str) -> String {
    let spec = tts_voice_spec(voice_id);
    if spec.engine == "vekol" {
        return tts_install_vekol_script(spec.id);
    }
    tts_install_archive_script(spec.id, spec.url, Some(spec.sha256))
}

/// Install the isolated Vekol ONNX Runtime venv, Sorani G2P frontend, and
/// SHA-256 verified `vekol-edge-v4` model files inside the Ubuntu guest.
fn tts_install_vekol_script(voice_id: &str) -> String {
    let dest = format!("{TTS_VOICES_DIR}/{voice_id}");
    let quoted_dest = shell_quote(&dest);
    format!(
        "set -e\n\
         export DEBIAN_FRONTEND=noninteractive\n\
         if ! command -v curl >/dev/null || ! command -v python3 >/dev/null \
            || ! python3 -m ensurepip --version >/dev/null 2>&1; then\n\
         \x20 apt-get -o DPkg::Lock::Timeout=60 update\n\
         \x20 apt-get -o DPkg::Lock::Timeout=60 install -y --no-install-recommends \\\n\
         \x20   curl ca-certificates tar python3 python3-venv python3-pip\n\
         fi\n\
         mkdir -p /root/.local/opt {TTS_VOICES_DIR}\n\
         if [ ! -x {VEKOL_VENV}/bin/python ] || [ ! -x {VEKOL_VENV}/bin/pip ]; then\n\
         \x20 rm -rf {VEKOL_VENV}\n\
         \x20 python3 -m venv {VEKOL_VENV}\n\
         fi\n\
         if ! {VEKOL_VENV}/bin/python -c 'import onnxruntime, numpy, yaml, ckb_textify' >/dev/null 2>&1; then\n\
         \x20 {VEKOL_VENV}/bin/pip install --no-cache-dir --upgrade pip\n\
         \x20 {VEKOL_VENV}/bin/pip install --no-cache-dir 'onnxruntime>=1.17' numpy pyyaml 'ckb-textify>=5.0'\n\
         fi\n\
         work=$(mktemp -d /tmp/mesa-vekol.XXXXXX)\n\
         trap 'rm -rf \"$work\"' EXIT\n\
         curl -fsSL --retry 2 -o \"$work/repo.tar.gz\" \\\n\
         \x20 'https://codeload.github.com/Revge/vekol-tts-ckb-edge/tar.gz/{VEKOL_REPO_REV}'\n\
         mkdir -p \"$work/src\" \"$work/voice\"\n\
         tar -xzf \"$work/repo.tar.gz\" --strip-components=1 -C \"$work/src\"\n\
         cp -R \"$work/src/vekol_edge\" \"$work/voice/vekol_edge\"\n\
         cp \"$work/src/vekol_tts.py\" \"$work/voice/vekol_tts.py\"\n\
         curl -fsSL --retry 2 -o \"$work/voice/vekol-edge-v4.onnx\" '{VEKOL_HF_BASE}/vekol-edge-v4.onnx'\n\
         echo '{VEKOL_ONNX_SHA256}  '\"$work/voice/vekol-edge-v4.onnx\" | sha256sum -c -\n\
         curl -fsSL --retry 2 -o \"$work/voice/vekol-edge-v4-voice.npy\" '{VEKOL_HF_BASE}/vekol-edge-v4-voice.npy'\n\
         echo '{VEKOL_VOICE_NPY_SHA256}  '\"$work/voice/vekol-edge-v4-voice.npy\" | sha256sum -c -\n\
         curl -fsSL --retry 2 -o \"$work/voice/vekol-edge-v4.json\" '{VEKOL_HF_BASE}/vekol-edge-v4.json'\n\
         echo '{VEKOL_JSON_SHA256}  '\"$work/voice/vekol-edge-v4.json\" | sha256sum -c -\n\
         {VEKOL_VENV}/bin/python -c 'import sys; sys.path.insert(0, sys.argv[1]); from vekol_edge import VekolEdge; VekolEdge(model_dir=sys.argv[1])' \"$work/voice\"\n\
         rm -rf {quoted_dest}\n\
         mv \"$work/voice\" {quoted_dest}\n\
         rm -rf \"$work\"\n\
         trap - EXIT\n\
         echo {TTS_INSTALL_SENTINEL}\n"
    )
}

/// Install `sherpa-onnx` (if missing) and a custom HTTPS voice archive URL.
pub fn tts_install_custom_url_script(url: &str) -> Result<(String, String), String> {
    let trimmed = url.trim();
    if !trimmed.starts_with("https://") {
        return Err("URL must start with https://".to_owned());
    }
    let clean_url = trimmed.split(['?', '#']).next().unwrap_or(trimmed);
    let lower = clean_url.to_ascii_lowercase();
    if lower.contains("vekol-tts-ckb-edge") {
        return Err(
            "Vekol (Kurdish Sorani) is built in above — tap Install next to Vekol.".to_owned(),
        );
    }
    if !lower.ends_with(".tar.bz2") && !lower.ends_with(".tar.gz") && !lower.ends_with(".tgz") {
        return Err("URL must point to a .tar.bz2, .tar.gz, or .tgz voice archive".to_owned());
    }
    let voice_id = sanitize_voice_id(clean_url)
        .ok_or_else(|| "Could not derive a voice folder name from URL".to_owned())?;
    Ok((
        voice_id.clone(),
        tts_install_archive_script(&voice_id, trimmed, None),
    ))
}

fn tts_install_archive_script(voice_id: &str, url: &str, digest: Option<&str>) -> String {
    let verify = digest
        .map(|hash| format!("echo \"{hash}  $archive\" | sha256sum -c -\n"))
        .unwrap_or_default();
    let dest = format!("{TTS_VOICES_DIR}/{voice_id}");
    let quoted_dest = shell_quote(&dest);
    let quoted_url = shell_quote(url);
    format!(
        "set -e\n\
         {}\
         mkdir -p {TTS_VOICES_DIR} /tmp/mesa-tts-unpack\n\
         rm -rf /tmp/mesa-tts-unpack/*\n\
         archive=/tmp/mesa-tts-unpack/voice.archive\n\
         curl -fsSL --retry 2 -o \"$archive\" {quoted_url}\n\
         {verify}case {quoted_url} in\n\
         \x20 *.tar.bz2*) tar -xjf \"$archive\" -C /tmp/mesa-tts-unpack ;;\n\
         \x20 *) tar -xzf \"$archive\" -C /tmp/mesa-tts-unpack ;;\n\
         esac\n\
         rm -f \"$archive\"\n\
         onnx=$(find /tmp/mesa-tts-unpack -type f -name '*.onnx' | head -n 1)\n\
         [ -s \"$onnx\" ]\n\
         src=$(dirname \"$onnx\")\n\
         [ -s \"$src/tokens.txt\" ]\n\
         rm -rf {quoted_dest}\n\
         mv \"$src\" {quoted_dest}\n\
         rm -rf /tmp/mesa-tts-unpack\n\
         echo {TTS_INSTALL_SENTINEL}\n",
        ensure_binary_snippet(),
    )
}

/// Safely remove one installed Neural TTS voice folder.
pub fn tts_delete_voice_script(voice_id: &str) -> Result<String, String> {
    let clean = sanitize_voice_id(voice_id).ok_or_else(|| "Invalid TTS voice id".to_owned())?;
    let path = format!("{TTS_VOICES_DIR}/{clean}");
    Ok(format!(
        "rm -rf {}\necho {TTS_DELETE_SENTINEL}\n",
        shell_quote(&path)
    ))
}

/// Build the synthesis command writing a WAV to `guest_wav`.
///
/// Auto-detects Vekol (`vekol_tts.py`), Kokoro (`voices.bin` present), or
/// Piper (`*.onnx` + `tokens.txt` + `espeak-ng-data`) inside the voice folder.
pub fn tts_synthesize_script(
    voice_id: &str,
    text: &str,
    guest_wav: &str,
) -> Result<String, String> {
    let clean = sanitize_voice_id(voice_id).ok_or_else(|| "Invalid TTS voice id".to_owned())?;
    let dir = format!("{TTS_VOICES_DIR}/{clean}");
    let q_dir = shell_quote(&dir);
    let q_text = shell_quote(text.trim());
    let q_wav = shell_quote(guest_wav);
    Ok(format!(
        "set -e\n\
         export PATH=/root/.local/bin:$PATH\n\
         dir={q_dir}\n\
         if [ -f \"$dir/vekol_tts.py\" ]; then\n\
         \x20 OMP_NUM_THREADS=4 {VEKOL_VENV}/bin/python \"$dir/vekol_tts.py\" {q_text} {q_wav}\n\
         else\n\
         \x20 model=$(ls \"$dir\"/*.onnx 2>/dev/null | head -n 1)\n\
         \x20 [ -n \"$model\" ]\n\
         \x20 tokens=\"$dir/tokens.txt\"\n\
         \x20 data=\"$dir/espeak-ng-data\"\n\
         \x20 if [ -f \"$dir/voices.bin\" ]; then\n\
         \x20   {TTS_BINARY} --kokoro-model=\"$model\" --kokoro-voices=\"$dir/voices.bin\" \
               --kokoro-tokens=\"$tokens\" --kokoro-data-dir=\"$data\" \
               --output-filename={q_wav} {q_text}\n\
         \x20 else\n\
         \x20   {TTS_BINARY} --vits-model=\"$model\" --vits-tokens=\"$tokens\" \
               --vits-data-dir=\"$data\" --output-filename={q_wav} {q_text}\n\
         \x20 fi\n\
         fi\n\
         [ -s {q_wav} ]\n\
         echo MESA_TTS_OK\n"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn voice_catalog_has_piper_vekol_and_kokoro() {
        assert!(TTS_VOICES.iter().any(|v| v.engine == "piper"));
        assert!(TTS_VOICES.iter().any(|v| v.engine == "vekol"));
        assert!(TTS_VOICES.iter().any(|v| v.engine == "kokoro"));
        assert!(TTS_VOICES.iter().any(|v| v.id.contains("ar-kareem")));
        assert!(TTS_VOICES.iter().any(|v| v.id == VEKOL_VOICE_ID));
        for v in TTS_VOICES {
            assert!(v.url.starts_with("https://"), "{}", v.id);
            assert_eq!(v.sha256.len(), 64);
            assert!(tts_install_voice_script(v.id).contains(v.sha256));
        }
    }

    #[test]
    fn vekol_install_and_synthesis_scripts_are_verified() {
        let install = tts_install_voice_script(VEKOL_VOICE_ID);
        assert!(install.contains(VEKOL_ONNX_SHA256));
        assert!(install.contains(VEKOL_VOICE_NPY_SHA256));
        assert!(install.contains(VEKOL_JSON_SHA256));
        assert!(install.contains("ensurepip"));
        assert!(install.contains("ckb-textify"));
        assert!(install.ends_with("echo MESA_TTS_INSTALL_OK\n"));

        let synth = tts_synthesize_script(VEKOL_VOICE_ID, "سڵاو", "/tmp/out.wav").expect("ok");
        assert!(synth.contains("vekol_tts.py"));
        assert!(synth.contains("MESA_TTS_OK"));

        let (ok, voices) = parse_tts_detection("MESA_TTS_VEKOL_OK\nVOICE:vekol-ckb\n");
        assert!(ok);
        assert_eq!(voices, vec!["vekol-ckb"]);
    }

    #[test]
    fn first_install_checks_the_cli_before_making_it_available() {
        let script = tts_install_voice_script("piper-ar-kareem");
        assert!(script.contains("linux-aarch64-shared-cpu.tar.bz2"));
        assert!(script.contains(SPEECH_SHA256));
        assert!(script.contains("--help"));
        assert!(script.contains("LD_LIBRARY_PATH"));
        assert!(script.contains("ar_JO-kareem-medium.tar.bz2"));
        assert!(script.ends_with("echo MESA_TTS_INSTALL_OK\n"));
    }

    #[test]
    fn detects_binary_and_multiple_voices() {
        let (ok, voices) =
            parse_tts_detection("MESA_TTS_BIN_OK\nVOICE:piper-en-amy\nVOICE:kokoro-en-v1\n");
        assert!(ok);
        assert_eq!(voices, vec!["piper-en-amy", "kokoro-en-v1"]);
        let (ok2, _) = parse_tts_detection("VOICE:piper-en-amy\n");
        assert!(!ok2);
    }

    #[test]
    fn custom_url_validates_https_and_archive_suffix() {
        assert!(tts_install_custom_url_script("http://evil.com/v.tar.bz2").is_err());
        assert!(tts_install_custom_url_script("https://example.com/v.zip").is_err());
        let (id, script) =
            tts_install_custom_url_script("https://huggingface.co/foo/bar/my-voice.tar.bz2")
                .expect("ok");
        assert_eq!(id, "my-voice");
        assert!(script.contains(TTS_INSTALL_SENTINEL));
    }
}
