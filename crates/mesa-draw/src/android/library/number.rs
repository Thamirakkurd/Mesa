//! Calculating with numbers, sizes, colors and texts.

use std::rc::Rc;

use super::super::value::{decimal, range, Args, Val};

/// Pixels of the screen for one `dp`.
pub const DENSITY: f64 = 3.0;

pub fn range_of(sign: &str, from: &Val, to: &Val) -> Val {
    let to = match (sign, to) {
        ("..<", Val::Int(n)) => Val::Int(n - 1),
        _ => to.clone(),
    };
    range(from.clone(), to, 1)
}

fn plain(sign: &str, a: f64, b: f64) -> f64 {
    match sign {
        "+" => a + b,
        "-" => a - b,
        "*" => a * b,
        "/" => a / b,
        _ => a % b,
    }
}

/// `None`: these two are no numbers, and the app or a library may know what to do.
pub fn calculate(sign: &str, left: &Val, right: &Val) -> Option<Val> {
    Some(match (left, right) {
        (Val::Int(a), Val::Int(b)) => Val::Int(match sign {
            "+" => a.wrapping_add(*b),
            "-" => a.wrapping_sub(*b),
            "*" => a.wrapping_mul(*b),
            "/" => a.checked_div(*b).unwrap_or(0),
            _ => a.checked_rem(*b).unwrap_or(0),
        }),
        (Val::Text(a), b) if sign == "+" && !matches!(b, Val::Object(_)) => {
            Val::text(format!("{a}{}", b.shown()))
        }
        (Val::Char(a), Val::Int(b)) => {
            let code = plain(sign, f64::from(u32::from(*a)), *b as f64);
            Val::Char(char::from_u32(code as u32).unwrap_or(' '))
        }
        (Val::Char(a), Val::Char(b)) if sign == "-" => {
            Val::Int(i64::from(u32::from(*a)) - i64::from(u32::from(*b)))
        }
        (Val::Dp(a), Val::Dp(b)) if sign == "/" => Val::Float(a / b),
        (Val::Dp(a), b) => Val::Dp(plain(sign, *a, b.float()?)),
        (Val::Sp(a), Val::Sp(b)) if sign == "/" => Val::Float(a / b),
        (Val::Sp(a), b) => Val::Sp(plain(sign, *a, b.float()?)),
        (a, Val::Dp(b)) => Val::Dp(plain(sign, a.float()?, *b)),
        (a, Val::Sp(b)) => Val::Sp(plain(sign, a.float()?, *b)),
        (Val::Int(_) | Val::Float(_), Val::Int(_) | Val::Float(_)) => {
            Val::Float(plain(sign, left.float()?, right.float()?))
        }
        // `offset * 2f`, `size / 2f`, `a + b` for things with two numbers.
        (Val::Thing(a), _) => {
            let of = |kind: &str| {
                [
                    "Offset",
                    "Size",
                    "IntOffset",
                    "IntSize",
                    "DpOffset",
                    "DpSize",
                ]
                .contains(&kind)
            };
            if !of(&a.kind) {
                return None;
            }
            let fields = a.fields.borrow();
            let mut all = Vec::with_capacity(2);
            for (at, (name, value)) in fields.iter().enumerate() {
                let other = match right {
                    Val::Thing(b) => b.fields.borrow().get(at)?.1.clone(),
                    other => other.clone(),
                };
                all.push((&**name, calculate(sign, value, &other)?));
            }
            Val::thing(&a.kind, all)
        }
        // Nobody knows one of them, so the other one stays.
        (Val::Unknown(_) | Val::Null, other) | (other, Val::Unknown(_) | Val::Null)
            if other.float().is_some() =>
        {
            other.clone()
        }
        _ => return None,
    })
}

/// The same kind of number as `like`.
pub fn alike(like: &Val, n: f64) -> Val {
    match like {
        Val::Int(_) => Val::Int(n as i64),
        Val::Dp(_) => Val::Dp(n),
        Val::Sp(_) => Val::Sp(n),
        _ => Val::Float(n),
    }
}

pub fn member(on: &Val, name: &str) -> Option<Val> {
    let n = on.float()?;
    Some(match (on, name) {
        (Val::Dp(_) | Val::Sp(_), "value") => Val::Float(n),
        (Val::Dp(_), "isSpecified") | (Val::Sp(_), "isSp" | "isSpecified") => {
            Val::Bool(n.is_finite())
        }
        (Val::Dp(_) | Val::Sp(_), "isUnspecified") => Val::Bool(!n.is_finite()),
        (Val::Int(_) | Val::Float(_), "dp") => Val::Dp(n),
        (Val::Int(_) | Val::Float(_), "sp") => Val::Sp(n),
        // Letters are about 16 high where nobody says more.
        (Val::Int(_) | Val::Float(_), "em") => Val::Sp(n * 16.0),
        (_, "absoluteValue") => alike(on, n.abs()),
        (_, "sign") => alike(on, n.signum()),
        // Lengths of time are counted in milliseconds.
        (_, "milliseconds" | "inWholeMilliseconds") => Val::Int(n as i64),
        (_, "seconds") => Val::Int((n * 1000.0) as i64),
        (_, "minutes") => Val::Int((n * 60_000.0) as i64),
        (_, "hours") => Val::Int((n * 3_600_000.0) as i64),
        (_, "days") => Val::Int((n * 86_400_000.0) as i64),
        (_, "inWholeSeconds") => Val::Int(n as i64 / 1000),
        (_, "inWholeMinutes") => Val::Int(n as i64 / 60_000),
        (_, "inWholeHours") => Val::Int(n as i64 / 3_600_000),
        _ => return None,
    })
}

pub fn method(on: &Val, name: &str, args: &Args) -> Option<Val> {
    let n = on.float()?;
    let first = args.first();
    let other = first.float();
    let int = || Val::Int(n as i64);
    Some(match (name, args.len()) {
        ("toInt" | "toLong" | "toShort" | "toByte", 0) => int(),
        ("toFloat" | "toDouble", 0) => Val::Float(n),
        ("toMillis", 0) => int(),
        ("toSeconds", 0) => Val::Int(n as i64 / 1000),
        ("toMinutes", 0) => Val::Int(n as i64 / 60_000),
        ("toHours", 0) => Val::Int(n as i64 / 3_600_000),
        ("toDays", 0) => Val::Int(n as i64 / 86_400_000),
        ("toChar", 0) => Val::Char(char::from_u32(n as u32).unwrap_or(' ')),
        ("roundToInt" | "roundToLong", 0) => Val::Int((n + 0.5).floor() as i64),
        ("toString", 0) => Val::text(on.shown()),
        ("toString", 1) => Val::text(in_base(n as i64, other? as i64)),
        ("coerceIn", 1) => {
            let from = first.part("start")?.float()?;
            let to = first.part("endInclusive")?.float()?;
            alike(on, n.min(to).max(from))
        }
        ("coerceIn", 2) => {
            let to = args.at(1).float();
            let n = to.map_or(n, |to| n.min(to));
            alike(on, other.map_or(n, |from| n.max(from)))
        }
        ("coerceAtLeast", 1) => alike(on, n.max(other?)),
        ("coerceAtMost", 1) => alike(on, n.min(other?)),
        ("until", 1) => range(on.clone(), Val::Int(other? as i64 - 1), 1),
        ("rangeTo", 1) => range(on.clone(), first, 1),
        ("downTo", 1) => range(on.clone(), first, -1),
        ("compareTo", 1) => Val::Int(on.order(&first) as i64),
        ("equals", 1) => Val::Bool(on.same(&first)),
        ("plus", 1) => return calculate("+", on, &first),
        ("minus", 1) => return calculate("-", on, &first),
        ("times", 1) => return calculate("*", on, &first),
        ("div", 1) => return calculate("/", on, &first),
        ("rem", 1) => return calculate("%", on, &first),
        ("mod", 1) => alike(on, n.rem_euclid(other?)),
        ("pow", 1) => alike(on, n.powf(other?)),
        ("shl", 1) => Val::Int((n as i64) << (other? as u32 & 63)),
        ("shr" | "ushr", 1) => Val::Int(n as i64 >> (other? as u32 & 63)),
        ("and", 1) => Val::Int(n as i64 & other? as i64),
        ("or", 1) => Val::Int(n as i64 | other? as i64),
        ("xor", 1) => Val::Int(n as i64 ^ other? as i64),
        ("inv", 0) => Val::Int(!(n as i64)),
        ("isNaN", 0) => Val::Bool(n.is_nan()),
        ("isInfinite", 0) => Val::Bool(n.is_infinite()),
        ("isFinite", 0) => Val::Bool(n.is_finite()),
        ("hashCode", 0) => int(),
        ("toPx", 0) => Val::Float(n * DENSITY),
        ("roundToPx", 0) => Val::Int((n * DENSITY).round() as i64),
        ("toDp", 0) => match on {
            Val::Sp(_) => Val::Dp(n),
            _ => Val::Dp(n / DENSITY),
        },
        ("toSp", 0) => match on {
            Val::Dp(_) => Val::Sp(n),
            _ => Val::Sp(n / DENSITY),
        },
        _ => return None,
    })
}

fn in_base(mut n: i64, base: i64) -> String {
    let base = base.clamp(2, 36);
    let below = n < 0;
    n = n.abs();
    let mut digits = Vec::new();
    loop {
        digits.push(char::from_digit((n % base) as u32, base as u32).unwrap_or('0'));
        n /= base;
        if n == 0 {
            break;
        }
    }
    if below {
        digits.push('-');
    }
    digits.iter().rev().collect()
}

/// Functions with numbers that stand alone: `max(a, b)`, `sin(x)`.
pub fn call(name: &str, args: &Args) -> Option<Val> {
    let first = args.first();
    if matches!(name, "maxOf" | "minOf" | "max" | "min") && args.len() > 1 {
        let all = args.values().into_iter();
        let all = all.filter(|one| !one.is_nothing());
        return if name.starts_with("max") {
            all.reduce(|a, b| if b.order(&a).is_gt() { b } else { a })
        } else {
            all.reduce(|a, b| if b.order(&a).is_lt() { b } else { a })
        };
    }
    let n = first.float()?;
    let float = Val::Float;
    Some(match (name, args.len()) {
        ("abs", 1) => alike(&first, n.abs()),
        ("sqrt", 1) => float(n.sqrt()),
        ("sin", 1) => float(n.sin()),
        ("cos", 1) => float(n.cos()),
        ("tan", 1) => float(n.tan()),
        ("asin", 1) => float(n.asin()),
        ("acos", 1) => float(n.acos()),
        ("atan", 1) => float(n.atan()),
        ("atan2", 2) => float(n.atan2(args.at(1).float()?)),
        ("hypot", 2) => float(n.hypot(args.at(1).float()?)),
        ("pow", 2) => float(n.powf(args.at(1).float()?)),
        ("floor", 1) => float(n.floor()),
        ("ceil", 1) => float(n.ceil()),
        ("round", 1) => alike(&first, n.round()),
        ("exp", 1) => float(n.exp()),
        ("ln", 1) => float(n.ln()),
        ("log10", 1) => float(n.log10()),
        ("log2", 1) => float(n.log2()),
        ("sign", 1) => float(n.signum()),
        ("floorMod", 2) => alike(&first, n.rem_euclid(args.at(1).float()?)),
        ("toRadians", 1) => float(n.to_radians()),
        ("toDegrees", 1) => float(n.to_degrees()),
        ("lerp", 3) => {
            let to = args.at(1).float()?;
            let part = args.at(2).float()?;
            alike(&first, n + (to - n) * part)
        }
        _ => return None,
    })
}

/// `"%.1f km".format(n)`
pub fn format(look: &str, args: &[Val]) -> String {
    let mut all = String::new();
    let mut signs = look.chars().peekable();
    let mut next = 0;
    while let Some(c) = signs.next() {
        if c != '%' {
            all.push(c);
            continue;
        }
        let mut how = String::new();
        let kind = loop {
            match signs.next() {
                Some(c) if c.is_ascii_digit() || " .-+,#0$".contains(c) => how.push(c),
                Some(c) => break c,
                None => break '%',
            }
        };
        if kind == '%' {
            all.push('%');
            continue;
        }
        if kind == 'n' {
            all.push('\n');
            continue;
        }
        // `%1$s` names the place.
        let mut place = next;
        if let Some((at, rest)) = how.split_once('$') {
            place = at.parse::<usize>().unwrap_or(1).saturating_sub(1);
            how = rest.to_owned();
        } else {
            next += 1;
        }
        let value = args.get(place).cloned().unwrap_or(Val::Null);
        let (width, digits) = how.split_once('.').unwrap_or((&how, ""));
        let mut text = match kind {
            'd' => value.int().unwrap_or(0).to_string(),
            'f' => {
                let digits = digits.parse().unwrap_or(6);
                format!("{:.digits$}", value.float().unwrap_or(0.0))
            }
            'x' => format!("{:x}", value.int().unwrap_or(0)),
            'X' => format!("{:X}", value.int().unwrap_or(0)),
            'S' => value.shown().to_uppercase(),
            _ => match value {
                Val::Float(n) => decimal(n),
                other => other.shown(),
            },
        };
        if width.contains(',') {
            text = with_commas(&text);
        }
        if width.contains('+') && !text.starts_with('-') {
            text.insert(0, '+');
        }
        let is_left = width.contains('-');
        let width = width.trim_start_matches([',', '+', '-', ' ', '#']);
        let fill = if width.starts_with('0') { "0" } else { " " };
        let count: usize = width.parse().unwrap_or(0);
        let missing = count.saturating_sub(text.chars().count());
        if is_left {
            text.push_str(&" ".repeat(missing));
        } else {
            text.insert_str(0, &fill.repeat(missing));
        }
        all.push_str(&text);
    }
    all
}

/// `12345.6` as "12,345.6".
pub fn with_commas(text: &str) -> String {
    let (whole, rest) = text.split_at(text.find('.').unwrap_or(text.len()));
    let digits = whole.trim_start_matches('-');
    let mut all = String::from(&whole[..whole.len() - digits.len()]);
    for (at, c) in digits.chars().enumerate() {
        if at > 0 && (digits.len() - at) % 3 == 0 {
            all.push(',');
        }
        all.push(c);
    }
    all + rest
}

pub fn text_of(value: &Val) -> Option<Rc<str>> {
    match value {
        Val::Text(text) => Some(text.clone()),
        Val::Char(c) => Some(c.to_string().into()),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_as_text() {
        let args = [Val::Float(2.34567), Val::text("km"), Val::Int(7)];
        assert_eq!(format("%.2f %s", &args), "2.35 km");
        assert_eq!(format("%3$03d%% %2$s", &args), "007% km");
        assert_eq!(format("%,d", &[Val::Int(-1_234_567)]), "-1,234,567");
    }
}
