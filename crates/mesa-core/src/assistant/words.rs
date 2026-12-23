//! What the assistant is doing, in words for the user.

use super::clock::Clock;
use super::commands::{parse_command_line, AssistantCmd, CoordSpace};

/// Larger than any screen: only the words matter here.
const ROOM: i32 = 100_000;

/// One step as a short line such as "Press Search". Nothing for what is no action of its
/// own: waiting, looking, and what the assistant says.
pub fn in_words(step: &str) -> Option<String> {
    let cmd = parse_command_line(step, ROOM, ROOM, CoordSpace::Pixels).ok()??;
    Some(match cmd {
        AssistantCmd::Tap { .. } | AssistantCmd::TapElement { .. } => "Press a button".to_owned(),
        AssistantCmd::TapTarget { target } => format!("Press {}", short(&target)),
        AssistantCmd::DoubleTap { .. } => "Press twice".to_owned(),
        AssistantCmd::LongPress { .. } | AssistantCmd::LongPressElement { .. } => {
            "Hold a button".to_owned()
        }
        AssistantCmd::LongPressTarget { target, .. } => format!("Hold {}", short(&target)),
        AssistantCmd::Swipe { .. } => "Swipe".to_owned(),
        AssistantCmd::Scroll { dy, .. } if dy < 0 => "Scroll up".to_owned(),
        AssistantCmd::Scroll { dy, .. } if dy > 0 => "Scroll down".to_owned(),
        AssistantCmd::Scroll { .. } => "Scroll sideways".to_owned(),
        AssistantCmd::Stroke(_) => "Draw".to_owned(),
        AssistantCmd::TypeText { text } | AssistantCmd::TypeElement { text, .. } => {
            format!("Write “{}”", short(&text))
        }
        AssistantCmd::Search { text } => format!("Search for {}", short(&text)),
        AssistantCmd::PressKey { key } => key_in_words(&key),
        AssistantCmd::Open { target } => format!("Open {}", short(&target)),
        AssistantCmd::Intent { .. } => "Open a page of the phone".to_owned(),
        AssistantCmd::Clock(Clock::Alarm { hour, minute }) => {
            format!("Set an alarm for {hour}:{minute:02}")
        }
        AssistantCmd::Clock(Clock::Timer { .. }) => "Start a timer".to_owned(),
        AssistantCmd::Draw(_) => "Show you where".to_owned(),
        AssistantCmd::Wait { .. }
        | AssistantCmd::Inspect { .. }
        | AssistantCmd::Say { .. }
        | AssistantCmd::Done { .. } => return None,
    })
}

fn key_in_words(key: &str) -> String {
    match key {
        "BACK" => "Go back",
        "HOME" => "Go to the home screen",
        "RECENTS" | "APP_SWITCH" => "Show the open apps",
        "ENTER" => "Press Enter",
        "DEL" | "FORWARD_DEL" => "Delete a letter",
        "VOLUME_UP" => "Turn the volume up",
        "VOLUME_DOWN" => "Turn the volume down",
        "VOLUME_MUTE" => "Mute",
        "MEDIA_PLAY_PAUSE" | "MEDIA_PLAY" => "Play",
        "MEDIA_PAUSE" => "Pause the sound",
        "MEDIA_NEXT" => "Play the next one",
        "MEDIA_PREVIOUS" => "Play the one before",
        "NOTIFICATION" => "Open the notifications",
        "SLEEP" => "Lock the phone",
        "SYSRQ" => "Take a screenshot",
        _ => return format!("Press {}", super::commands::key_name(key)),
    }
    .to_owned()
}

/// The start of a long label. Some are whole paragraphs.
fn short(text: &str) -> String {
    const MOST: usize = 48;
    let text = text.trim();
    if text.chars().count() <= MOST {
        return text.to_owned();
    }
    let start: String = text.chars().take(MOST).collect();
    let end = start.rfind(' ').unwrap_or(start.len());
    format!("{}…", start[..end].trim_end_matches([',', '.', ' ', '-']))
}

#[cfg(test)]
mod tests {
    use super::in_words;

    #[test]
    fn steps_read_like_sentences() {
        for (step, words) in [
            ("open YouTube", "Open YouTube"),
            ("tap @\"Search\"", "Press Search"),
            (
                "search \"relaxing oud music\"",
                "Search for relaxing oud music",
            ),
            ("type \"on my way\"", "Write “on my way”"),
            ("key BACK", "Go back"),
            ("scroll 500 900 0 600", "Scroll down"),
            ("alarm 7:05", "Set an alarm for 7:05"),
            ("tap 10 20", "Press a button"),
        ] {
            assert_eq!(in_words(step).as_deref(), Some(words), "{step}");
        }
    }

    #[test]
    fn only_actions_are_shown() {
        for step in [
            "wait 300",
            "say hello",
            "done \"Opened.\"",
            "",
            "nonsense words",
        ] {
            assert_eq!(in_words(step), None, "{step}");
        }
    }

    #[test]
    fn long_labels_are_cut_between_words() {
        let words = in_words(
            "tap @\"Michael Jackson - Earth Song (Official Video) - 6 minutes and 46 seconds\"",
        );
        assert_eq!(
            words.as_deref(),
            Some("Press Michael Jackson - Earth Song (Official Video)…")
        );
    }
}
