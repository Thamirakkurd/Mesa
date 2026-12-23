//! Calculating, comparing, and the fixed values of the standard library.

use super::value::Value;

pub fn unary(sign: &str, value: &Value) -> Value {
    match (sign, value) {
        ("!", Value::Bool(b)) => Value::Bool(!b),
        ("!", Value::Int(n)) => Value::Int(!n),
        // Nobody knows it, and most of what is asked for is not there.
        ("!", Value::Unknown(_)) => Value::Bool(true),
        ("-", Value::Int(n)) => Value::Int(-n),
        ("-", Value::Float(n)) => Value::Float(-n),
        _ => value.clone(),
    }
}

pub fn binary(sign: &str, left: &Value, right: &Value) -> Value {
    if let Value::Signal(slot) = left {
        return binary(sign, &slot.borrow(), right);
    }
    if let Value::Signal(slot) = right {
        return binary(sign, left, &slot.borrow());
    }
    match sign {
        "==" => return Value::Bool(left.same(right)),
        "!=" => return Value::Bool(!left.same(right) && !left.is_unknown() && !right.is_unknown()),
        "<" | ">" | "<=" | ">=" => {
            if left.is_unknown() || right.is_unknown() {
                return Value::Bool(false);
            }
            let order = left.order(right);
            return Value::Bool(match sign {
                "<" => order.is_lt(),
                ">" => order.is_gt(),
                "<=" => order.is_le(),
                _ => order.is_ge(),
            });
        }
        _ => {}
    }
    match (left, right) {
        (Value::Text(a), b) if sign == "+" => Value::text(format!("{a}{}", b.shown())),
        (Value::Bool(a), Value::Bool(b)) => Value::Bool(match sign {
            "&" => a & b,
            "|" => a | b,
            _ => a ^ b,
        }),
        (Value::Int(a), Value::Int(b)) => int(sign, *a, *b),
        _ => match (left.float(), right.float()) {
            (Some(a), Some(b)) => Value::Float(match sign {
                "+" => a + b,
                "-" => a - b,
                "*" => a * b,
                "/" => a / b,
                "%" => a % b,
                _ => a,
            }),
            _ if left.is_unknown() => left.clone(),
            _ => right.clone(),
        },
    }
}

/// So small a number is a big one without a sign, such as a hash.
fn has_no_sign(n: i64) -> bool {
    n < -(1 << 40)
}

fn int(sign: &str, a: i64, b: i64) -> Value {
    Value::Int(match sign {
        "+" => a.wrapping_add(b),
        "-" => a.wrapping_sub(b),
        "*" => a.wrapping_mul(b),
        "/" if b != 0 && has_no_sign(a) => ((a as u64) / (b as u64)) as i64,
        "%" if b != 0 && has_no_sign(a) => ((a as u64) % (b as u64)) as i64,
        "/" => a.checked_div(b).unwrap_or(0),
        "%" => a.checked_rem(b).unwrap_or(0),
        "&" => a & b,
        "|" => a | b,
        "^" => a ^ b,
        "<<" => a.wrapping_shl(b as u32),
        ">>" => ((a as u64) >> (b as u32 & 63)) as i64,
        _ => a,
    })
}

pub fn cast(value: Value, ty: &str) -> Value {
    match ty {
        "f32" | "f64" => value.float().map_or(value, Value::Float),
        "char" => {
            let c = value.int().and_then(|n| char::from_u32(n as u32));
            c.map_or(value, Value::Char)
        }
        _ => {
            let Some(n) = value.int() else {
                return value;
            };
            Value::Int(match ty {
                "u8" => i64::from(n as u8),
                "u16" => i64::from(n as u16),
                "u32" => i64::from(n as u32),
                "i8" => i64::from(n as i8),
                "i16" => i64::from(n as i16),
                "i32" => i64::from(n as i32),
                _ => n,
            })
        }
    }
}

pub fn index(on: &Value, at: &Value) -> Value {
    let found = match (on, at) {
        (Value::List(all) | Value::Tuple(all), Value::Int(at)) => {
            all.borrow().get(*at as usize).cloned()
        }
        // `&text[a..b]` and `all[1..]`
        (Value::List(all), Value::List(range)) => {
            let range = range.borrow();
            let picked = range.iter().filter_map(Value::int);
            let all = all.borrow();
            let picked = picked.filter_map(|at| all.get(at as usize).cloned());
            Some(Value::list(picked.collect()))
        }
        (Value::Text(text), Value::List(range)) => {
            let range = range.borrow();
            let from = range.first().and_then(Value::int).unwrap_or(0) as usize;
            let to = from + range.len();
            let bytes = text.as_bytes();
            let part = &bytes[from.min(bytes.len())..to.min(bytes.len())];
            Some(Value::text(String::from_utf8_lossy(part)))
        }
        (Value::Map(all), key) => {
            let all = all.borrow();
            let found = all.iter().find(|(known, _)| known.same(key));
            found.map(|(_, value)| value.clone())
        }
        _ => None,
    };
    found.unwrap_or_else(|| Value::unknown("item"))
}

/// Fixed values of the standard library.
pub fn known(ty: &str, name: &str) -> Option<Value> {
    Some(match (ty, name) {
        ("u8", "MAX") => Value::Int(255),
        ("u16", "MAX") => Value::Int(65_535),
        ("u32", "MAX") => Value::Int(i64::from(u32::MAX)),
        ("i32", "MAX") => Value::Int(i64::from(i32::MAX)),
        ("i32", "MIN") => Value::Int(i64::from(i32::MIN)),
        ("u64" | "i64" | "usize" | "isize", "MAX") => Value::Int(i64::MAX),
        ("i64" | "isize", "MIN") => Value::Int(i64::MIN),
        ("u8" | "u16" | "u32" | "u64" | "usize", "MIN") => Value::Int(0),
        ("f32" | "f64" | "consts", "PI") => Value::Float(std::f64::consts::PI),
        ("f32" | "f64", "MAX") => Value::Float(f64::MAX),
        ("f32" | "f64", "INFINITY") => Value::Float(f64::INFINITY),
        ("f32" | "f64", "EPSILON") => Value::Float(f64::EPSILON),
        _ => return None,
    })
}
