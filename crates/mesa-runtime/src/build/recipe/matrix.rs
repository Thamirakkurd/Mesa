//! A job that GitHub runs several times, once for each system or kind of phone.

use serde_json::{Map, Value};

use super::expression::{join, to_text};

/// The one of all kinds that fits this phone.
pub fn choose(matrix: &Value) -> Map<String, Value> {
    let kinds = kinds(matrix);
    let best = kinds.iter().rev().max_by_key(|kind| worth(kind));
    best.cloned().unwrap_or_default()
}

fn worth(kind: &Map<String, Value>) -> i32 {
    let text = Value::Object(kind.clone()).to_string().to_lowercase();
    let has = |words: &[&str]| i32::from(words.iter().any(|word| text.contains(word)));
    4 * has(&["arm64", "aarch64"]) + has(&["ubuntu", "linux", "android"])
        - 8 * has(&["windows", "macos", "ios"])
}

fn kinds(matrix: &Value) -> Vec<Map<String, Value>> {
    let Some(matrix) = matrix.as_object() else {
        return Vec::new();
    };
    let mut kinds = vec![Map::new()];
    for (name, values) in matrix {
        let is_list = name != "include" && name != "exclude";
        let Some(values) = values.as_array().filter(|_| is_list) else {
            continue;
        };
        let with = |kind: &Map<String, Value>| {
            let one = |value: &Value| join(kind, &Map::from_iter([(name.clone(), value.clone())]));
            values.iter().map(one).collect::<Vec<_>>()
        };
        kinds = kinds.iter().flat_map(with).collect();
    }
    let listed = |name: &str| {
        let list = matrix
            .get(name)
            .and_then(Value::as_array)
            .into_iter()
            .flatten();
        list.filter_map(Value::as_object)
            .cloned()
            .collect::<Vec<_>>()
    };
    let is_in = |some: &Map<String, Value>, kind: &Map<String, Value>| {
        some.iter().all(|(name, value)| {
            kind.get(name)
                .is_some_and(|own| to_text(own) == to_text(value))
        })
    };
    kinds.retain(|kind| !listed("exclude").iter().any(|out| is_in(out, kind)));
    let own = kinds.clone();
    for more in listed("include") {
        // It adds to those that it does not contradict, or is a kind of its own.
        let mut is_new = true;
        for (kind, first) in kinds.iter_mut().zip(&own) {
            let known = more.iter().filter(|(name, _)| first.contains_key(*name));
            if !first.is_empty()
                && is_in(&known.map(|(a, b)| (a.clone(), b.clone())).collect(), first)
            {
                *kind = join(kind, &more);
                is_new = false;
            }
        }
        if is_new {
            kinds.push(more);
        }
    }
    kinds.retain(|kind| !kind.is_empty());
    kinds
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn the_kind_for_this_phone_is_taken() {
        let fits = |matrix: Value| Value::Object(choose(&matrix));
        assert_eq!(fits(Value::Null), json!({}));
        assert_eq!(
            fits(json!({"abi": ["x86_64", "arm64-v8a"], "type": ["Release", "Debug"]})),
            json!({"abi": "arm64-v8a", "type": "Release"})
        );
        assert_eq!(
            fits(
                json!({"include": [{"os": "windows-latest"}, {"os": "ubuntu-latest", "to": "android"}]})
            ),
            json!({"os": "ubuntu-latest", "to": "android"})
        );
        assert_eq!(
            fits(
                json!({"os": ["macos-15", "ubuntu-24.04"], "include": [{"os": "ubuntu-24.04", "flags": "-x"}]})
            ),
            json!({"os": "ubuntu-24.04", "flags": "-x"})
        );
        assert_eq!(
            fits(json!({"api": [29, 34], "exclude": [{"api": 29}]})),
            json!({"api": 34})
        );
    }
}
