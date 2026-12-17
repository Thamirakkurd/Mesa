//! Strict reader for one top-level JSON object, shared by the planner decision
//! and the review format.
//!
//! `serde_json` keeps the last of two equal keys without a word. A planner
//! reply such as `{"action":"tap","id":1,"id":2}` would then mean whatever the
//! later value says. Here a repeated key is an error at every depth, so a
//! duplicate inside a nested step is refused as well as one at the top.

use std::fmt;

use serde::de::{MapAccess, SeqAccess, Visitor};
use serde::{Deserialize, Deserializer};
use serde_json::{Map, Value};

/// Why a text is not one strict top-level object. Carries no input text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum StrictJsonError {
    /// Not a single `{ ... }`: prose, a fence, an array or empty text.
    NotSingleObject,
    /// Not valid JSON, or text after the closing brace.
    Malformed,
    /// A key appears twice at some depth.
    DuplicateKey,
}

/// Marker carried by the serde error raised for a repeated key. It is matched
/// on the error text only; the key itself is never included.
const DUPLICATE_MARK: &str = "mesa duplicate key";

/// A JSON value that refuses a repeated object key at any depth.
struct Strict(Value);

impl<'de> Deserialize<'de> for Strict {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_any(StrictVisitor).map(Strict)
    }
}

struct StrictVisitor;

impl<'de> Visitor<'de> for StrictVisitor {
    type Value = Value;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("a JSON value")
    }

    fn visit_bool<E>(self, value: bool) -> Result<Value, E> {
        Ok(Value::from(value))
    }

    fn visit_i64<E>(self, value: i64) -> Result<Value, E> {
        Ok(Value::from(value))
    }

    fn visit_u64<E>(self, value: u64) -> Result<Value, E> {
        Ok(Value::from(value))
    }

    fn visit_f64<E>(self, value: f64) -> Result<Value, E> {
        Ok(Value::from(value))
    }

    fn visit_str<E>(self, value: &str) -> Result<Value, E> {
        Ok(Value::from(value))
    }

    fn visit_string<E>(self, value: String) -> Result<Value, E> {
        Ok(Value::from(value))
    }

    fn visit_unit<E>(self) -> Result<Value, E> {
        Ok(Value::Null)
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Value, A::Error> {
        let mut items = Vec::new();
        while let Some(item) = seq.next_element::<Strict>()? {
            items.push(item.0);
        }
        Ok(Value::Array(items))
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Value, A::Error> {
        let mut out = Map::new();
        while let Some(key) = map.next_key::<String>()? {
            if out.contains_key(&key) {
                return Err(serde::de::Error::custom(DUPLICATE_MARK));
            }
            let value = map.next_value::<Strict>()?;
            out.insert(key, value.0);
        }
        Ok(Value::Object(out))
    }
}

/// Parse `text` as exactly one JSON object with no repeated key at any depth.
pub(crate) fn parse_strict_object(text: &str) -> Result<Map<String, Value>, StrictJsonError> {
    let trimmed = text.trim();
    if !(trimmed.starts_with('{') && trimmed.ends_with('}')) {
        return Err(StrictJsonError::NotSingleObject);
    }
    match serde_json::from_str::<Strict>(trimmed) {
        Ok(Strict(Value::Object(map))) => Ok(map),
        Ok(Strict(_)) => Err(StrictJsonError::NotSingleObject),
        Err(err) if err.to_string().contains(DUPLICATE_MARK) => Err(StrictJsonError::DuplicateKey),
        Err(_) => Err(StrictJsonError::Malformed),
    }
}

#[cfg(test)]
mod tests {
    use super::{parse_strict_object, StrictJsonError};

    #[test]
    fn a_plain_object_reads_in_full() {
        let map = parse_strict_object(r#" {"a":1,"b":"x","c":[1,{"d":null}]} "#)
            .expect("one object");
        assert_eq!(map.len(), 3);
    }

    #[test]
    fn a_repeated_key_is_refused_at_any_depth() {
        assert_eq!(
            parse_strict_object(r#"{"action":"tap","id":1,"id":2}"#),
            Err(StrictJsonError::DuplicateKey)
        );
        assert_eq!(
            parse_strict_object(r#"{"steps":[{"tap":"a","tap":"b"}]}"#),
            Err(StrictJsonError::DuplicateKey)
        );
    }

    #[test]
    fn prose_arrays_fences_and_trailing_text_are_not_one_object() {
        assert_eq!(
            parse_strict_object("Tap 1"),
            Err(StrictJsonError::NotSingleObject)
        );
        assert_eq!(
            parse_strict_object("[{}]"),
            Err(StrictJsonError::NotSingleObject)
        );
        assert_eq!(
            parse_strict_object(r#"{"a":1} {"b":2}"#),
            Err(StrictJsonError::Malformed)
        );
        assert_eq!(
            parse_strict_object(r#"{"a":1"#),
            Err(StrictJsonError::NotSingleObject)
        );
    }
}
