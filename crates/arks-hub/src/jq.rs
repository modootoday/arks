//! Lightweight pure-Rust `--jq` JSON query evaluator for `arks-hub` CLI outputs.
//!
//! Supports `.`, `.key`, `.a.b`, `.[]`, `.[N]`, `.[].key`, `length`, `keys`, and `|` pipes
//! without spawning an external `jq` binary.

use serde_json::Value;

/// Evaluate a jq-like pipeline expression against a JSON [`Value`].
pub fn eval_jq(input: &Value, expr: &str) -> Result<Vec<Value>, String> {
    let trimmed = expr.trim();
    if trimmed.is_empty() || trimmed == "." {
        return Ok(vec![input.clone()]);
    }
    let mut current = vec![input.clone()];
    for stage in trimmed.split('|') {
        let stage = stage.trim();
        if stage.is_empty() || stage == "." {
            continue;
        }
        let mut next = Vec::new();
        for val in &current {
            apply_stage(val, stage, &mut next)?;
        }
        current = next;
    }
    Ok(current)
}

/// Format evaluated jq results into newline-delimited CLI output (unquoted strings, JSON otherwise).
pub fn format_jq_results(values: &[Value]) -> String {
    let mut lines = Vec::with_capacity(values.len());
    for v in values {
        match v {
            Value::String(s) => lines.push(s.clone()),
            other => lines.push(serde_json::to_string(other).unwrap_or_default()),
        }
    }
    lines.join("\n")
}

fn apply_stage(val: &Value, stage: &str, out: &mut Vec<Value>) -> Result<(), String> {
    match stage {
        "length" => {
            let len = match val {
                Value::Array(a) => a.len(),
                Value::Object(m) => m.len(),
                Value::String(s) => s.chars().count(),
                Value::Null => 0,
                _ => return Err(format!("jq: cannot take length of {val}")),
            };
            out.push(Value::from(len as u64));
            return Ok(());
        }
        "keys" => {
            let keys = match val {
                Value::Object(m) => m.keys().cloned().map(Value::String).collect::<Vec<_>>(),
                Value::Array(a) => (0..a.len()).map(|i| Value::from(i as u64)).collect(),
                _ => return Err(format!("jq: cannot take keys of {val}")),
            };
            out.push(Value::Array(keys));
            return Ok(());
        }
        _ => {}
    }

    if !stage.starts_with('.') {
        return Err(format!("jq: unsupported filter stage '{stage}'"));
    }

    // Tokenize `.a.b[0][].c` into segments.
    let mut work = vec![val.clone()];
    let chars: Vec<char> = stage.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == '.' {
            i += 1;
            if i >= chars.len() || chars[i] == '[' {
                continue;
            }
            let start = i;
            while i < chars.len() && chars[i] != '.' && chars[i] != '[' {
                i += 1;
            }
            let key: String = chars[start..i].iter().collect();
            let mut next = Vec::new();
            for item in &work {
                match item {
                    Value::Object(map) => {
                        next.push(map.get(&key).cloned().unwrap_or(Value::Null));
                    }
                    Value::Null => next.push(Value::Null),
                    _ => return Err(format!("jq: cannot index non-object with '.{key}'")),
                }
            }
            work = next;
        } else if chars[i] == '[' {
            i += 1;
            let start = i;
            while i < chars.len() && chars[i] != ']' {
                i += 1;
            }
            if i >= chars.len() {
                return Err("jq: unclosed '['".into());
            }
            let inner: String = chars[start..i].iter().collect();
            i += 1; // skip ']'
            let mut next = Vec::new();
            if inner.is_empty() {
                for item in &work {
                    match item {
                        Value::Array(arr) => next.extend(arr.iter().cloned()),
                        Value::Object(map) => next.extend(map.values().cloned()),
                        _ => return Err("jq: cannot iterate over scalar with '[]'".into()),
                    }
                }
            } else if let Ok(idx) = inner.parse::<usize>() {
                for item in &work {
                    match item {
                        Value::Array(arr) => {
                            next.push(arr.get(idx).cloned().unwrap_or(Value::Null));
                        }
                        _ => return Err(format!("jq: cannot index non-array with '[{idx}]'")),
                    }
                }
            } else {
                let key = inner.trim_matches('"').trim_matches('\'');
                for item in &work {
                    match item {
                        Value::Object(map) => {
                            next.push(map.get(key).cloned().unwrap_or(Value::Null));
                        }
                        _ => return Err(format!("jq: cannot index non-object with '[{inner}]'")),
                    }
                }
            }
            work = next;
        } else {
            return Err(format!(
                "jq: unexpected character '{}' in '{stage}'",
                chars[i]
            ));
        }
    }
    out.extend(work);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn evaluates_paths_arrays_pipes_length_and_keys() {
        let doc = json!({
            "items": [
                {"id": 1, "title": "Alpha"},
                {"id": 2, "title": "Beta"}
            ],
            "meta": {"total": 2}
        });
        let titles = eval_jq(&doc, ".items[].title").unwrap();
        assert_eq!(format_jq_results(&titles), "Alpha\nBeta");

        let first = eval_jq(&doc, ".items[0].id").unwrap();
        assert_eq!(format_jq_results(&first), "1");

        let piped = eval_jq(&doc, ".items | length").unwrap();
        assert_eq!(format_jq_results(&piped), "2");

        let keys = eval_jq(&doc, ".meta | keys | .[0]").unwrap();
        assert_eq!(format_jq_results(&keys), "total");
    }
}
