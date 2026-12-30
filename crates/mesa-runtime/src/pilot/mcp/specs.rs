//! Pilot tool specs: names, descriptions and JSON schemas.

use super::*;

/// Build one tool schema with `additionalProperties: false`.
pub(in crate::pilot) fn tool(
    name: &str,
    description: &str,
    properties: Value,
    required: &[&str],
) -> ToolSpec {
    let mut schema = json!({
        "type": "object",
        "properties": properties,
        "additionalProperties": false,
    });
    if !required.is_empty() {
        schema["required"] = json!(required);
    }
    ToolSpec {
        name: name.to_owned(),
        description: description.to_owned(),
        input_schema: schema,
    }
}

/// Optional secondary-display selector.
pub(super) fn display_id_property() -> Value {
    json!({
        "type": "integer",
        "minimum": 0,
        "description": "Optional Android display id (input -d / am start --display).",
    })
}

/// Build, install and log tools.
pub(super) fn app_tool_specs() -> Vec<ToolSpec> {
    vec![
        tool(
            "install_apk",
            "Install or update an APK on the device by streaming it to `pm install` \
             over Shizuku stdin. Accepts /workspace/..., /root/... and /tmp/... \
             guest paths directly; the bytes are read on the Mesa host and never \
             handed to `pm` by app-private path.",
            json!({
                "path": {
                    "type": "string",
                    "description": "Guest path to an .apk file, e.g. /workspace/app-release.apk.",
                },
                "package": {
                    "type": "string",
                    "description": "Optional Android package name used to verify the installed version.",
                },
                "replace_on_signature_mismatch": {
                    "type": "boolean",
                    "description": "When true and `pm install` returns \
                                    INSTALL_FAILED_UPDATE_INCOMPATIBLE, uninstall the \
                                    conflicting package and retry once. Protected \
                                    packages (Mesa, Shizuku/Shevery, Android system) \
                                    are refused even when true.",
                }
            }),
            &["path"],
        ),
        tool(
            "launch_app",
            "Launch an app by package (optionally a specific activity) on an optional display. \
             Optional snapshot_after / screenshot_after / verify_after verify once it settles.",
            with_screenshot_after(json!({
                "package": {"type": "string", "description": "Android package name."},
                "activity": {
                    "type": "string",
                    "description": "Optional activity; .MainActivity and full components are accepted.",
                },
                "display_id": display_id_property(),
            })),
            &["package"],
        ),
        tool(
            "force_stop",
            "Force-stop an app with `am force-stop`.",
            json!({
                "package": {"type": "string", "description": "Android package name."},
            }),
            &["package"],
        ),
        tool(
            "uninstall_app",
            "Uninstall a package over the Shizuku shell. Protected packages \
             (Mesa itself, Shizuku/Shevery, `com.android.*`, `android`) are \
             refused in Rust before any shell command runs.",
            json!({
                "package": {"type": "string", "description": "Android package name."},
            }),
            &["package"],
        ),
        tool(
            "list_packages",
            "List installed packages, optionally filtered by a case-insensitive substring.",
            json!({
                "filter": {
                    "type": "string",
                    "description": "Optional case-insensitive package substring.",
                }
            }),
            &[],
        ),
        tool(
            "watch_logs",
            "Read the app's logcat tail plus its own crashes (Rust panics, WebView errors, stack traces).",
            json!({
                "package": {"type": "string", "description": "Android package name."},
                "lines": {
                    "type": "integer",
                    "minimum": 1,
                    "maximum": 2000,
                    "description": "Lines of the log of each process, and of the crashes (default 200, max 2000).",
                },
                "crash_only": {
                    "type": "boolean",
                    "description": "Only the crashes.",
                },
            }),
            &["package"],
        ),
        tool(
            "measure_smoothness",
            "Tell how smoothly the app in front moves: pictures a second, how many came late, \
             how long it stood still, and whether the phone is hot. Open the app first. It only \
             counts while something moves; to play meanwhile, give `smoothness` to run_actions.",
            json!({
                "package": {"type": "string", "description": "Android package name."},
                "seconds": {
                    "type": "integer",
                    "minimum": 2,
                    "maximum": smooth::MOST_SECONDS,
                    "description": "How long to measure (default 10).",
                },
            }),
            &["package"],
        ),
    ]
}

/// See (UI tree and vision) tools.
pub(super) fn vision_tool_specs() -> Vec<ToolSpec> {
    vec![
        tool(
            "ui_snapshot",
            "Dump the current window hierarchy as numbered elements [e1], [e2], ... with \
             center coordinates: clickable controls plus visible text labels (marked \
             'text'; WebView/Compose UIs expose their controls this way). tap(ref_id) \
             hits the center.",
            json!({}),
            &[],
        ),
        tool(
            "screenshot",
            "Capture the screen as a compact JPEG (base64 image plus staged file path). \
             The result states the real screen size and the image-to-tap scale.",
            json!({
                "max_width": {
                    "type": "integer",
                    "minimum": 240,
                    "maximum": 1440,
                    "description": "Downscale width in pixels (default 720).",
                },
                "quality": {
                    "type": "integer",
                    "minimum": 40,
                    "maximum": 90,
                    "description": "JPEG quality 40..=90 (default 72, clamped).",
                },
                "high_res": {
                    "type": "boolean",
                    "description": "Capture at max_width=1440 for finer detail.",
                },
                "grid": {
                    "type": "boolean",
                    "description": "Overlay a coordinate grid labelled in device pixels \
                                    (every 100 px, 200 on very wide screens) for precise \
                                    x/y targeting without from_screenshot.",
                },
                "display_id": display_id_property(),
            }),
            &[],
        ),
        tool(
            "wait_for_stable",
            "Wait until the screen stops changing (animations, syncs, image loads): \
             compares small screen captures every interval_ms until two in a row \
             match, or timeout_sec passes (reported, not an error).",
            with_screenshot_after(json!({
                "timeout_sec": {
                    "type": "integer",
                    "minimum": 1,
                    "maximum": 30,
                    "description": "Seconds to keep checking (default 5).",
                },
                "interval_ms": {
                    "type": "integer",
                    "minimum": 100,
                    "maximum": 2000,
                    "description": "Pause between captures (default 400).",
                },
                "display_id": display_id_property(),
            })),
            &[],
        ),
        tool(
            "capture_burst",
            "Record the screen for duration_sec at fps (0.5..=24.0), optionally firing \
             a trigger_action ~150ms in, and attach the result as timestamped 2x2 JPEG \
             contact sheets (layout=grid, default) or individual frames \
             (layout=individual). Near-identical static frames are deduplicated and \
             their timestamps reported.",
            json!({
                "duration_sec": {
                    "type": "number",
                    "minimum": 0.5,
                    "maximum": 6.0,
                    "description": "Burst length in seconds (default 1.0, clamped 0.5..=6.0).",
                },
                "fps": {
                    "type": "number",
                    "minimum": 0.5,
                    "maximum": 24.0,
                    "description": "Frames per second (default 2.0, clamped 0.5..=24.0).",
                },
                "layout": {
                    "type": "string",
                    "enum": ["grid", "individual"],
                    "description": "grid (default): 2x2 contact sheets; individual: one JPEG per kept frame.",
                },
                "max_width": {
                    "type": "integer",
                    "minimum": 240,
                    "maximum": 1440,
                    "description": "Frame downscale width in pixels (default 720).",
                },
                "trigger_action": {
                    "type": "object",
                    "description": "Optional gesture fired ~150ms after recording starts: \
                                    {\"tap\":{\"ref_id\":\"e1\"}} or {\"tap\":{\"x\":1,\"y\":2}}, \
                                    {\"swipe\":{\"x1\":0,\"y1\":0,\"x2\":10,\"y2\":10}}, or \
                                    {\"press_key\":\"BACK\"}.",
                },
            }),
            &[],
        ),
    ]
}

/// Optional act+verify properties shared by every input tool.
fn with_screenshot_after(mut properties: Value) -> Value {
    properties["screenshot_after"] = json!({
        "type": "boolean",
        "description": "Wait settle_ms after the action, then return a screenshot \
                        (honours max_width / quality / grid; saves a separate \
                        screenshot call).",
    });
    properties["snapshot_after"] = json!({
        "type": "boolean",
        "description": "Wait settle_ms after the action, then return a fresh ui_snapshot \
                        (new refs; saves a separate ui_snapshot call).",
    });
    properties["verify_after"] = json!({
        "type": "string",
        "enum": ["diff"],
        "description": "\"diff\": compare a small before/after capture and report the \
                        percentage the screen changed as text (no image attached).",
    });
    properties["max_width"] = json!({
        "type": "integer",
        "minimum": 240,
        "maximum": 1440,
        "description": "Downscale width for the screenshot_after image (default 720).",
    });
    properties["quality"] = json!({
        "type": "integer",
        "minimum": 40,
        "maximum": 90,
        "description": "JPEG quality for the screenshot_after image (default 72, clamped).",
    });
    properties["grid"] = json!({
        "type": "boolean",
        "description": "Overlay a device-pixel coordinate grid on the screenshot_after image.",
    });
    properties["settle_ms"] = json!({
        "type": "integer",
        "minimum": 0,
        "maximum": MAX_SETTLE_MS,
        "description": "Delay before screenshot_after captures (default 800).",
    });
    properties
}

/// Shared `from_screenshot` flag for coordinate-taking tools.
fn from_screenshot_property() -> Value {
    json!({
        "type": "boolean",
        "description": "Coordinates are pixels of the latest screenshot image; Mesa \
                        scales them to device pixels.",
    })
}

/// Shared ref/x/y target for `tap` and `long_press`.
fn point_target_properties() -> Value {
    json!({
        "ref_id": {
            "type": "string",
            "description": "Element reference from the latest ui_snapshot, for example e3.",
        },
        "text": {
            "type": "string",
            "description": "Visible label, content-desc or resource-id to target; Mesa \
                            reads the current UI and taps the first match (no prior \
                            ui_snapshot needed).",
        },
        "x": {"type": "integer", "description": "X in device pixels (see from_screenshot)."},
        "y": {"type": "integer", "description": "Y in device pixels (see from_screenshot)."},
        "from_screenshot": from_screenshot_property(),
        "display_id": display_id_property(),
    })
}

/// Control (input) tools.
pub(super) fn input_tool_specs() -> Vec<ToolSpec> {
    let mut long_press = point_target_properties();
    long_press["duration_ms"] = json!({
        "type": "integer",
        "minimum": 300,
        "maximum": 5000,
        "description": "Hold time in milliseconds (default 700).",
    });
    vec![
        tool(
            "tap",
            "Tap by snapshot ref_id (center of its bounds), by visible text, or by x/y. \
             ui_snapshot refs and text are most reliable; x/y read off a screenshot need \
             from_screenshot=true.",
            with_screenshot_after(point_target_properties()),
            &[],
        ),
        tool(
            "long_press",
            "Long-press (touch and hold) by snapshot ref_id, text or x/y, e.g. for context \
             menus, drag handles or selection.",
            with_screenshot_after(long_press),
            &[],
        ),
        tool(
            "swipe",
            "Swipe in a straight line between two points (scrolls, drawers, dismissals). \
             Start horizontal swipes at least ~60 px from the left/right edge, or \
             gesture navigation treats them as Back. For curves or drawing use draw_path.",
            with_screenshot_after(json!({
                "x1": {"type": "integer"},
                "y1": {"type": "integer"},
                "x2": {"type": "integer"},
                "y2": {"type": "integer"},
                "duration_ms": {
                    "type": "integer",
                    "minimum": 1,
                    "maximum": 10000,
                    "description": "Gesture duration in milliseconds.",
                },
                "from_screenshot": from_screenshot_property(),
                "display_id": display_id_property(),
            })),
            &["x1", "y1", "x2", "y2"],
        ),
        tool(
            "show_text",
            "Show a phrase in large colorful letters over the current phone screen, e.g. \
             words for the user to say aloud. Touches pass through and focus stays put. \
             Replaces the previous phrase. Clears on timeout, Pilot stop, end of turn or \
             empty text. Main display only.",
            json!({
                "text": {"type": "string", "maxLength": prompt::MAX_CHARS, "description": "Up to four lines of plain text."},
                "duration_sec": {"type": "integer", "minimum": 1, "maximum": prompt::MAX_SECONDS, "default": prompt::DEFAULT_SECONDS},
                "position": {"type": "string", "enum": ["top", "center", "bottom"], "default": "top"},
            }),
            &["text"],
        ),
        tool(
            "type_text",
            "Type text; optionally focuses a ref_id first and clears the field. Printable \
             ASCII (spaces and newlines too) is typed directly; Unicode/Arabic/Kurdish goes \
             through the clipboard + PASTE and fails loudly if the clipboard cannot be set \
             (stale clipboard contents are never pasted).",
            with_screenshot_after(json!({
                "text": {
                    "type": "string",
                    "description": "Exact text to enter (may be empty with clear_first).",
                },
                "ref_id": {
                    "type": "string",
                    "description": "Optional input field reference from ui_snapshot.",
                },
                "clear_first": {
                    "type": "boolean",
                    "description": "Empty the focused field before typing (MOVE_END, then \
                                    DEL / FORWARD_DEL clear_chars times).",
                },
                "clear_chars": {
                    "type": "integer",
                    "minimum": 1,
                    "maximum": 1000,
                    "description": "Characters clear_first removes each way (default 100).",
                },
                "display_id": display_id_property(),
            })),
            &["text"],
        ),
        tool(
            "press_key",
            "Press an Android key (optionally repeated): navigation, editing \
             (MOVE_HOME/MOVE_END/DEL/FORWARD_DEL, SELECT_ALL, CUT/COPY/PASTE) or DPAD keys. \
             To close a popover or palette press BACK (or its toolbar button) instead of \
             tapping into content.",
            with_screenshot_after(json!({
                "key": {"type": "string", "description": input::ACCEPTED_KEYS},
                "repeat": {
                    "type": "integer",
                    "minimum": 1,
                    "maximum": input::MAX_KEY_REPEAT,
                    "description": "Press the key this many times in one call (default 1).",
                },
                "display_id": display_id_property(),
            })),
            &["key"],
        ),
        tool(
            "draw_path",
            "Draw with the finger on a canvas. For a picture give `svg`, a small SVG with \
             plain numbers (path, circle, ellipse, line, polyline, polygon, rect; outlines \
             only, no transform) or only the data of a path, in any units, and `box`, the \
             free place on the screen. Mesa scales the whole drawing into the box, so you do \
             not work out positions. Send the whole picture in one call: it takes a few \
             seconds. For exact places on the screen (signatures, single curves) give \
             `strokes` instead, up to 100 with 400 points each. \
             A stroke may also be a shape object the server samples into points: \
             {\"circle\":{\"cx\":..,\"cy\":..,\"r\":..}}, \
             {\"ellipse\":{\"cx\":..,\"cy\":..,\"rx\":..,\"ry\":..}}, \
             {\"arc\":{\"cx\":..,\"cy\":..,\"r\":..,\"start\":0,\"end\":90}}, \
             {\"rect\":{\"x\":..,\"y\":..,\"w\":..,\"h\":..}}, \
             {\"line\":{\"x1\":..,\"y1\":..,\"x2\":..,\"y2\":..}}, \
             {\"polyline\":{\"points\":[[x,y],...]}} or \
             {\"bezier\":{\"points\":[[x,y],[x,y],[x,y]]}} (optional \"steps\").",
            with_screenshot_after(json!({
                "svg": {
                    "type": "string",
                    "description": "A small SVG, or the d of one path, e.g. \
                                    \"M0 0L5 -8L10 0C20 5 20 20 5 20Z\". Needs box.",
                },
                "box": {
                    "type": "array",
                    "description": "[x, y, width, height] on the screen. The svg is drawn as \
                                    large as it fits, in the middle.",
                    "items": {"type": "number"},
                    "minItems": 4,
                    "maxItems": 4,
                },
                "speed": {
                    "type": "number",
                    "description": "Pixels per millisecond (default 4). Lower it when an app \
                                    leaves gaps.",
                },
                "strokes": {
                    "type": "array",
                    "description": "List of strokes; each stroke is a list of [x, y] points \
                                    or one shape object (circle, ellipse, arc, rect, line, \
                                    polyline, bezier).",
                    "items": {
                        "type": ["array", "object"],
                        "description": "One stroke: [[x, y], ...] or \
                                        {\"circle\":{\"cx\":..,\"cy\":..,\"r\":..}} etc.",
                    },
                },
                "points": {
                    "type": "array",
                    "description": "Shorthand for a single stroke: [[x, y], ...].",
                    "items": {
                        "type": "array",
                        "items": {"type": "number"},
                        "minItems": 2,
                        "maxItems": 2,
                    },
                },
                "from_screenshot": from_screenshot_property(),
                "display_id": display_id_property(),
            })),
            &[],
        ),
        tool(
            "run_actions",
            "Do a whole task in one call: up to 60 actions in order, stopping at the first \
             failure and then showing the screen. Each item is {\"launch_app\":\"package\"}, \
             {\"wait_for\":\"label\"} (up to 5 s, or {\"text_or_id\":\"label\",\"timeout_sec\":20}), \
             {\"tap\":{...}} (with \"text\" it waits up to 4 s for that label), \
             {\"long_press\":{...}}, \
             {\"swipe\":{...}}, {\"draw_path\":{...} or [[x,y],...]}, \
             {\"show_text\":\"Open Calculator\" or {...}}, \
             {\"type_text\":{...} or \"text\"}, {\"press_key\":\"BACK\" or {...}} or \
             {\"wait\":ms}, using the same arguments as the single tools. display_id and \
             from_screenshot set here apply to every action; screenshot_after / \
             snapshot_after verify once at the end. For local visual reactions use \
             {\"react\":{\"package\":\"com.example.app\",\"timeout_ms\":2000,\"rules\":[{\"area\":[0,0,500,500],\"rgb\":[255,80,20],\"tolerance\":30,\"min_percent\":10,\"swipe\":[500,700,500,300,95]}]}}. \
             With Shizuku, the first matching rule sends one gesture. Timeout or app mismatch stops the batch.",
            with_screenshot_after(json!({
                "actions": {
                    "type": "array",
                    "minItems": 1,
                    "maxItems": 60,
                    "items": {"type": "object"},
                    "description": "Ordered one-key action objects. react watches 1..8 rules for 1..10000 ms. All react coordinates are thousandths of the display, independent of from_screenshot. area is [left,top,right,bottom] (exclusive end up to 1000). rgb is 0..255, tolerance 0..100 per channel, min_percent 1..100. Give each rule tap:[x,y] or swipe:[x1,y1,x2,y2,ms] (points 0..999, duration 20..500 ms).",
                },
                "from_screenshot": from_screenshot_property(),
                "display_id": display_id_property(),
                "smoothness": {
                    "type": "string",
                    "description": "Package of the app that is played. Also tells how \
                                    smoothly it moved meanwhile.",
                },
            })),
            &["actions"],
        ),
    ]
}

/// Navigation/activity tools.
pub(super) fn nav_tool_specs() -> Vec<ToolSpec> {
    vec![
        tool(
            "get_current_activity",
            "Report the currently resumed/top Android activity (package/component).",
            json!({}),
            &[],
        ),
        tool(
            "wait_for_ui",
            "Poll the UI hierarchy until an element with the given text, content-desc, \
             resource-id or ref_id appears; returns the matched element line, or a \
             screenshot when it does not come.",
            json!({
                "text_or_id": {
                    "type": "string",
                    "description": "Label text, resource-id or snapshot ref (e.g. e3) to wait for.",
                },
                "timeout_sec": {
                    "type": "integer",
                    "minimum": 1,
                    "maximum": 30,
                    "description": "Seconds to keep polling (default 5, clamped 1..=30). More for a page that loads slowly.",
                }
            }),
            &["text_or_id"],
        ),
        tool(
            "return_to_mesa",
            "Bring Mesa back to the foreground after controlling another app.",
            json!({}),
            &[],
        ),
    ]
}

/// Pilot tools that only observe the device.
///
/// Anything that taps, types, launches, installs or runs a command changes
/// device state and must stay gated, so read-only turns never see it.
pub const READ_ONLY_TOOL_NAMES: &[&str] = &[
    "ui_snapshot",
    "screenshot",
    "capture_burst",
    "wait_for_stable",
    "get_current_activity",
    "wait_for_ui",
    "list_packages",
    "watch_logs",
    "measure_smoothness",
];

/// Whether a Pilot tool only inspects the device.
pub fn is_read_only_tool(name: &str) -> bool {
    READ_ONLY_TOOL_NAMES.contains(&name)
}

/// Every first-party tool contract, in registration order.
pub fn builtin_tool_specs() -> Vec<ToolSpec> {
    let mut specs = app_tool_specs();
    specs.extend(vision_tool_specs());
    specs.extend(input_tool_specs());
    specs.extend(nav_tool_specs());
    specs.extend(ci_tools::ci_tool_specs());
    specs
}
