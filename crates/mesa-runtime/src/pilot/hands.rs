//! Mesa's hands and eyes on the phone.
//!
//! Two helpers can control the phone directly, and both understand the same short
//! commands (`TREE`, `TAP`, `SET_TEXT`, ...):
//! - the Shizuku driver ([`super::driver`]), used whenever it is running;
//! - Mesa's accessibility service ([`super::a11y`]), used when Shizuku is not.
//!
//! [`PilotService::hands`] picks one. Callers never need to know which.

use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use base64::{engine::general_purpose::STANDARD, Engine as _};
use mesa_core::assistant::stroke::Stroke;
use serde::Deserialize;

use super::a11y;
use super::changes::ScreenChanges;
use super::driver::DriverClient;
use super::ui_tree::{self, UiElement};
use super::PilotService;
use crate::assistant::lens::page::Page;

/// Why a command did not work. The difference decides whether it may be repeated.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HandsError {
    /// Nothing reached the phone.
    NotSent(String),
    /// The phone answered that it could not do it.
    Refused(String),
    /// The user does not want Mesa to look or touch in this app.
    Locked(String),
    /// It was sent, but no answer came. It may have worked, so it must never be
    /// repeated: a second tap could send, buy or delete something.
    Unanswered(String),
}

impl HandsError {
    /// Whether doing the same thing another way is safe.
    pub fn may_retry(&self) -> bool {
        !matches!(self, Self::Unanswered(_) | Self::Locked(_))
    }
}

impl fmt::Display for HandsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotSent(reason) | Self::Refused(reason) => f.write_str(reason),
            Self::Locked(app) => {
                write!(f, "{app} is locked. Mesa does not look, tap or type in it.")
            }
            Self::Unanswered(reason) => write!(f, "{reason}; it may still have worked"),
        }
    }
}

/// What a command may take on top of the usual wait for an answer: the finger is down for
/// the whole of `SWIPE x1 y1 x2 y2 <ms> <display>` and `TRACE <ms> <display> x y x y ...`,
/// and `SET_TEXT` waits until a busy app has opened its text box.
pub(super) fn extra_time(command: &str) -> Duration {
    let mut parts = command.split(' ');
    let ms = match parts.next() {
        Some("SWIPE") => parts.nth(4),
        Some("TRACE") => parts.next(),
        Some("SET_TEXT") => Some("4000"),
        _ => None,
    };
    Duration::from_millis(ms.and_then(|ms| ms.parse().ok()).unwrap_or(0))
}

/// Everything visible at one moment.
#[derive(Debug, Clone, Default)]
pub struct Screen {
    /// `package/activity`, or only the package when the activity is not known.
    pub activity: String,
    pub width: i32,
    pub height: i32,
    /// Only a hint in a bubble can be read, because it covers the page.
    pub tip: bool,
    pub elements: Vec<UiElement>,
}

/// One screenshot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Frame {
    pub width: u32,
    pub height: u32,
    pub jpeg: Vec<u8>,
}

enum Helper {
    Driver(Arc<DriverClient>),
    Service,
}

/// A direct connection to the phone's screen, touch and keyboard.
pub struct Hands<'p> {
    pilot: &'p PilotService,
    helper: Helper,
}

impl PilotService {
    /// How Mesa can touch the screen now, for the user. Empty when it cannot.
    pub fn control_name(&self) -> &'static str {
        if self.status().state == super::ShizukuState::Connected {
            "Shizuku"
        } else if a11y::is_enabled() {
            "Accessibility"
        } else {
            ""
        }
    }

    /// The fastest way to control the phone right now, if there is a direct one.
    pub fn hands(&self) -> Option<Hands<'_>> {
        let driver = self.driver();
        let helper = if driver.is_connected() {
            Helper::Driver(driver)
        } else {
            // It may have been stopped by Android. Bring it back for the next step.
            driver.revive();
            if !a11y::is_enabled() {
                return None;
            }
            Helper::Service
        };
        Some(Hands {
            pilot: self,
            helper,
        })
    }

    /// Read the screen directly. `None` without a direct helper, and then only a
    /// `uiautomator dump` can tell. While the driver runs, such a dump always fails.
    pub async fn read_screen(&self) -> Option<Screen> {
        self.hands()?
            .screen(None)
            .await
            .ok()
            .filter(|screen| !screen.elements.is_empty())
    }

    /// Like [`Self::hands`], for a display other than the phone's own.
    pub fn hands_on(&self, display: Option<u32>) -> Option<Hands<'_>> {
        self.hands()
            .filter(|hands| display.is_none() || hands.has_shizuku())
    }
}

impl Hands<'_> {
    /// Whether these hands work through Shizuku, and so have a shell beside them.
    pub fn has_shizuku(&self) -> bool {
        matches!(self.helper, Helper::Driver(_))
    }

    /// Reports of what changes on the screen.
    pub fn changes(&self) -> &ScreenChanges {
        match &self.helper {
            Helper::Driver(driver) => driver.changes(),
            Helper::Service => a11y::changes(),
        }
    }

    async fn ask(&self, line: String) -> Result<String, HandsError> {
        let reply = match &self.helper {
            Helper::Driver(driver) => driver.ask(line).await?,
            Helper::Service => a11y::ask(self.pilot, &line).await?,
        };
        match reply.strip_prefix("ERR ") {
            Some(reason) => Err(self.pilot.locks.refused(reason)),
            None => Ok(reply),
        }
    }

    async fn act(&self, line: String) -> Result<(), HandsError> {
        self.ask(line).await.map(|_| ())
    }

    /// The name of a locked app that can be seen now.
    pub(super) async fn locked_in_front(
        &self,
        display: Option<u32>,
    ) -> Result<Option<String>, HandsError> {
        match self.ask(format!("FRONT {}", display.unwrap_or(0))).await {
            Ok(_) => Ok(None),
            Err(HandsError::Locked(name)) => Ok(Some(name)),
            Err(err) => Err(err),
        }
    }

    /// Whether no app is open on a second screen.
    pub async fn is_empty(&self, display: u32) -> bool {
        let front = self.ask(format!("FRONT {display}")).await;
        front.is_ok_and(|reply| reply == "OK none")
    }

    /// Read every visible control and label.
    pub async fn screen(&self, display: Option<u32>) -> Result<Screen, HandsError> {
        let reply = self.ask(format!("TREE {}", display.unwrap_or(0))).await?;
        let json = reply
            .strip_prefix("TREE ")
            .ok_or_else(|| HandsError::Refused("the screen could not be read".to_owned()))?;
        parse_screen(json).map_err(HandsError::Refused)
    }

    /// Read the words on the phone's own screen and where they are. `letters`: also where
    /// each letter is.
    pub async fn texts(&self, letters: bool) -> Result<Page, HandsError> {
        let reply = self.ask(format!("TEXT 0 {}", u8::from(letters))).await?;
        let json = reply
            .strip_prefix("TEXT ")
            .ok_or_else(|| HandsError::Refused("the screen could not be read".to_owned()))?;
        Page::parse(json).map_err(HandsError::Refused)
    }

    pub async fn tap(&self, x: i32, y: i32, display: Option<u32>) -> Result<(), HandsError> {
        self.act(format!("TAP {x} {y} {}", display.unwrap_or(0)))
            .await
    }

    pub async fn double_tap(&self, x: i32, y: i32, display: Option<u32>) -> Result<(), HandsError> {
        self.act(format!("DOUBLE_TAP {x} {y} {}", display.unwrap_or(0)))
            .await
    }

    /// Drag from one point to another. The same point twice is a long press.
    pub async fn swipe(
        &self,
        from: (i32, i32),
        to: (i32, i32),
        duration_ms: u32,
        display: Option<u32>,
    ) -> Result<(), HandsError> {
        self.act(format!(
            "SWIPE {} {} {} {} {duration_ms} {}",
            from.0,
            from.1,
            to.0,
            to.1,
            display.unwrap_or(0)
        ))
        .await
    }

    /// Go along a path with the finger down.
    pub async fn trace(&self, path: &[(i32, i32)], display: Option<u32>) -> Result<(), HandsError> {
        self.trace_in(Stroke::duration_ms(path), path, display)
            .await
    }

    /// Like [`Self::trace`], in this many milliseconds.
    pub async fn trace_in(
        &self,
        ms: u32,
        path: &[(i32, i32)],
        display: Option<u32>,
    ) -> Result<(), HandsError> {
        let mut line = format!("TRACE {ms} {}", display.unwrap_or(0));
        for (x, y) in path {
            line.push_str(&format!(" {x} {y}"));
        }
        self.act(line).await
    }

    /// Press one Android key code.
    pub async fn key(&self, code: u32, display: Option<u32>) -> Result<(), HandsError> {
        self.act(format!("KEY {code} {}", display.unwrap_or(0)))
            .await
    }

    /// Put text in the box that has the cursor. Any language works.
    pub async fn set_text(&self, text: &str, display: Option<u32>) -> Result<(), HandsError> {
        self.act(format!(
            "SET_TEXT {} {}",
            STANDARD.encode(text),
            display.unwrap_or(0)
        ))
        .await
    }

    /// Open an app. `None` when these hands leave that to the Shizuku shell.
    pub async fn open_app(&self, package: &str) -> Option<Result<(), HandsError>> {
        if self.has_shizuku() {
            return None;
        }
        Some(self.act(format!("OPEN {package}")).await)
    }

    /// Start an already validated intent. `None` as for [`Self::open_app`].
    pub async fn start(&self, action: &str, data: Option<&str>) -> Option<Result<(), HandsError>> {
        if self.has_shizuku() {
            return None;
        }
        let data = STANDARD.encode(data.unwrap_or_default());
        Some(self.act(format!("INTENT {action} {data}")).await)
    }

    /// Take a screenshot whose longer side is at most `max_edge` pixels.
    pub async fn frame(
        &self,
        max_edge: u32,
        quality: u8,
        display: Option<u32>,
    ) -> Result<Frame, HandsError> {
        let line = format!("FRAME {max_edge} {quality} {}", display.unwrap_or(0));
        if let Helper::Driver(driver) = &self.helper {
            return driver.frame(line).await.map_err(|err| match err {
                HandsError::Refused(reason) => self.pilot.locks.refused(&reason),
                err => err,
            });
        }
        let reply = self.ask(line).await?;
        parse_text_frame(&reply)
            .ok_or_else(|| HandsError::Refused("the screenshot could not be read".to_owned()))
    }
}

/// `FRAME <width> <height> <base64 JPEG>`, as the accessibility service sends it.
fn parse_text_frame(reply: &str) -> Option<Frame> {
    let mut parts = reply.strip_prefix("FRAME ")?.splitn(3, ' ');
    Some(Frame {
        width: parts.next()?.parse().ok()?,
        height: parts.next()?.parse().ok()?,
        jpeg: STANDARD.decode(parts.next()?.trim()).ok()?,
    })
}

#[derive(Deserialize)]
struct RawScreen {
    #[serde(default)]
    pkg: String,
    #[serde(default)]
    act: String,
    #[serde(default)]
    w: i32,
    #[serde(default)]
    h: i32,
    #[serde(default)]
    tip: bool,
    #[serde(default)]
    nodes: Vec<RawNode>,
}

#[derive(Deserialize)]
struct RawNode {
    #[serde(default)]
    t: String,
    #[serde(default)]
    d: String,
    #[serde(default)]
    r: String,
    #[serde(default)]
    c: String,
    #[serde(default)]
    b: [i32; 4],
    #[serde(default)]
    cl: bool,
    #[serde(default)]
    lc: bool,
    #[serde(default)]
    sc: bool,
    #[serde(default)]
    fo: bool,
    #[serde(default = "enabled")]
    en: bool,
    #[serde(default)]
    ck: bool,
    #[serde(default)]
    ch: bool,
    #[serde(default)]
    se: bool,
    #[serde(default)]
    fc: bool,
    #[serde(default)]
    pw: bool,
    #[serde(default)]
    hi: bool,
    #[serde(default)]
    p: Option<i32>,
}

fn enabled() -> bool {
    true
}

fn parse_screen(json: &str) -> Result<Screen, String> {
    let raw: RawScreen =
        serde_json::from_str(json).map_err(|err| format!("unreadable screen: {err}"))?;
    let has_tree = raw.nodes.iter().any(|node| node.p.is_some());
    let mut parents = Vec::with_capacity(if has_tree { raw.nodes.len() } else { 0 });
    let elements = raw
        .nodes
        .into_iter()
        .map(|node| {
            if has_tree {
                parents.push(node.p.and_then(|idx| usize::try_from(idx).ok()));
            }
            UiElement {
                ref_id: String::new(),
                text: node.t,
                content_desc: node.d,
                resource_id: node.r,
                class_name: node.c,
                clickable: node.cl,
                long_clickable: node.lc,
                scrollable: node.sc,
                focusable: node.fo,
                enabled: node.en,
                checkable: node.ck,
                checked: node.ch,
                selected: node.se,
                focused: node.fc,
                password: node.pw,
                shows_hint: node.hi,
                bounds: (node.b[0], node.b[1], node.b[2], node.b[3]),
            }
        })
        .collect();
    let activity = if raw.act.trim().is_empty() {
        raw.pkg
    } else {
        raw.act
    };
    Ok(Screen {
        activity,
        width: raw.w,
        height: raw.h,
        tip: raw.tip,
        elements: ui_tree::filter_and_number_elements_with_parents(
            elements,
            has_tree.then_some(parents),
            raw.w,
            raw.h,
        ),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_long_touch_may_take_its_time() {
        assert_eq!(extra_time("SWIPE 1 2 3 4 900 0").as_millis(), 900);
        assert_eq!(extra_time("TRACE 1500 0 1 2 3 4").as_millis(), 1500);
        assert_eq!(extra_time("TAP 1 2 0").as_millis(), 0);
    }

    #[test]
    fn a_screen_is_read_and_numbered() {
        let json = r#"{
            "v": 42, "pkg": "com.example.app", "act": "com.example.app/.Home",
            "w": 1080, "h": 2400,
            "nodes": [
                {"t":"Search","c":"android.widget.EditText","b":[40,100,1040,220],"cl":true,"fo":true,"en":true,"fc":true},
                {"t":"Offscreen","c":"android.widget.Button","b":[0,2600,100,2700],"cl":true,"en":true},
                {"t":"Send","d":"Send message","c":"android.widget.Button","b":[900,2100,1060,2220],"cl":true}
            ]
        }"#;
        let screen = parse_screen(json).expect("screen");
        assert_eq!(screen.activity, "com.example.app/.Home");
        assert_eq!((screen.width, screen.height), (1080, 2400));
        let refs: Vec<_> = screen
            .elements
            .iter()
            .map(|el| (el.ref_id.as_str(), el.text.as_str()))
            .collect();
        assert_eq!(refs, [("e1", "Search"), ("e2", "Send")]);
        assert!(screen.elements[0].focused);
        assert!(screen.elements[1].enabled);
    }

    #[test]
    fn the_package_stands_in_for_an_unknown_activity() {
        let screen = parse_screen(r#"{"pkg":"com.app","act":""}"#).expect("screen");
        assert_eq!(screen.activity, "com.app");
    }

    #[test]
    fn driver_parent_indices_keep_floating_buttons_separate_from_list_rows() {
        let json = r#"{
            "v": 7, "pkg": "com.hihonor.notepad", "act": "com.hihonor.notepad/.NotePadActivity",
            "w": 1280, "h": 2800,
            "nodes": [
                {"p":-1,"c":"android.widget.FrameLayout","b":[40,2500,1240,2744],"cl":true,"en":true},
                {"p":0,"t":"Old note","c":"android.widget.TextView","b":[80,2530,800,2600],"en":true},
                {"p":-1,"d":"More","c":"android.widget.ImageView","b":[360,2540,480,2700],"en":true},
                {"p":-1,"d":"Typed note","c":"android.widget.ImageView","b":[540,2520,740,2720],"en":true},
                {"p":-1,"d":"Recordings","c":"android.widget.ImageView","b":[800,2540,920,2700],"en":true}
            ]
        }"#;
        let screen = parse_screen(json).expect("screen");
        let labels: Vec<&str> = screen.elements.iter().map(|el| el.label()).collect();
        assert_eq!(labels, ["Old note", "More", "Typed note", "Recordings"]);
    }

    #[test]
    fn a_text_frame_is_decoded() {
        let reply = format!("FRAME 540 1200 {}", STANDARD.encode(b"\xff\xd8\xff\xd9"));
        let frame = parse_text_frame(&reply).expect("frame");
        assert_eq!((frame.width, frame.height), (540, 1200));
        assert_eq!(frame.jpeg, b"\xff\xd8\xff\xd9");
        assert!(parse_text_frame("FRAME 540 oops").is_none());
    }

    #[test]
    fn only_an_unanswered_command_must_not_be_repeated() {
        assert!(HandsError::NotSent(String::new()).may_retry());
        assert!(HandsError::Refused(String::new()).may_retry());
        assert!(!HandsError::Unanswered(String::new()).may_retry());
    }
}
