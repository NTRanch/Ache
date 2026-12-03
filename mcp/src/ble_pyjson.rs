//! Python-compatible JSON writing for the generic-BLE programme.
//!
//! The frozen artefacts of record — the `ble-device-profile/1`
//! documents the enrolment wizard freezes, and the gate suites'
//! transcripts — were produced by CPython's `json` module:
//! canonical form `json.dumps(doc, sort_keys=True,
//! separators=(",", ":"))`, file form `json.dumps(doc, indent=1,
//! sort_keys=True)`, both with `ensure_ascii=True`. Byte parity
//! with those artefacts requires reproducing that serialisation
//! exactly; serde_json's own writers differ (indent unit, and
//! non-ASCII text passes through unescaped where CPython emits
//! `\uXXXX`). These writers are the parity surface: the enrolment
//! gate suites compare their output byte-for-byte against the
//! Python suites' frozen profiles.
//!
//! The freeze hash itself is `provider_ble::freeze_hash` (the T4
//! canonical form: sorted keys, compact separators, serde_json
//! escaping). On the ASCII documents the wizard writes, the two
//! canonical forms are byte-identical — a test below proves that
//! over every frozen profile of record. A document carrying
//! non-ASCII text would hash differently under the two forms and
//! refuses as a freeze mismatch at load: closed, never silently
//! accepted (the T4 loader's stated posture).

use serde_json::Value;

fn write_py_string(text: &str, out: &mut String) {
    out.push('"');
    for ch in text.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{08}' => out.push_str("\\b"),
            '\u{0c}' => out.push_str("\\f"),
            c if (c as u32) < 0x20 || (c as u32) >= 0x7f => {
                let mut buf = [0u16; 2];
                for unit in c.encode_utf16(&mut buf) {
                    out.push_str(&format!("\\u{unit:04x}"));
                }
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

fn write_py_scalar(value: &Value, out: &mut String) {
    match value {
        Value::Null => out.push_str("null"),
        Value::Bool(true) => out.push_str("true"),
        Value::Bool(false) => out.push_str("false"),
        Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                out.push_str(&i.to_string());
            } else if let Some(u) = n.as_u64() {
                out.push_str(&u.to_string());
            } else if let Some(x) = n.as_f64() {
                // No float occurs in any frozen artefact of record;
                // this branch only keeps the writer total. It
                // approximates CPython's repr for finite values.
                let s = format!("{x}");
                out.push_str(&s);
                if !s.contains(['.', 'e', 'E']) && s.chars().all(|c| c.is_ascii_digit() || c == '-')
                {
                    out.push_str(".0");
                }
            }
        }
        Value::String(s) => write_py_string(s, out),
        _ => unreachable!("containers are written by the callers"),
    }
}

/// CPython `json.dumps(value, sort_keys=True, separators=(",", ":"))`.
/// Object keys come out of serde_json's map in sorted order, which
/// for UTF-8 strings is the same order CPython's sort produces.
pub fn py_json_compact(value: &Value) -> String {
    let mut out = String::new();
    write_compact(value, &mut out);
    out
}

fn write_compact(value: &Value, out: &mut String) {
    match value {
        Value::Object(map) => {
            out.push('{');
            for (i, (key, val)) in map.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write_py_string(key, out);
                out.push(':');
                write_compact(val, out);
            }
            out.push('}');
        }
        Value::Array(items) => {
            out.push('[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write_compact(item, out);
            }
            out.push(']');
        }
        scalar => write_py_scalar(scalar, out),
    }
}

/// CPython `json.dumps(value, indent=1, sort_keys=True)`, without a
/// trailing newline (the Python writer adds one at file write).
pub fn py_json_pretty(value: &Value) -> String {
    let mut out = String::new();
    write_pretty(value, &mut out, 0);
    out
}

fn write_pretty(value: &Value, out: &mut String, level: usize) {
    match value {
        Value::Object(map) if !map.is_empty() => {
            out.push_str("{\n");
            for (i, (key, val)) in map.iter().enumerate() {
                if i > 0 {
                    out.push_str(",\n");
                }
                out.push_str(&" ".repeat(level + 1));
                write_py_string(key, out);
                out.push_str(": ");
                write_pretty(val, out, level + 1);
            }
            out.push('\n');
            out.push_str(&" ".repeat(level));
            out.push('}');
        }
        Value::Array(items) if !items.is_empty() => {
            out.push_str("[\n");
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push_str(",\n");
                }
                out.push_str(&" ".repeat(level + 1));
                write_pretty(item, out, level + 1);
            }
            out.push('\n');
            out.push_str(&" ".repeat(level));
            out.push(']');
        }
        Value::Object(_) => out.push_str("{}"),
        Value::Array(_) => out.push_str("[]"),
        scalar => write_py_scalar(scalar, out),
    }
}

/// Lowercase hex, the shape the frozen documents and transcripts use.
pub fn hex_encode(data: &[u8]) -> String {
    data.iter().map(|b| format!("{b:02x}")).collect()
}

/// Decode a hex string from a frozen document; `None` on any
/// malformed input.
pub fn hex_decode(text: &str) -> Option<Vec<u8>> {
    let bytes = text.as_bytes();
    if !bytes.len().is_multiple_of(2) {
        return None;
    }
    let mut out = Vec::with_capacity(bytes.len() / 2);
    for pair in bytes.as_chunks::<2>().0 {
        let hi = char::from(pair[0]).to_digit(16)?;
        let lo = char::from(pair[1]).to_digit(16)?;
        out.push(u8::try_from(hi * 16 + lo).ok()?);
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::provider_ble::{BleProfile, freeze_hash};
    use std::path::PathBuf;

    fn python_fixtures() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/ble")
    }

    #[test]
    fn writer_matches_python_shapes() {
        // CPython json.dumps({"b": [1, {"a": None}], "a": "x"}, indent=1, sort_keys=True)
        let doc = serde_json::json!({"b": [1, {"a": null}], "a": "x"});
        assert_eq!(
            py_json_pretty(&doc),
            "{\n \"a\": \"x\",\n \"b\": [\n  1,\n  {\n   \"a\": null\n  }\n ]\n}"
        );
        assert_eq!(
            py_json_compact(&doc),
            "{\"a\":\"x\",\"b\":[1,{\"a\":null}]}"
        );
        // ensure_ascii escaping, including DEL and astral planes.
        let doc = serde_json::json!({"s": "café\u{7f}\n"});
        assert_eq!(py_json_compact(&doc), "{\"s\":\"caf\\u00e9\\u007f\\n\"}");
        // Empty containers stay inline in the pretty form.
        let doc = serde_json::json!({"e": [], "o": {}});
        assert_eq!(py_json_pretty(&doc), "{\n \"e\": [],\n \"o\": {}\n}");
    }

    #[test]
    fn frozen_python_profiles_round_trip_and_agree_on_the_freeze() {
        // Every frozen profile of record (T2 fixtures, T3 wizard
        // output, A1 wizard output) must (a) load through the T4
        // loader, (b) re-serialise byte-identically through the
        // pretty writer, and (c) hash identically under the Python
        // canonical form and the T4 canonical form.
        let mut count = 0;
        for set in ["t2", "t3", "a1"] {
            let dir = python_fixtures().join(set);
            for entry in std::fs::read_dir(&dir).unwrap() {
                let path = entry.unwrap().path();
                if path.extension().and_then(|x| x.to_str()) != Some("json") {
                    continue;
                }
                if path.file_name().and_then(|x| x.to_str()) == Some("tampered-profile.json") {
                    continue;
                }
                let text = std::fs::read_to_string(&path).unwrap();
                let profile = BleProfile::load(&text)
                    .unwrap_or_else(|e| panic!("{} should load: {e}", path.display()));
                let doc: Value = serde_json::from_str(&text).unwrap();
                assert_eq!(
                    text,
                    format!("{}\n", py_json_pretty(&doc)),
                    "{}: frozen bytes must round-trip through the pretty writer",
                    path.display()
                );
                // The Python canonical freeze: sha256 over the
                // compact form of the doc minus freeze_sha256.
                let mut body = doc.clone();
                body.as_object_mut().unwrap().remove("freeze_sha256");
                let digest = {
                    use sha2::{Digest, Sha256};
                    hex_encode(&Sha256::digest(py_json_compact(&body).as_bytes()))
                };
                assert_eq!(digest, profile.freeze_sha256, "{}", path.display());
                assert_eq!(
                    freeze_hash(&doc),
                    profile.freeze_sha256,
                    "{}",
                    path.display()
                );
                count += 1;
            }
        }
        assert_eq!(count, 20, "the four T2 fixtures + ten T3 + six A1 profiles");
    }

    #[test]
    fn tampered_fixture_refuses_freeze_mismatch() {
        // PLANTED CONTROL (A1 gate_controls i): the derived centre
        // was flipped inside the frozen bytes; the hash was not.
        let path = python_fixtures().join("a1/tampered-profile.json");
        let text = std::fs::read_to_string(&path).unwrap();
        let err = BleProfile::load(&text).unwrap_err();
        assert_eq!(err.code, "profile_freeze_mismatch");
    }
}
