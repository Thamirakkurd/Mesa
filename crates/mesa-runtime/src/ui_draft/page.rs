//! Shared HTML/CSS/JS preview shell for all three Draft UI engines.
//!
//! Supports Phone, Phone landscape, Foldable, Tablet, Desktop and Fill
//! viewports via CSS scale-to-fit, framework-appropriate engine tabs
//! (Live for Dioxus; Translator + Real render for Kotlin), a clean waiting
//! view while `dx serve` compiles, and 500 ms HTTP polling of `/__mesa/rev`.

use mesa_proto::UiFramework;

const PREVIEW_CSS: &str = r#"
  * { box-sizing: border-box; }
  body { margin: 0; font-family: system-ui, sans-serif; background: #121212; color: #f3f1ed; display: flex; flex-direction: column; height: 100vh; overflow: hidden; }
  header { display: flex; flex-wrap: wrap; gap: 6px; align-items: center; padding: 8px 10px; background: #1b1b1b; border-bottom: 1px solid #2c2c2c; font-size: 13px; }
  .title { font-weight: 600; margin-right: auto; }
  .tabs, .vps { display: flex; gap: 4px; flex-wrap: wrap; }
  button { background: #262626; color: #e5e2dc; border: 1px solid #383838; border-radius: 6px; padding: 4px 8px; font-size: 12px; cursor: pointer; }
  button.active { background: #d97757; color: #121212; border-color: #d97757; font-weight: 600; }
  main { flex: 1; min-height: 0; display: flex; overflow: auto; padding: 12px; }
  #frame-box { position: relative; flex-shrink: 0; margin: auto; }
  #frame-wrap { position: absolute; top: 0; left: 0; background: #000; border: 1px solid #333; border-radius: 12px; overflow: hidden; transform-origin: top left; }
  iframe { width: 100%; height: 100%; border: 0; background: #fff; display: block; }
  #real-wrap, #live-wait { display: none; flex-direction: column; align-items: center; justify-content: center; width: 100%; height: 100%; padding: 20px; color: #bbb; text-align: center; gap: 8px; }
  #real-img { max-width: 100%; max-height: 100%; object-fit: contain; border-radius: 8px; }
  .badge { font-size: 11px; padding: 2px 6px; border-radius: 4px; background: #2b2b2b; color: #d97757; }
  .status { font-size: 12px; color: #9a958e; max-width: 92%; word-break: break-word; }
  .status.error { color: #f28b82; }
"#;

const PREVIEW_JS_BODY: &str = r#"
const VPS = {
  "phone": [390, 844],
  "phone-landscape": [844, 390],
  "foldable": [717, 512],
  "tablet": [820, 1180],
  "desktop": [1280, 800],
  "fill": null
};
const params = new URLSearchParams(location.search);
let engine = params.get("engine") || DEFAULT_ENGINE;
let vp = params.get("viewport") || "phone";
let currentRev = INITIAL_REV;
let liveUrl = INITIAL_LIVE_URL;

function applyViewport() {
  const box = document.getElementById("frame-box");
  const wrap = document.getElementById("frame-wrap");
  const stage = document.getElementById("stage");
  const dims = VPS[vp];
  if (!dims) {
    box.style.width = "100%";
    box.style.height = "100%";
    wrap.style.width = "100%";
    wrap.style.height = "100%";
    wrap.style.transform = "none";
  } else {
    const [w, h] = dims;
    const fit = Math.min((stage.clientWidth - 24) / w, (stage.clientHeight - 24) / h, 1);
    const scale = Math.max(fit, 0.2);
    // The box reserves the *scaled* size so the frame never overflows the
    // scroll origin (top/left stay reachable) and is never squeezed twice.
    box.style.width = Math.round(w * scale) + "px";
    box.style.height = Math.round(h * scale) + "px";
    wrap.style.width = w + "px";
    wrap.style.height = h + "px";
    wrap.style.transform = "scale(" + scale + ")";
  }
  document.querySelectorAll("[data-vp]").forEach(b => b.classList.toggle("active", b.dataset.vp === vp));
}

function applyEngine() {
  const frame = document.getElementById("preview-frame");
  const realWrap = document.getElementById("real-wrap");
  const liveWait = document.getElementById("live-wait");
  const realImg = document.getElementById("real-img");
  const realEmpty = document.getElementById("real-empty");
  document.querySelectorAll("[data-engine]").forEach(b => b.classList.toggle("active", b.dataset.engine === engine));
  liveWait.style.display = "none";
  realWrap.style.display = "none";
  if (engine === "real") {
    frame.style.display = "none";
    realWrap.style.display = "flex";
    realImg.onload = () => { realImg.style.display = "block"; realEmpty.style.display = "none"; };
    realImg.onerror = () => { realImg.style.display = "none"; realEmpty.style.display = "block"; };
    realImg.src = "/real/latest.jpg?rev=" + currentRev;
  } else if (engine === "live") {
    if (!liveUrl) {
      frame.style.display = "none";
      liveWait.style.display = "flex";
    } else {
      frame.style.display = "block";
      if (frame.src !== liveUrl) frame.src = liveUrl;
    }
  } else {
    frame.style.display = "block";
    frame.src = "/translator/index.html?rev=" + currentRev;
  }
}

function showStatus(status, error) {
  document.querySelectorAll(".status").forEach(el => {
    el.textContent = error ? "Last build failed: " + error : status;
    el.classList.toggle("error", !!error);
  });
}

document.querySelectorAll("[data-engine]").forEach(b => b.onclick = () => { engine = b.dataset.engine; applyEngine(); });
document.querySelectorAll("[data-vp]").forEach(b => b.onclick = () => { vp = b.dataset.vp; applyViewport(); });
window.addEventListener("resize", applyViewport);

setInterval(async () => {
  try {
    const r = await fetch("/__mesa/rev", { cache: "no-store" });
    if (!r.ok) return;
    const data = await r.json();
    const nextLive = typeof data.live_url === "string" ? data.live_url : "";
    const liveChanged = nextLive !== liveUrl;
    const revChanged = typeof data.rev === "number" && data.rev !== currentRev;
    if (liveChanged) liveUrl = nextLive;
    if (typeof data.draft_rev === "number") {
      document.getElementById("rev-badge").textContent = "rev " + data.draft_rev;
    }
    showStatus(data.status || "", data.error || "");
    if (revChanged) currentRev = data.rev;
    if (liveChanged || revChanged) applyEngine();
  } catch (_) {}
}, 500);

applyViewport();
applyEngine();
"#;

/// Render the self-contained Draft UI preview shell page.
pub fn render_preview_shell(
    project_name: &str,
    framework: UiFramework,
    dioxus_port: Option<u16>,
    rev: u32,
    draft_rev: u32,
) -> String {
    let safe_name = html_escape(project_name);
    let live_src = dioxus_port
        .map(|p| format!("http://127.0.0.1:{p}/"))
        .unwrap_or_default();
    let (default_engine, tabs_html) = match framework {
        UiFramework::Dioxus => ("live", r#"<button data-engine="live">Live</button>"#),
        UiFramework::KotlinCompose | UiFramework::KotlinViews | UiFramework::Unsupported => (
            "translator",
            r#"<button data-engine="translator">Translator</button><button data-engine="real">Real render</button>"#,
        ),
    };

    format!(
        r#"<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width,initial-scale=1">
<title>Draft UI · {safe_name}</title>
<style>{PREVIEW_CSS}</style>
</head>
<body>
<header>
  <span class="title">Draft UI · {safe_name}</span>
  <span class="badge" id="rev-badge">rev {draft_rev}</span>
  <div class="tabs">{tabs_html}</div>
  <div class="vps">
    <button data-vp="phone">Phone</button>
    <button data-vp="phone-landscape">Land</button>
    <button data-vp="foldable">Fold</button>
    <button data-vp="tablet">Tablet</button>
    <button data-vp="desktop">Desktop</button>
    <button data-vp="fill">Fill</button>
  </div>
</header>
<main id="stage">
  <div id="frame-box">
  <div id="frame-wrap">
    <iframe id="preview-frame" title="Draft UI Preview"></iframe>
    <div id="live-wait">
      <strong>Starting Dioxus live preview…</strong>
      <p>Waiting for <code>dx serve</code> to finish compiling. This page will load automatically once ready.</p>
      <p class="status"></p>
    </div>
    <div id="real-wrap">
      <img id="real-img" alt="Real render screenshot">
      <p id="real-empty">No real render screenshot yet. Choose Real render in the Draft UI sheet and tap Rebuild to build and capture via mesa-pilot.</p>
      <p class="status"></p>
    </div>
  </div>
  </div>
</main>
<script>
const INITIAL_LIVE_URL = "{live_src}";
const DEFAULT_ENGINE = "{default_engine}";
const INITIAL_REV = {rev};
{PREVIEW_JS_BODY}
</script>
</body>
</html>"#
    )
}

fn html_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}
