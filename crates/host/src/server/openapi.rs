//! Minimal YAML-to-JSON loader for the checked-in `docs/openapi.yaml` specification.
//! Keeps zero extra crate dependencies while serving `GET /v1/openapi.json` directly
//! from the authoritative checked-in YAML file.
use serde_json::{Map, Number, Value};
use std::sync::LazyLock;

pub(crate) const OPENAPI_YAML: &str = include_str!("../../../../docs/openapi.yaml");

pub(crate) static OPENAPI_VALUE: LazyLock<Value> = LazyLock::new(|| {
    parse_yaml(OPENAPI_YAML).expect("checked-in docs/openapi.yaml must be valid OpenAPI YAML")
});

pub(crate) static OPENAPI_JSON: LazyLock<Vec<u8>> = LazyLock::new(|| {
    serde_json::to_vec(&*OPENAPI_VALUE).expect("serialize checked-in OpenAPI JSON")
});

struct Line<'a> {
    indent: usize,
    text: &'a str,
}

fn parse_yaml(source: &str) -> Result<Value, String> {
    let mut lines = Vec::new();
    for raw in source.lines() {
        let trimmed_end = raw.trim_end_matches('\r');
        let trimmed = trimmed_end.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let indent = trimmed_end.bytes().take_while(|b| *b == b' ').count();
        lines.push(Line {
            indent,
            text: &trimmed_end[indent..],
        });
    }
    let mut idx = 0usize;
    let value = parse_block(&lines, &mut idx, 0)?;
    if idx != lines.len() {
        return Err(format!("unexpected trailing YAML at line index {idx}"));
    }
    Ok(value)
}

fn parse_block(lines: &[Line<'_>], idx: &mut usize, min_indent: usize) -> Result<Value, String> {
    if *idx >= lines.len() || lines[*idx].indent < min_indent {
        return Ok(Value::Null);
    }
    let indent = lines[*idx].indent;
    if lines[*idx].text == "-" || lines[*idx].text.starts_with("- ") {
        parse_seq(lines, idx, indent)
    } else {
        parse_map(lines, idx, indent)
    }
}

fn parse_seq(lines: &[Line<'_>], idx: &mut usize, indent: usize) -> Result<Value, String> {
    let mut items = Vec::new();
    while *idx < lines.len() && lines[*idx].indent == indent {
        let text = lines[*idx].text;
        let rest = if text == "-" {
            ""
        } else if let Some(after) = text.strip_prefix("- ") {
            after
        } else {
            break;
        };
        *idx += 1;
        if rest.is_empty() {
            let item = parse_block(lines, idx, indent + 1)?;
            items.push(item);
        } else if let Some((k, v)) = split_key_value(rest) {
            let mut map = Map::new();
            let entry_indent = indent + 2;
            let first_val = parse_entry_value(lines, idx, entry_indent, v)?;
            map.insert(unquote_key(k)?, first_val);
            parse_map_into(lines, idx, entry_indent, &mut map)?;
            items.push(Value::Object(map));
        } else {
            items.push(parse_scalar(rest)?);
        }
    }
    Ok(Value::Array(items))
}

fn parse_map(lines: &[Line<'_>], idx: &mut usize, indent: usize) -> Result<Value, String> {
    let mut map = Map::new();
    parse_map_into(lines, idx, indent, &mut map)?;
    Ok(Value::Object(map))
}

fn parse_map_into(
    lines: &[Line<'_>],
    idx: &mut usize,
    indent: usize,
    map: &mut Map<String, Value>,
) -> Result<(), String> {
    while *idx < lines.len() && lines[*idx].indent == indent {
        let text = lines[*idx].text;
        if text == "-" || text.starts_with("- ") {
            break;
        }
        let Some((k, v)) = split_key_value(text) else {
            return Err(format!("invalid YAML mapping entry: {text}"));
        };
        *idx += 1;
        let key = unquote_key(k)?;
        let value = parse_entry_value(lines, idx, indent, v)?;
        map.insert(key, value);
    }
    Ok(())
}

fn parse_entry_value(
    lines: &[Line<'_>],
    idx: &mut usize,
    key_indent: usize,
    raw_value: &str,
) -> Result<Value, String> {
    let value = raw_value.trim();
    if value.is_empty() {
        if *idx < lines.len() && lines[*idx].indent > key_indent {
            parse_block(lines, idx, key_indent + 1)
        } else {
            Ok(Value::Null)
        }
    } else if value == ">" || value == "|" {
        let fold = value == ">";
        let mut parts = Vec::new();
        while *idx < lines.len() && lines[*idx].indent > key_indent {
            parts.push(lines[*idx].text);
            *idx += 1;
        }
        Ok(Value::String(parts.join(if fold { " " } else { "\n" })))
    } else {
        parse_scalar(value)
    }
}

fn split_key_value(text: &str) -> Option<(&str, &str)> {
    let bytes = text.as_bytes();
    let mut in_single = false;
    let mut in_double = false;
    let mut escaped = false;
    for (i, &b) in bytes.iter().enumerate() {
        if escaped {
            escaped = false;
            continue;
        }
        match b {
            b'\\' if in_double => escaped = true,
            b'"' if !in_single => in_double = !in_double,
            b'\'' if !in_double => in_single = !in_single,
            b':' if !in_single && !in_double => {
                let next_ok = i + 1 == bytes.len() || bytes[i + 1] == b' ';
                if next_ok {
                    return Some((&text[..i], text[i + 1..].trim_start()));
                }
            }
            _ => {}
        }
    }
    None
}

fn unquote_key(raw: &str) -> Result<String, String> {
    let s = raw.trim();
    if s.starts_with('"') && s.ends_with('"') && s.len() >= 2 {
        serde_json::from_str::<String>(s).map_err(|e| format!("invalid quoted key {s}: {e}"))
    } else if s.starts_with('\'') && s.ends_with('\'') && s.len() >= 2 {
        Ok(s[1..s.len() - 1].replace("''", "'"))
    } else {
        Ok(s.to_owned())
    }
}

fn parse_scalar(raw: &str) -> Result<Value, String> {
    let s = raw.trim();
    if s == "[]" {
        return Ok(Value::Array(Vec::new()));
    }
    if s == "{}" {
        return Ok(Value::Object(Map::new()));
    }
    if s.starts_with('[') && s.ends_with(']') {
        let inner = s[1..s.len() - 1].trim();
        if inner.is_empty() {
            return Ok(Value::Array(Vec::new()));
        }
        let mut items = Vec::new();
        for part in split_flow(inner) {
            items.push(parse_scalar(part)?);
        }
        return Ok(Value::Array(items));
    }
    if s.starts_with('"') && s.ends_with('"') && s.len() >= 2 {
        return serde_json::from_str::<String>(s)
            .map(Value::String)
            .map_err(|e| format!("invalid string {s}: {e}"));
    }
    if s.starts_with('\'') && s.ends_with('\'') && s.len() >= 2 {
        return Ok(Value::String(s[1..s.len() - 1].replace("''", "'")));
    }
    match s {
        "true" => Ok(Value::Bool(true)),
        "false" => Ok(Value::Bool(false)),
        "null" | "~" => Ok(Value::Null),
        _ => {
            if let Ok(n) = s.parse::<i64>() {
                Ok(Value::Number(Number::from(n)))
            } else if let Ok(n) = s.parse::<f64>()
                && let Some(num) = Number::from_f64(n)
            {
                Ok(Value::Number(num))
            } else {
                Ok(Value::String(s.to_owned()))
            }
        }
    }
}

fn split_flow(inner: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut start = 0;
    let mut in_single = false;
    let mut in_double = false;
    let mut escaped = false;
    for (i, b) in inner.bytes().enumerate() {
        if escaped {
            escaped = false;
            continue;
        }
        match b {
            b'\\' if in_double => escaped = true,
            b'"' if !in_single => in_double = !in_double,
            b'\'' if !in_double => in_single = !in_single,
            b',' if !in_single && !in_double => {
                parts.push(inner[start..i].trim());
                start = i + 1;
            }
            _ => {}
        }
    }
    if start <= inner.len() {
        let tail = inner[start..].trim();
        if !tail.is_empty() {
            parts.push(tail);
        }
    }
    parts
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checked_in_openapi_yaml_parses_to_valid_3_1_json() {
        let spec = &*OPENAPI_VALUE;
        assert_eq!(spec["openapi"], "3.1.0");
        assert!(spec["paths"].is_object());
        assert!(spec["components"]["securitySchemes"]["BearerAuth"].is_object());
        let roundtrip: Value = serde_json::from_slice(&OPENAPI_JSON).unwrap();
        assert_eq!(roundtrip, *spec);
    }
}
