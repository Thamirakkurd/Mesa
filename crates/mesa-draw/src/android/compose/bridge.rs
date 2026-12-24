//! What the older views take from here: the parts of Material, and a place on the page.

use super::super::modifier::{Mod, Tell};
use super::super::run::Run;
use super::super::value::{Args, Val};
use super::layout::Above;
use super::ui::{Kind, Ui};

impl Run {
    /// What a part of Material looks like, such as a switch.
    pub(crate) fn material_part(&mut self, name: &str, all: Vec<(&str, Val)>) -> Vec<Ui> {
        let all = all.into_iter();
        let args = Args {
            all: all
                .map(|(name, value)| (Some(name.into()), value))
                .collect(),
            ..Args::default()
        };
        self.ui.drawing = true;
        self.ui.out.push(Vec::new());
        if let Err(leave) = self.material(name, &args) {
            self.note(&leave, name);
        }
        self.ui.drawing = false;
        self.ui.out.pop().unwrap_or_default()
    }

    /// A page made of views, with the dialogs on top of it.
    pub(super) fn draw_views(&mut self, root: &Val) -> (Vec<Ui>, Vec<Above>) {
        // Views are made while they are drawn: the rows of a list.
        self.ui.drawing = false;
        let mut shown = Vec::new();
        match self.view_page(root) {
            Ok(page) => shown.extend(page),
            Err(leave) => self.note(&leave, "the screen"),
        }
        let mut above = Vec::new();
        for (at, dialog) in self.views.open.clone().into_iter().enumerate() {
            match self.dialog_page(&dialog) {
                Ok(Some((look, children))) => above.push(Above {
                    look,
                    children,
                    away: Some(touch("beside", vec![("dialog", dialog)])),
                    mark: None,
                }),
                Ok(None) => {}
                Err(leave) => self.note(&leave, &format!("dialog {at}")),
            }
        }
        (shown, above)
    }
}

/// Something that a view does when it is touched.
pub(crate) fn touch(what: &str, parts: Vec<(&'static str, Val)>) -> Val {
    let mut all = vec![("what", Val::text(what))];
    all.extend(parts);
    Val::thing("Touch", all)
}

pub(crate) fn click(what: Val) -> Mod {
    Mod::On("click", what, Tell::Nothing)
}

/// Words with their styles, already as markup.
pub(crate) fn words(html: String, css: String, most: Option<i64>, dots: bool) -> Ui {
    let kind = Kind::Words {
        html,
        css,
        most,
        dots,
        wraps: most != Some(1),
    };
    Ui::new(kind, Vec::new(), Vec::new())
}
