//! Canonical JSON and checksums, byte-compatible with the Ruby tooling
//! (`Semalume::CanonicalJSON` / Parsanol's `canonical_json`) and the shared
//! conformance fixture `grammars/conformance/canonical-json.json`: keys sorted
//! by Unicode code point, no insignificant whitespace, UTF-8 strings, integers
//! only within the IEEE-754 safe range (+/- (2**53 - 1)).

use serde_json::Value;
use sha2::{Digest, Sha256};

pub const MAX_SAFE_INTEGER: i64 = 9_007_199_254_740_991;

/// Validates a JSON value against the normative canonical JSON profile.
pub fn validate(value: &Value) -> Result<(), String> {
    match value {
        Value::Number(number) => {
            if let Some(integer) = number.as_i64() {
                if !(-MAX_SAFE_INTEGER..=MAX_SAFE_INTEGER).contains(&integer) {
                    return Err(format!(
                        "canonical JSON integers must be within the safe range (+/-{MAX_SAFE_INTEGER}), got {integer}"
                    ));
                }
                Ok(())
            } else if let Some(integer) = number.as_u64() {
                if integer > MAX_SAFE_INTEGER as u64 {
                    return Err(format!(
                        "canonical JSON integers must be within the safe range (+/-{MAX_SAFE_INTEGER}), got {integer}"
                    ));
                }
                Ok(())
            } else {
                Err(format!(
                    "canonical JSON forbids floating-point numbers, got {number}"
                ))
            }
        }
        Value::Array(items) => {
            for (index, item) in items.iter().enumerate() {
                validate(item).map_err(|error| format!("{error} (at [{index}])"))?;
            }
            Ok(())
        }
        Value::Object(map) => {
            for (key, item) in map {
                validate(item).map_err(|error| format!("{error} (at .{key})"))?;
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

pub fn canonical_json(value: &Value) -> String {
    let mut out = String::new();
    write_value(value, &mut out);
    out
}

fn write_value(value: &Value, out: &mut String) {
    match value {
        Value::Null => out.push_str("null"),
        Value::Bool(true) => out.push_str("true"),
        Value::Bool(false) => out.push_str("false"),
        Value::Number(number) => out.push_str(&number.to_string()),
        Value::String(text) => write_string(text, out),
        Value::Array(items) => {
            out.push('[');
            for (index, item) in items.iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                write_value(item, out);
            }
            out.push(']');
        }
        Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            out.push('{');
            for (index, key) in keys.iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                write_string(key, out);
                out.push(':');
                write_value(&map[*key], out);
            }
            out.push('}');
        }
    }
}

fn write_string(text: &str, out: &mut String) {
    out.push('"');
    for character in text.chars() {
        match character {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\u{08}' => out.push_str("\\b"),
            '\u{0c}' => out.push_str("\\f"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            other if (other as u32) < 0x20 => {
                out.push_str(&format!("\\u{:04x}", other as u32));
            }
            other => out.push(other),
        }
    }
    out.push('"');
}

pub fn checksum(envelope: &Value, excluded: &[&str]) -> String {
    let mut out = String::new();
    match envelope {
        Value::Object(map) => {
            let mut keys: Vec<&String> = map
                .keys()
                .filter(|key| !excluded.contains(&key.as_str()))
                .collect();
            keys.sort();
            out.push('{');
            for (index, key) in keys.iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                write_string(key, &mut out);
                out.push(':');
                write_value(&map[*key], &mut out);
            }
            out.push('}');
        }
        other => write_value(other, &mut out),
    }
    let digest = Sha256::digest(out.as_bytes());
    let mut hex = String::with_capacity(digest.len() * 2);
    for byte in digest {
        use std::fmt::Write;
        let _ = write!(hex, "{byte:02x}");
    }
    format!("sha256:{hex}")
}
