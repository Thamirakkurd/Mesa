//! Mesa ribbon-M logo mark — an inline SVG modelled on the app icon.
//!
//! The mark is an isometric ribbon folded into an "M": a matte sage-green
//! left rib (#5C7A63 face, #4A6450 shaded interior), an ivory top chevron and
//! right rib (#EFEFEF face) and deep slate inner folds (#3A3E42) that
//! normally sit on the #202223 launcher tile. It carries no text and is
//! `aria-hidden`; the surrounding control owns the accessible label. Facet
//! fills are the CSS classes (`.logo-ivory` / `.logo-sage` / `.logo-fold`)
//! so the light theme can add a #2E3135 bevel and #E5E3DD outline on the
//! ivory faces and keep the mark crisp on #FAF9F6 — see mesa.css.

use dioxus::prelude::*;

/// Render the Mesa ribbon-M mark at `size` px (square viewBox).
#[component]
pub fn MesaLogoMark(size: u32) -> Element {
    rsx! {
        svg {
            class: "mesa-logo",
            width: "{size}",
            height: "{size}",
            view_box: "0 0 100 100",
            fill: "none",
            aria_hidden: "true",
            focusable: "false",
            // Sage left-rib top and front faces.
            path { class: "logo-sage", d: "M16 42 L28 33 L44 45 L32 54 Z" }
            path { class: "logo-sage", d: "M16 42 L32 54 L32 82 L16 70 Z" }
            // Ivory top chevron from the centre peak to the right rib.
            path { class: "logo-ivory", d: "M44 31 L58 21 L66 41 L52 51 Z" }
            path { class: "logo-ivory", d: "M66 41 L75 34 L84 49 L75 56 Z" }
            // Slate inner fold between the sage and ivory faces.
            path { class: "logo-fold", d: "M32 54 L44 45 L52 51 L52 72 L32 82 Z" }
            // Ivory right-rib front face.
            path { class: "logo-ivory", d: "M66 41 L84 49 L84 71 L66 63 Z" }
            // Slate centre fold dropping from the chevron underside.
            path { class: "logo-fold", d: "M52 51 L66 63 L66 74 L52 64 Z" }
            // Ivory right-rib side face closing the bottom edge.
            path { class: "logo-ivory", d: "M66 63 L84 71 L84 79 L66 74 Z" }
            // Slate underside of the right rib.
            path { class: "logo-fold", d: "M66 74 L84 79 L84 86 L66 83 Z" }
        }
    }
}
