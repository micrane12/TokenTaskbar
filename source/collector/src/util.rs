//! Small helpers shared by every module: time, JSON access with Python-like
//! truthiness (the data formats were designed around the original Python
//! collector), and ISO-8601 parsing.
use serde_json::{Map, Value};
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

pub type Obj = Map<String, Value>;

pub fn now() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

pub fn home() -> PathBuf {
    std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
}

/// Python truthiness of an optional JSON value (missing counts as falsy).
pub fn truthy(v: Option<&Value>) -> bool {
    match v {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_f64().map_or(true, |f| f != 0.0),
        Some(Value::String(s)) => !s.is_empty(),
        Some(Value::Array(a)) => !a.is_empty(),
        Some(Value::Object(o)) => !o.is_empty(),
    }
}

/// Python `float(value)` for numbers, booleans and numeric strings.
pub fn to_f64(v: &Value) -> Option<f64> {
    match v {
        Value::Number(n) => n.as_f64(),
        Value::Bool(b) => Some(if *b { 1.0 } else { 0.0 }),
        Value::String(s) => s.trim().parse::<f64>().ok(),
        _ => None,
    }
}

/// `float(obj.get(key) or 0)`, with unparseable values as `None`.
pub fn float_or_zero(o: &Obj, key: &str) -> Option<f64> {
    let v = o.get(key);
    if truthy(v) {
        to_f64(v.unwrap())
    } else {
        Some(0.0)
    }
}

pub fn get_str<'a>(o: &'a Obj, key: &str) -> &'a str {
    o.get(key).and_then(Value::as_str).unwrap_or("")
}

/// `str(value)` the way Python prints JSON scalars; used for identity keys.
pub fn py_str(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Bool(true) => "True".into(),
        Value::Bool(false) => "False".into(),
        Value::Null => "None".into(),
        other => other.to_string(),
    }
}

pub fn obj(v: Option<&Value>) -> Option<&Obj> {
    v.and_then(Value::as_object)
}

pub fn num(f: f64) -> Value {
    serde_json::Number::from_f64(f).map_or(Value::Null, Value::Number)
}

/// Python's round(x, 1) (ties to even, as near as binary floats allow).
pub fn round1(x: f64) -> f64 {
    (x * 10.0).round_ties_even() / 10.0
}

fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn digits(b: &[u8], at: usize, n: usize) -> Option<i64> {
    let s = b.get(at..at + n)?;
    let mut v = 0i64;
    for c in s {
        if !c.is_ascii_digit() {
            return None;
        }
        v = v * 10 + (c - b'0') as i64;
    }
    Some(v)
}

/// ISO-8601 date/time (as written by Claude Code, Codex and the provider APIs)
/// to epoch seconds. A missing offset is read as UTC.
pub fn parse_iso(text: &str) -> Option<f64> {
    let b = text.trim().as_bytes();
    let (y, mo, d) = (digits(b, 0, 4)?, digits(b, 5, 2)?, digits(b, 8, 2)?);
    if b.get(4) != Some(&b'-') || b.get(7) != Some(&b'-') || !(1..=12).contains(&mo) || !(1..=31).contains(&d) {
        return None;
    }
    let mut secs = 0.0;
    let mut i;
    if b.len() > 10 {
        if !matches!(b[10], b'T' | b't' | b' ') {
            return None;
        }
        let h = digits(b, 11, 2)?;
        i = 13;
        let mut mi = 0;
        let mut s = 0;
        if b.get(i) == Some(&b':') {
            mi = digits(b, i + 1, 2)?;
            i += 3;
            if b.get(i) == Some(&b':') {
                s = digits(b, i + 1, 2)?;
                i += 3;
            }
        }
        if h > 24 || mi > 59 || s > 60 {
            return None;
        }
        secs = (h * 3600 + mi * 60 + s) as f64;
        if matches!(b.get(i), Some(b'.') | Some(b',')) {
            let start = i + 1;
            i = start;
            while i < b.len() && b[i].is_ascii_digit() {
                i += 1;
            }
            if i == start {
                return None;
            }
            let frac = std::str::from_utf8(&b[start..i]).ok()?;
            secs += format!("0.{frac}").parse::<f64>().ok()?;
        }
        match b.get(i) {
            None => {}
            Some(b'Z') | Some(b'z') if i + 1 == b.len() => {}
            Some(&sign @ (b'+' | b'-')) => {
                let oh = digits(b, i + 1, 2)?;
                let mut j = i + 3;
                if b.get(j) == Some(&b':') {
                    j += 1;
                }
                let om = digits(b, j, 2)?;
                j += 2;
                let mut os = 0;
                if b.get(j) == Some(&b':') {
                    os = digits(b, j + 1, 2)?;
                    j += 3;
                }
                if j != b.len() {
                    return None;
                }
                let offset = (oh * 3600 + om * 60 + os) as f64;
                secs -= if sign == b'+' { offset } else { -offset };
            }
            _ => return None,
        }
    }
    Some(days_from_civil(y, mo, d) as f64 * 86400.0 + secs)
}

/// Epoch seconds from a number (seconds or milliseconds) or an ISO string.
pub fn epoch(v: &Value) -> Option<f64> {
    match v {
        Value::Number(_) | Value::Bool(_) => {
            let f = to_f64(v)?;
            Some(if f > 1e11 { f / 1000.0 } else { f })
        }
        Value::String(s) => parse_iso(s),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn iso_forms() {
        assert_eq!(parse_iso("1970-01-01T00:00:00Z"), Some(0.0));
        assert_eq!(parse_iso("2026-09-17T05:42:00.500Z"), Some(1789623720.5));
        assert_eq!(parse_iso("2026-09-17T15:42:00+10:00"), Some(1789623720.0));
        assert_eq!(parse_iso("2026-09-17T05:42:00"), Some(1789623720.0));
        assert_eq!(parse_iso("2026-09-17"), Some(1789603200.0));
        assert_eq!(parse_iso("nonsense"), None);
    }

    #[test]
    fn truthiness() {
        assert!(!truthy(Some(&Value::from(0))));
        assert!(truthy(Some(&Value::from("x"))));
        assert!(!truthy(None));
    }
}
