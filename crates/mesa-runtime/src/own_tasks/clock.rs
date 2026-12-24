//! The phone's own clock: models and users say "at 08:00", and mean the time where they are.

/// Milliseconds of a minute.
pub const MINUTE: u64 = 60_000;
const DAY_MIN: u32 = 24 * 60;

fn split(ms: u64) -> libc::tm {
    let seconds = (ms / 1000) as libc::time_t;
    // SAFETY: `tm` is plain numbers and a pointer that may be null. Both pointers are valid.
    unsafe {
        let mut parts: libc::tm = std::mem::zeroed();
        libc::localtime_r(&seconds, &mut parts);
        parts
    }
}

fn join(mut parts: libc::tm) -> Option<u64> {
    // Summer time is looked up for that day.
    parts.tm_isdst = -1;
    // SAFETY: `parts` is valid, and `mktime` only reads and normalises it.
    let seconds = unsafe { libc::mktime(&mut parts) };
    u64::try_from(seconds).ok().map(|seconds| seconds * 1000)
}

/// `2026-12-24`, to know when a new day begins.
pub fn day(ms: u64) -> String {
    let at = split(ms);
    let (year, month) = (at.tm_year + 1900, at.tm_mon + 1);
    format!("{year:04}-{month:02}-{:02}", at.tm_mday)
}

/// `2026-12-24 08:00`, as models say it, too.
pub fn say(ms: u64) -> String {
    let at = split(ms);
    format!("{} {:02}:{:02}", day(ms), at.tm_hour, at.tm_min)
}

/// `08:00` is the next time that the clock shows it. A date can come before it.
pub fn read(text: &str, now: u64) -> Option<u64> {
    let text = text.trim().replace('T', " ");
    let (date, time) = match text.split_once(' ') {
        Some((date, time)) => (Some(date), time.trim()),
        None => (None, text.as_str()),
    };
    let mut time = time.split(':').map(|part| part.parse::<i32>().ok());
    let (hour, minute) = (time.next()??, time.next()??);
    if !(0..24).contains(&hour) || !(0..60).contains(&minute) {
        return None;
    }
    let mut at = split(now);
    (at.tm_hour, at.tm_min, at.tm_sec) = (hour, minute, 0);
    if let Some(date) = date {
        let mut date = date.split('-').map(|part| part.parse::<i32>().ok());
        let (year, month, day) = (date.next()??, date.next()??, date.next()??);
        if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
            return None;
        }
        (at.tm_year, at.tm_mon, at.tm_mday) = (year - 1900, month - 1, day);
        return join(at);
    }
    let today = join(at)?;
    if today > now {
        return Some(today);
    }
    at.tm_mday += 1;
    join(at)
}

/// The next time after `now` of something that comes every so many minutes. Whole days keep
/// their time of the day, also when summer time begins.
pub fn next(last: u64, every_min: u32, now: u64) -> u64 {
    let every = u64::from(every_min.max(1)) * MINUTE;
    if every_min == 0 || !every_min.is_multiple_of(DAY_MIN) {
        let missed = now.saturating_sub(last) / every;
        return last + (missed + 1) * every;
    }
    let mut at = split(last);
    let mut ms = last;
    while ms <= now {
        at.tm_mday += (every_min / DAY_MIN) as i32;
        match join(at) {
            Some(later) if later > ms => ms = later,
            _ => return now + every,
        }
    }
    ms
}

#[cfg(test)]
mod tests {
    use super::*;

    const HOUR: u64 = 60 * MINUTE;

    #[test]
    fn times_are_read_as_people_say_them() {
        let now = read("2026-12-24 08:33", 0).expect("a time");
        assert_eq!(say(now), "2026-12-24 08:33");
        assert_eq!(day(now), "2026-12-24");
        assert_eq!(read("09:00", now), Some(now + 27 * MINUTE));
        assert_eq!(
            read("8:00", now).map(say).as_deref(),
            Some("2026-12-25 08:00")
        );
        assert_eq!(
            read("2026-12-31T23:59", now).map(say).as_deref(),
            Some("2026-12-31 23:59")
        );
        for wrong in ["", "soon", "25:00", "8", "2026-13-01 08:00", "24.12. 08:00"] {
            assert_eq!(read(wrong, now), None, "{wrong}");
        }
    }

    #[test]
    fn what_was_missed_comes_only_once() {
        let first = read("2026-12-24 08:00", 0).expect("a time");
        assert_eq!(next(first, 30, first), first + 30 * MINUTE);
        // The phone was off for a while.
        assert_eq!(next(first, 30, first + 100 * MINUTE), first + 120 * MINUTE);
        let later = next(first, DAY_MIN, first + 50 * HOUR);
        assert_eq!(say(later), "2026-12-27 08:00");
        assert_eq!(say(next(first, 7 * DAY_MIN, first)), "2026-12-31 08:00");
    }
}
