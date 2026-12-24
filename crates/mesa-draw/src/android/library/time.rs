//! Dates and times, and how they are written.

use super::super::value::{Args, Val};

const DAY_MS: i64 = 86_400_000;
const MONTHS: [&str; 12] = [
    "January",
    "February",
    "March",
    "April",
    "May",
    "June",
    "July",
    "August",
    "September",
    "October",
    "November",
    "December",
];
const DAYS: [&str; 7] = [
    "Thursday",
    "Friday",
    "Saturday",
    "Sunday",
    "Monday",
    "Tuesday",
    "Wednesday",
];

/// A moment, as the clock on the wall shows it: milliseconds since 1970, without a time zone.
pub fn time(ms: i64) -> Val {
    Val::thing("Time", vec![("ms", Val::Int(ms))])
}

pub fn ms_of(value: &Val) -> Option<i64> {
    match value {
        Val::Int(ms) => Some(*ms),
        _ => value.part("ms")?.int(),
    }
}

/// Year, month from 1, and day of a day counted from 1970.
fn date(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    (yoe + era * 400 + i64::from(month <= 2), month, day)
}

fn days_of(year: i64, month: i64, day: i64) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let yoe = year.rem_euclid(400);
    let doy = (153 * (if month > 2 { month - 3 } else { month + 9 }) + 2) / 5 + day - 1;
    era * 146_097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719_468
}

/// `LocalDate.of(2024, 5, 1)` and `LocalDateTime.of(…)`
pub fn of(args: &Args) -> Val {
    let n = |at: usize| args.at(at).int().unwrap_or(0);
    let month = match args.at(1) {
        Val::Lib(name) => {
            let word = name.rsplit('.').next().unwrap_or("");
            let known = MONTHS
                .iter()
                .position(|month| month.eq_ignore_ascii_case(word));
            known.map_or(1, |at| at as i64 + 1)
        }
        _ => n(1),
    };
    let days = days_of(n(0), month, n(2));
    time(days * DAY_MS + n(3) * 3_600_000 + n(4) * 60_000 + n(5) * 1000)
}

/// `2024-05-01T08:30:00Z`, only the day, or only the time.
pub fn read(text: &str) -> Option<Val> {
    let mut numbers = Vec::new();
    for word in text
        .split(|c: char| !c.is_ascii_digit())
        .filter(|word| !word.is_empty())
    {
        numbers.push(word.parse::<i64>().ok()?);
    }
    let is_time = text.get(2..3) == Some(":");
    let n = |at: usize| numbers.get(at).copied().unwrap_or(0);
    let (days, from) = match (is_time, numbers.len()) {
        (_, 0 | 1) => return None,
        (true, _) => (0, 0),
        (false, _) => (days_of(n(0), n(1).clamp(1, 12), n(2).max(1)), 3),
    };
    let clock = n(from) * 3_600_000 + n(from + 1) * 60_000 + n(from + 2) * 1000;
    Some(time(days * DAY_MS + clock))
}

/// How many milliseconds one of these is.
pub fn long(unit: &str) -> i64 {
    match unit {
        "Millis" => 1,
        "Seconds" => 1000,
        "Minutes" => 60_000,
        "Hours" => 3_600_000,
        "Days" => DAY_MS,
        "Weeks" => 7 * DAY_MS,
        _ => 0,
    }
}

pub fn member(on: &Val, name: &str) -> Option<Val> {
    let ms = ms_of(on)?;
    let days = ms.div_euclid(DAY_MS);
    let rest = ms.rem_euclid(DAY_MS);
    let (year, month, day) = date(days);
    let named = |names: &[&str], at: i64| Val::Lib(names[at as usize].to_uppercase().into());
    Some(match name {
        "year" => Val::Int(year),
        "monthValue" | "monthNumber" => Val::Int(month),
        "month" => named(&MONTHS, month - 1),
        "dayOfMonth" | "day" => Val::Int(day),
        "dayOfWeek" => named(&DAYS, days.rem_euclid(7)),
        "hour" => Val::Int(rest / 3_600_000),
        "minute" => Val::Int(rest / 60_000 % 60),
        "second" => Val::Int(rest / 1000 % 60),
        "time" | "timeInMillis" | "ms" => Val::Int(ms),
        _ => return None,
    })
}

pub fn method(on: &Val, name: &str, args: &Args) -> Option<Val> {
    let ms = ms_of(on)?;
    let n = args.first().int().unwrap_or(0);
    if let Some(unit) = name.strip_prefix("minus") {
        return Some(moved(ms, unit, -n, long(unit)));
    }
    if let Some(unit) = name.strip_prefix("plus") {
        return Some(moved(ms, unit, n, long(unit)));
    }
    let (day, clock) = (ms.div_euclid(DAY_MS), ms.rem_euclid(DAY_MS));
    Some(match name {
        "withHour" => time(ms - clock + clock % 3_600_000 + n * 3_600_000),
        "withMinute" => time(ms - clock % 3_600_000 + clock % 60_000 + n * 60_000),
        "withSecond" => time(ms - clock % 60_000 + n * 1000),
        "withNano" => time(ms - clock % 1000),
        "withDayOfMonth" => {
            let (year, month, _) = date(day);
            time(days_of(year, month, n) * DAY_MS + clock)
        }
        "toSecondOfDay" => Val::Int(clock / 1000),
        "toNanoOfDay" => Val::Int(clock * 1_000_000),
        "toEpochDay" => Val::Int(day),
        "toEpochSecond" => Val::Int(ms / 1000),
        "toLocalTime" => time(clock),
        "toLocalDate" | "atStartOfDay" => time(ms - clock),
        "truncatedTo" => {
            let unit = args.first().word().to_owned();
            let unit = unit
                .get(1..)
                .map(|rest| format!("{}{}", &unit[..1], rest.to_lowercase()));
            time(ms - ms.rem_euclid(long(&unit.unwrap_or_default()).max(1)))
        }
        "format" => {
            let look = args.first();
            let look = look
                .part("pattern")
                .map_or("d MMM yyyy".to_owned(), |p| p.shown());
            Val::text(written(ms, &look))
        }
        "toEpochMilli" | "toEpochMilliseconds" | "getTime" => Val::Int(ms),
        "toLocalDateTime"
        | "atZone"
        | "toInstant"
        | "atOffset"
        | "withZoneSameInstant"
        | "atZoneSameInstant" => on.clone(),
        "isBefore" => Val::Bool(ms < ms_of(&args.first())?),
        "isAfter" => Val::Bool(ms > ms_of(&args.first())?),
        "isEqual" | "equals" => Val::Bool(ms == ms_of(&args.first())?),
        "compareTo" => Val::Int(ms.cmp(&ms_of(&args.first())?) as i64),
        "toString" if day == 0 => Val::text(written(ms, "HH:mm")),
        "toString" => Val::text(written(ms, "yyyy-MM-dd")),
        _ => return None,
    })
}

fn moved(ms: i64, unit: &str, n: i64, long: i64) -> Val {
    if unit == "Months" || unit == "Years" {
        let (year, month, day) = date(ms.div_euclid(DAY_MS));
        let months = year * 12 + month - 1 + if unit == "Years" { 12 * n } else { n };
        let (year, month) = (months.div_euclid(12), months.rem_euclid(12) + 1);
        return time(days_of(year, month, day.min(28)) * DAY_MS + ms.rem_euclid(DAY_MS));
    }
    time(ms + n * long)
}

/// A time as a pattern like `EEE, d MMM HH:mm` says.
pub fn written(ms: i64, look: &str) -> String {
    let days = ms.div_euclid(DAY_MS);
    let rest = ms.rem_euclid(DAY_MS);
    let (year, month, day) = date(days);
    let (hour, minute) = (rest / 3_600_000, rest / 60_000 % 60);
    let mut all = String::new();
    let mut signs = look.chars().peekable();
    while let Some(c) = signs.next() {
        if c == '\'' {
            while let Some(c) = signs.next().filter(|c| *c != '\'') {
                all.push(c);
            }
            continue;
        }
        let mut count = 1;
        while c.is_alphabetic() && signs.peek() == Some(&c) {
            signs.next();
            count += 1;
        }
        let number = |n: i64| format!("{n:0count$}");
        all.push_str(&match c {
            'y' | 'u' if count == 2 => format!("{:02}", year % 100),
            'y' | 'u' => year.to_string(),
            'M' | 'L' if count >= 4 => MONTHS[month as usize - 1].to_owned(),
            'M' | 'L' if count == 3 => MONTHS[month as usize - 1][..3].to_owned(),
            'M' | 'L' => number(month),
            'd' => number(day),
            'E' if count >= 4 => DAYS[days.rem_euclid(7) as usize].to_owned(),
            'E' => DAYS[days.rem_euclid(7) as usize][..3].to_owned(),
            'H' => number(hour),
            'h' => number(if hour % 12 == 0 { 12 } else { hour % 12 }),
            'm' => number(minute),
            's' => number(rest / 1000 % 60),
            'a' => if hour < 12 { "AM" } else { "PM" }.to_owned(),
            other => other.to_string(),
        });
    }
    all
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn days_and_their_names() {
        let ms = days_of(2026, 12, 24) * DAY_MS + 13 * 3_600_000 + 5 * 60_000;
        assert_eq!(
            written(ms, "EEEE, d MMM yyyy 'at' h:mm a"),
            "Thursday, 24 Dec 2026 at 1:05 PM"
        );
        assert_eq!(written(ms, "dd/MM/yy HH:mm"), "24/12/26 13:05");
        assert_eq!(date(days_of(2024, 2, 29)), (2024, 2, 29));
    }
}
