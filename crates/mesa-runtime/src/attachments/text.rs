//! Files with words in them. A service cannot open a file on the phone, so the words go into
//! the message.

use std::fs;
use std::io::Read;

use super::{AttachmentKind, StagedAttachment};

/// The most of one file that goes to a service.
const MOST_BYTES: u64 = 120_000;

/// Whether these are the first bytes of a text.
fn looks_like_text(start: &[u8]) -> bool {
    let cut_letter = |err: std::str::Utf8Error| err.error_len().is_none();
    !start.is_empty()
        && !start.contains(&0)
        && std::str::from_utf8(start).map_or_else(cut_letter, |_| true)
}

/// The words of a staged file with its name above them, or `None` for a picture, a video or
/// anything else that is no text.
pub fn words_of(file: &StagedAttachment) -> Option<String> {
    if !matches!(file.kind, AttachmentKind::File | AttachmentKind::Page) {
        return None;
    }
    let mut bytes = Vec::new();
    let opened = fs::File::open(&file.local_path).ok()?;
    opened.take(MOST_BYTES).read_to_end(&mut bytes).ok()?;
    if !looks_like_text(&bytes) {
        return None;
    }
    let words = String::from_utf8_lossy(&bytes);
    let rest = if file.size_bytes > MOST_BYTES {
        "\n[The rest of the file is left out]"
    } else {
        ""
    };
    // A page or a note may hold such marks itself.
    let marks = if words.contains("```") { "````" } else { "```" };
    Some(format!(
        "Attached: {}\n{marks}\n{}{rest}\n{marks}",
        file.name,
        words.trim_end().trim_end_matches('\u{fffd}')
    ))
}

#[cfg(test)]
mod tests {
    use super::{looks_like_text, words_of};
    use crate::attachments::stage_bytes;

    #[test]
    fn words_reach_the_message_and_other_files_do_not() {
        let folder = tempfile::tempdir().expect("folder");
        let stage = |name: &str, mime: &str, bytes: &[u8]| {
            stage_bytes(folder.path(), name, mime.to_owned(), bytes.to_vec(), "a1").expect("staged")
        };
        let note = stage("plan.md", "text/markdown", "# Plan\nسڵاو\n".as_bytes());
        let words = words_of(&note).expect("a text");
        assert_eq!(words, "Attached: plan.md\n```\n# Plan\nسڵاو\n```");
        // Android often does not know what kind of file it is.
        let code = stage("main.rs", "application/octet-stream", b"fn main() {}");
        assert!(words_of(&code).is_some());
        assert!(words_of(&stage("a.pdf", "application/pdf", b"%PDF-1.7\0\x01")).is_none());
        assert!(words_of(&stage("a.png", "image/png", b"text")).is_none());
        let long = stage("long.txt", "text/plain", "é".repeat(90_000).as_bytes());
        let words = words_of(&long).expect("a text");
        assert!(words.contains("[The rest of the file is left out]"));
        assert!(!words.contains('\u{fffd}'));
    }

    #[test]
    fn a_letter_may_be_cut_at_the_end() {
        assert!(looks_like_text(&"é".as_bytes()[..1]));
        assert!(!looks_like_text(&[0xff, b'a', b'b']));
        assert!(!looks_like_text(b""));
    }
}
