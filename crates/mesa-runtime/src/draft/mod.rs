//! Draft UI: draws the app of a project from its code, on a thread of its own.
//!
//! The drawing follows the files: when one is saved, the page is drawn again where it was.

pub mod words;

use std::path::PathBuf;
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};
use std::time::{Duration, Instant};

use mesa_core::now_ms;
use mesa_draw::{App, Piece};
use mesa_proto::{DraftLook, DraftPage, DraftPhone, DraftView, NoDraft};
use tokio::sync::oneshot;

/// How often to look whether a file has changed.
const LOOK: Duration = Duration::from_millis(400);

/// A page that is on its way out is still there for so long.
const SOON_MS: u64 = 500;

enum Ask {
    Touch { numbers: Vec<usize>, value: String },
    Back,
    See(Vec<String>),
    Code(oneshot::Sender<Vec<Piece>>),
}

/// Whether a drawing would show something. It reads all of the code, on a thread of its own.
pub async fn can_draw(root: PathBuf, phone: DraftPhone) -> bool {
    let (tell, answer) = oneshot::channel();
    let thread = std::thread::Builder::new()
        .name("draft-look".to_owned())
        .stack_size(mesa_draw::STACK_BYTES);
    let started = thread.spawn(move || {
        let shows = App::open(&root).is_ok_and(|mut app| {
            app.set_phone(phone.dark, (f64::from(phone.wide), f64::from(phone.high)));
            has_words(&app.page())
        });
        let _ = tell.send(shows);
    });
    started.is_ok() && answer.await.unwrap_or(false)
}

/// Whether there is something to read on a page.
fn has_words(html: &str) -> bool {
    let texts = html.split('<').filter_map(|part| part.split_once('>'));
    let letters = texts.flat_map(|(_, text)| text.chars());
    letters.filter(|letter| letter.is_alphabetic()).count() > 2
}

/// An app that is being shown. It ends when this is dropped.
pub struct Drawing(Sender<Ask>);

impl Drawing {
    /// Draw the app in `root` and `tell` every new page.
    pub fn open(
        root: PathBuf,
        phone: DraftPhone,
        tell: impl Fn(DraftView) + Send + 'static,
    ) -> Self {
        let (ask, asks) = channel();
        let thread = std::thread::Builder::new()
            .name("draft".to_owned())
            .stack_size(mesa_draw::STACK_BYTES);
        let started = thread.spawn(move || {
            tell(DraftView::Reading);
            match App::open(&root) {
                Ok(app) => draw(app, phone, &asks, &tell),
                Err(_) => tell(DraftView::Nothing(NoDraft::Unknown)),
            }
        });
        if let Err(err) = started {
            log::error!("the drawing did not start: {err}");
        }
        Self(ask)
    }

    pub fn touch(&self, numbers: Vec<u32>, value: String) {
        let numbers = numbers.into_iter().map(|number| number as usize).collect();
        let _ = self.0.send(Ask::Touch { numbers, value });
    }

    /// Go back in the app. It says [`DraftView::Closed`] where there is no way back.
    pub fn back(&self) {
        let _ = self.0.send(Ask::Back);
    }

    /// Remember which lines of the code draw what can be seen now.
    pub fn see(&self, places: Vec<String>) {
        let _ = self.0.send(Ask::See(places));
    }

    /// The code of what can be seen now.
    pub async fn code(&self) -> Vec<Piece> {
        let (reply, code) = oneshot::channel();
        let _ = self.0.send(Ask::Code(reply));
        code.await.unwrap_or_default()
    }
}

fn draw(mut app: App, phone: DraftPhone, asks: &Receiver<Ask>, tell: &impl Fn(DraftView)) {
    app.set_phone(phone.dark, (f64::from(phone.wide), f64::from(phone.high)));
    let began = Instant::now();
    let mut looked = began;
    let mut shown = String::new();
    let mut seen = Vec::new();
    // Files that the reader does not understand from the start. The project builds with them, so
    // that is no mistake of the user's.
    let mut known: Vec<String> = app.unclear.iter().map(|one| one.path.clone()).collect();
    if !known.is_empty() {
        log::info!("the drawing is made without all of {}", known.join(", "));
    }
    // Something may look different now, and the styles too.
    let (mut stale, mut restyled) = (true, true);
    loop {
        app.set_time(began.elapsed().as_millis() as u64);
        app.set_clock(now_ms() as i64, i64::from(phone.ahead_min));
        if stale {
            let html = app.page();
            let calls = app.calls();
            restyled |= app.is_restyled();
            if restyled || html != shown || !calls.is_empty() {
                shown.clone_from(&html);
                let look = restyled.then(|| DraftLook {
                    styles: app.styles(),
                    scripts: app.scripts(),
                });
                let unclear = app.unclear.iter().filter(|one| !known.contains(&one.path));
                tell(DraftView::Page(DraftPage {
                    html,
                    calls,
                    look,
                    unclear: unclear
                        .map(|one| format!("{}:{} {}", one.path, one.line, one.why))
                        .collect(),
                }));
            }
            (stale, restyled) = (false, false);
        }
        let now = began.elapsed().as_millis() as u64;
        let due = app.next_due().map(|due| due.saturating_sub(now));
        let wait = due.map_or(LOOK, |ms| LOOK.min(Duration::from_millis(ms)));
        match asks.recv_timeout(wait) {
            Ok(Ask::Touch { numbers, value }) => {
                app.set_time(began.elapsed().as_millis() as u64);
                app.act(&numbers, &value);
                stale = true;
            }
            Ok(Ask::Back) => {
                app.set_time(began.elapsed().as_millis() as u64);
                // An app that has nothing left to go back to does nothing, or ends itself.
                let did = app.go_back();
                let moves = app.next_due().is_some_and(|due| due < now + SOON_MS);
                if did && (moves || app.page() != shown) {
                    stale = true;
                } else {
                    tell(DraftView::Closed);
                }
            }
            Ok(Ask::See(places)) => seen = places,
            Ok(Ask::Code(reply)) => {
                let _ = reply.send(app.code_of(&seen));
            }
            Err(RecvTimeoutError::Timeout) => {
                stale = due.is_some_and(|ms| ms <= wait.as_millis() as u64);
            }
            Err(RecvTimeoutError::Disconnected) => return,
        }
        if looked.elapsed() >= LOOK {
            looked = Instant::now();
            if app.refresh() {
                known.retain(|path| app.unclear.iter().any(|one| one.path == *path));
                (stale, restyled) = (true, true);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_page_without_words_shows_nothing() {
        assert!(has_words("<div class=\"a\"><b>Settings</b></div>"));
        assert!(!has_words("<div class=\"settings\"><b> 1 </b></div>") && !has_words(""));
    }
}
