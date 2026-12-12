//! JSON tool-argument readers shared by the built-in tools and the pilot MCP
//! server, so both read arguments the same way.

use serde_json::Value;

/// Required string argument of a tool call.
pub(crate) fn required_str(args: &Value, key: &str) -> Result<String, String> {
    args.get(key)
        .and_then(Value::as_str)
        .map(str::to_owned)
        .ok_or_else(|| format!("missing required string argument: {key}"))
}

/// Optional string argument, blank treated as absent.
pub(crate) fn optional_str(args: &Value, key: &str) -> Option<String> {
    args.get(key)
        .and_then(Value::as_str)
        .map(str::to_owned)
        .filter(|value| !value.trim().is_empty())
}

/// Optional unsigned integer argument.
pub(crate) fn optional_u32(args: &Value, key: &str) -> Option<u32> {
    args.get(key)
        .and_then(Value::as_u64)
        .and_then(|value| u32::try_from(value).ok())
}

/// Optional signed integer argument.
pub(crate) fn optional_i32(args: &Value, key: &str) -> Option<i32> {
    args.get(key)
        .and_then(Value::as_i64)
        .and_then(|value| i32::try_from(value).ok())
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::{optional_i32, optional_str, optional_u32, required_str};

    #[test]
    fn required_str_reports_the_missing_key() {
        let args = json!({"path": "a.rs"});
        assert_eq!(required_str(&args, "path").as_deref(), Ok("a.rs"));
        assert_eq!(
            required_str(&args, "other"),
            Err("missing required string argument: other".to_owned())
        );
    }

    #[test]
    fn optional_str_treats_blank_as_absent() {
        let args = json!({"a": "x", "b": "  ", "c": 3});
        assert_eq!(optional_str(&args, "a").as_deref(), Some("x"));
        assert_eq!(optional_str(&args, "b"), None);
        assert_eq!(optional_str(&args, "c"), None);
        assert_eq!(optional_str(&args, "d"), None);
    }

    #[test]
    fn integer_readers_reject_out_of_range_and_wrong_types() {
        let args = json!({"n": 7, "big": 5_000_000_000u64, "neg": -3, "s": "7"});
        assert_eq!(optional_u32(&args, "n"), Some(7));
        assert_eq!(optional_u32(&args, "big"), None);
        assert_eq!(optional_u32(&args, "s"), None);
        assert_eq!(optional_i32(&args, "neg"), Some(-3));
        assert_eq!(optional_i32(&args, "big"), None);
    }
}
