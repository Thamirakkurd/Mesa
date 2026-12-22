//! Alarms and timers. Android's clock takes them directly, which is quicker and surer than
//! pressing "0", "5", "Minutes" and "Start" in an app that looks different on every phone.

use super::commands::AssistantCmd;

/// Nobody means a longer timer than this.
const MAX_TIMER_S: u32 = 24 * 60 * 60;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Clock {
    /// In 24 hours.
    Alarm {
        hour: u8,
        minute: u8,
    },
    Timer {
        seconds: u32,
    },
}

impl Clock {
    /// `7:30`, `19:05` or `7:30 pm`.
    pub fn alarm(args: &[String]) -> Result<Self, String> {
        let text = args.join(" ").to_lowercase().replace('.', "");
        let wrong = || format!("{text:?} is no time such as 7:30");
        let digits = text.trim_end_matches(|c: char| c.is_alphabetic() || c == ' ');
        let half = text[digits.len()..].trim();
        let (hour, minute) = digits.split_once(':').unwrap_or((digits, "0"));
        let mut hour: u8 = hour.trim().parse().map_err(|_| wrong())?;
        let minute: u8 = minute.trim().parse().map_err(|_| wrong())?;
        match (half, hour) {
            ("am", 12) => hour = 0,
            ("pm", 1..=11) => hour += 12,
            ("am" | "pm" | "", _) => {}
            _ => return Err(wrong()),
        }
        let real = hour < 24 && minute < 60;
        real.then_some(Self::Alarm { hour, minute })
            .ok_or_else(wrong)
    }

    /// `5 minutes`, `1 hour 30 minutes`, or a number of seconds.
    pub fn timer(args: &[String]) -> Result<Self, String> {
        let text = args.join(" ").to_lowercase();
        let wrong = || format!("{text:?} is no time such as 5 minutes");
        let mut seconds = 0u32;
        let mut parts = text.split([' ', ',']).filter(|part| !part.is_empty());
        while let Some(number) = parts.next() {
            if number == "and" {
                continue;
            }
            let number: u32 = number.parse().map_err(|_| wrong())?;
            let unit = match parts.next().map(|unit| unit.trim_end_matches('s')) {
                None | Some("second" | "sec") => 1,
                Some("minute" | "min") => 60,
                Some("hour") => 3600,
                Some(_) => return Err(wrong()),
            };
            seconds = seconds.saturating_add(number.saturating_mul(unit));
        }
        (1..=MAX_TIMER_S)
            .contains(&seconds)
            .then_some(Self::Timer { seconds })
            .ok_or_else(wrong)
    }

    pub fn to_canonical(self) -> String {
        match self {
            Self::Alarm { hour, minute } => format!("alarm {hour}:{minute:02}"),
            Self::Timer { seconds } => format!("timer {}", length(seconds)),
        }
    }

    /// What was done, for the user.
    pub fn done(self) -> String {
        match self {
            Self::Alarm { hour, minute } => format!("Alarm set for {hour}:{minute:02}."),
            Self::Timer { seconds } => format!("Timer started: {}.", length(seconds)),
        }
    }

    pub fn action(self) -> &'static str {
        match self {
            Self::Alarm { .. } => "android.intent.action.SET_ALARM",
            Self::Timer { .. } => "android.intent.action.SET_TIMER",
        }
    }

    /// The same as an `intent:` address, which can hold the numbers.
    pub fn address(self) -> String {
        const EXTRA: &str = "android.intent.extra.alarm";
        let numbers = match self {
            Self::Alarm { hour, minute } => {
                format!("i.{EXTRA}.HOUR={hour};i.{EXTRA}.MINUTES={minute}")
            }
            Self::Timer { seconds } => format!("i.{EXTRA}.LENGTH={seconds}"),
        };
        format!(
            "intent:#Intent;action={};{numbers};B.{EXTRA}.SKIP_UI=true;end",
            self.action()
        )
    }
}

fn length(seconds: u32) -> String {
    let parts = [
        (seconds / 3600, "hour"),
        (seconds / 60 % 60, "minute"),
        (seconds % 60, "second"),
    ];
    let named = parts.iter().filter(|(count, _)| *count > 0);
    let named: Vec<String> = named
        .map(|(count, unit)| match count {
            1 => format!("1 {unit}"),
            _ => format!("{count} {unit}s"),
        })
        .collect();
    named.join(" ")
}

/// The clock command in a step, if it is one.
pub fn of_step(step: &str) -> Option<Clock> {
    let (name, rest) = step.split_once(' ')?;
    let rest = [rest.to_owned()];
    match name {
        "alarm" => Clock::alarm(&rest).ok(),
        "timer" => Clock::timer(&rest).ok(),
        _ => None,
    }
}

impl From<Clock> for AssistantCmd {
    fn from(clock: Clock) -> Self {
        Self::Clock(clock)
    }
}

/// Which of the two a task asks to be set, once, and at a time that it names. Anything else about alarms, such as
/// deleting one or an alarm for every day, needs the clock app.
pub fn asked_for(task: &str) -> Option<&'static str> {
    const NOT_ONCE: [&str; 25] = [
        "delete",
        "cancel",
        "remove",
        "off",
        "stop",
        "change",
        "edit",
        "show",
        "what",
        "when",
        "which",
        "how",
        "every",
        "daily",
        "repeat",
        "weekdays",
        "weekend",
        "monday",
        "tuesday",
        "wednesday",
        "thursday",
        "friday",
        "saturday",
        "sunday",
        "pause",
    ];
    const TIMES: [&str; 26] = [
        "one", "two", "three", "four", "five", "six", "seven", "eight", "nine", "ten", "eleven",
        "twelve", "fifteen", "twenty", "thirty", "forty", "fifty", "sixty", "ninety", "half",
        "quarter", "noon", "midnight", "midday", "hour", "minute",
    ];
    let task = task.to_lowercase();
    let words: Vec<&str> = task
        .split(|c: char| !c.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .collect();
    let has = |wanted: &[&str]| words.iter().any(|word| wanted.contains(word));
    // "Wake me up in 20 minutes" is easier to count than to add up.
    let from_now = has(&["in"]) && has(&["minute", "minutes", "hour", "hours"]);
    let timed = has(&TIMES) || task.contains(|c: char| c.is_ascii_digit());
    if has(&NOT_ONCE) || !timed {
        None
    } else if has(&["alarm", "wake"]) && !from_now {
        Some("alarm")
    } else if has(&["timer", "countdown", "alarm", "wake"]) {
        Some("timer")
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times_are_read_as_people_and_models_write_them() {
        for (step, canonical) in [
            ("alarm 7:30", "alarm 7:30"),
            ("alarm 7:30 AM", "alarm 7:30"),
            ("alarm 7:05 p.m.", "alarm 19:05"),
            ("alarm 12:00 am", "alarm 0:00"),
            ("alarm 12:15 pm", "alarm 12:15"),
            ("alarm 6", "alarm 6:00"),
            ("timer 5 minutes", "timer 5 minutes"),
            ("timer 1 hour and 30 min", "timer 1 hour 30 minutes"),
            ("timer 90", "timer 1 minute 30 seconds"),
        ] {
            let clock = of_step(step).expect(step);
            assert_eq!(clock.to_canonical(), canonical, "{step}");
            assert_eq!(of_step(canonical), Some(clock), "{canonical}");
        }
        for step in [
            "alarm 25:00",
            "alarm 7:60",
            "alarm soon",
            "timer 0 minutes",
            "timer 5 apples",
            "timer 900 hours",
            "open clock",
        ] {
            assert_eq!(of_step(step), None, "{step}");
        }
    }

    #[test]
    fn the_address_holds_the_numbers() {
        let alarm = Clock::Alarm { hour: 7, minute: 5 };
        assert_eq!(
            alarm.address(),
            "intent:#Intent;action=android.intent.action.SET_ALARM;\
             i.android.intent.extra.alarm.HOUR=7;i.android.intent.extra.alarm.MINUTES=5;\
             B.android.intent.extra.alarm.SKIP_UI=true;end"
        );
        assert_eq!(alarm.done(), "Alarm set for 7:05.");
        let timer = Clock::Timer { seconds: 300 };
        assert!(timer.address().contains("LENGTH=300;"));
    }

    #[test]
    fn only_a_new_alarm_or_timer_is_set_this_way() {
        for (task, kind) in [
            ("set an alarm for 7 30 in the morning", Some("alarm")),
            ("wake me up at 6 tomorrow", Some("alarm")),
            ("wake me up in 20 minutes", Some("timer")),
            ("start a 5 minute timer", Some("timer")),
            ("wake me up at half past six", Some("alarm")),
            ("set an alarm", None),
            ("delete that alarm", None),
            ("set an alarm for 7 every day", None),
            ("open the clock and show me the stopwatch", None),
            ("what time is my alarm", None),
        ] {
            assert_eq!(asked_for(task), kind, "{task}");
        }
    }
}
