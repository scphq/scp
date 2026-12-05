use super::*;
use regex::Regex;

pub(super) type Result<T> = std::result::Result<T, Error>;
#[derive(Debug)]
pub(super) struct Error {
    pub(super) code: String,
    pub(super) message: String,
    pub(super) retry: Option<i64>,
    pub(super) details: Option<Value>,
}
impl Error {
    pub fn new(code: &str, message: &str) -> Self {
        Self {
            code: code.into(),
            message: message.into(),
            retry: None,
            details: None,
        }
    }
    pub fn rate(message: &str, retry: i64) -> Self {
        Self {
            code: "rate_limited".into(),
            message: message.into(),
            retry: Some(retry.max(1)),
            details: None,
        }
    }
    pub fn wire(&self) -> Value {
        let number = match self.code.as_str() {
            "invalid_params" => -32602,
            "method_not_found" => -32601,
            _ => -32000,
        };
        let mut data = json!({"code":self.code});
        if let Some(retry) = self.retry {
            data["retry_after"] = if retry == i64::MAX {
                Value::Null
            } else {
                json!(retry)
            };
        }
        if let Some(details) = &self.details
            && let Some(map) = details.as_object()
        {
            for (key, value) in map {
                data[key] = value.clone();
            }
        }
        json!({"code":number,"message":self.message,"data":data})
    }
}
impl From<scp_relay_store::StoreError> for Error {
    fn from(_: scp_relay_store::StoreError) -> Self {
        Self::new("unavailable", "storage unavailable")
    }
}
pub(super) fn invalid(message: &str) -> Error {
    Error::new("invalid_params", message)
}
pub(super) fn string<'a>(v: &'a Value, key: &str) -> &'a str {
    v.get(key).and_then(Value::as_str).unwrap_or("")
}
pub(super) fn fields(e: &Endpoint) -> Value {
    serde_json::from_str(&e.fields).unwrap_or_else(|_| json!({}))
}
/// `value` with every whitespace run, newlines included, as one space, as a one-line field is
/// stored; whitespace is what a JavaScript `\s` matches, so both hubs store the same text
pub(super) fn one_line(value: Option<&Value>) -> Option<Value> {
    let space = |c: char| {
        matches!(
            c,
            '\t'..='\r' | ' ' | '\u{a0}' | '\u{1680}' | '\u{2028}' | '\u{2029}'
        ) || matches!(
            c,
            '\u{2000}'..='\u{200a}' | '\u{202f}' | '\u{205f}' | '\u{3000}' | '\u{feff}'
        )
    };
    value.map(|v| {
        v.as_str().map_or_else(
            || v.clone(),
            |s| {
                json!(
                    s.split(space)
                        .filter(|part| !part.is_empty())
                        .collect::<Vec<_>>()
                        .join(" ")
                )
            },
        )
    })
}
pub(super) fn text(value: Option<&Value>, name: &str, max: usize) -> Result<Value> {
    match value {
        None | Some(Value::Null) => Ok(Value::Null),
        Some(Value::String(s)) => {
            let cleaned: String = s
                .chars()
                .filter(|c| (!c.is_control() || matches!(c, '\n' | '\r' | '\t')) && !matches!(*c, '\u{ad}'|'\u{61c}'|'\u{180e}'|'\u{200b}'|'\u{200e}'|'\u{200f}'|'\u{202a}'..='\u{202e}'|'\u{2060}'..='\u{2064}'|'\u{2066}'..='\u{206f}'|'\u{feff}'|'\u{fff9}'..='\u{fffb}'|'\u{e0001}'|'\u{e0020}'..='\u{e007f}'))
                .collect();
            let cleaned = cleaned.trim();
            if cleaned.encode_utf16().count() > max {
                return Err(Error::new(
                    "too_large",
                    &format!("{name} exceeds {max} characters"),
                ));
            }
            Ok(json!(cleaned))
        }
        _ => Err(invalid(&format!("{name} must be a string"))),
    }
}
macro_rules! pattern {
    ($pattern:literal, $value:expr $(,)?) => {{
        static PATTERN: std::sync::LazyLock<regex::Regex> =
            std::sync::LazyLock::new(|| regex::Regex::new($pattern).expect("valid pattern"));
        PATTERN.is_match($value)
    }};
}
pub(super) use pattern;
pub(super) use scp_core::address::valid_handle as handle;
pub(super) fn labels(value: Option<&Value>, grant: Option<&Grant>) -> Result<Value> {
    let mut v = match value {
        None | Some(Value::Null) => json!({}),
        Some(v) if v.is_object() => v.clone(),
        _ => return Err(invalid("labels must be an object")),
    };
    if let Some(g) = grant {
        for (key, value) in &g.labels {
            v[key] = json!(value);
        }
    }
    let map = v
        .as_object()
        .ok_or_else(|| invalid("labels must be an object"))?;
    if map.len() > 16 {
        return Err(Error::new("too_large", "at most 16 labels"));
    }
    let keys: Vec<String> = map.keys().cloned().collect();
    for key in keys {
        if !scp_core::address::valid_label(&key) {
            return Err(invalid("invalid label name"));
        }
        v[&key] = text(v.get(&key), "label", 128)?
            .as_str()
            .map_or_else(|| json!(""), |s| json!(s));
    }
    Ok(v)
}
pub(super) fn server_fields(p: &Value) -> Result<()> {
    for key in scp_core::protocol::SERVER_FIELDS {
        if p.get(key).is_some() {
            return Err(invalid(&format!("{key} is set by the relay")));
        }
    }
    Ok(())
}
fn scanner() -> &'static [(String, Regex)] {
    static PATTERNS: std::sync::LazyLock<Vec<(String, Regex)>> = std::sync::LazyLock::new(|| {
        [
            ("implementation token",r"\b(?:scp|kre|kwt)_[A-Za-z0-9_-]{16,}"),
            ("relay grant",r"\bkrt_[0-9a-f]{64}\b"),
            ("anthropic key",r"\bsk-ant-[A-Za-z0-9_-]{20,}"),
            ("api key",r"\bsk-(?:proj-)?[A-Za-z0-9_-]{32,}"),
            ("github token",r"\b(?:gh[pousr]_[A-Za-z0-9]{30,}|github_pat_[A-Za-z0-9_]{40,})"),
            ("aws key",r"\b(?:AKIA|ASIA)[A-Z0-9]{16}\b"),
            ("private key",r"-----BEGIN [A-Z0-9 ]*PRIVATE KEY(?: BLOCK)?-----[\s\S]*?(?:-----END [A-Z0-9 ]*PRIVATE KEY(?: BLOCK)?-----|$)"),
            ("jwt",r"\beyJ[A-Za-z0-9_-]{8,}\.eyJ[A-Za-z0-9_-]{8,}\.[A-Za-z0-9_-]{16,}"),
            ("slack token",r"\bxox[abprs]-[A-Za-z0-9-]{20,}"),
            ("bearer token",r"(?i)\bbearer\s+[A-Za-z0-9._~+/=-]{16,}"),
            ("aws secret",r#"(?i)aws[_-]?secret[_-]?(?:access[_-]?)?key["']?\s*[:=]\s*["']?[A-Za-z0-9+/]{40}"#),
        ].into_iter().filter_map(|(name,p)|Regex::new(&p.replace(r"\b",r"(?-u:\b)")).ok().map(|re|(name.into(),re))).collect()
    });
    &PATTERNS
}
pub(super) fn secret(value: &str) -> bool {
    scanner().iter().any(|(_, re)| re.is_match(value)) || assigned_secret(value)
}
pub(super) fn redact(value: &str) -> String {
    let mut out = value.to_owned();
    for (name, re) in scanner() {
        out = re
            .replace_all(&out, format!("[redacted {name}]"))
            .into_owned();
    }
    if let Some(re) = assigned_pattern() {
        out = re
            .replace_all(&out, |captures: &regex::Captures<'_>| {
                let value = captures.get(3).map_or("", |m| m.as_str());
                if value.bytes().any(|b| b.is_ascii_digit())
                    && value.bytes().any(|b| b.is_ascii_alphabetic())
                {
                    format!(
                        "{}[redacted assigned secret]",
                        captures.get(1).map_or("", |m| m.as_str())
                    )
                } else {
                    captures.get(0).map_or("", |m| m.as_str()).to_owned()
                }
            })
            .into_owned();
    }
    out
}
fn assigned_pattern() -> Option<&'static Regex> {
    static PATTERN: std::sync::LazyLock<Option<Regex>> = std::sync::LazyLock::new(|| {
        Regex::new(r#"(?i)(^|[^A-Za-z])((?:api[_-]?key|token|secret|password|passwd|credentials?)["']?\s*[:=]\s*["']?([A-Za-z0-9][A-Za-z0-9+/._~-]{19,}))"#).ok()
    });
    PATTERN.as_ref()
}
fn assigned_secret(s: &str) -> bool {
    assigned_pattern().is_some_and(|re| {
        re.captures_iter(s).any(|c| {
            c.get(3).is_some_and(|m| {
                m.as_str().bytes().any(|b| b.is_ascii_digit())
                    && m.as_str().bytes().any(|b| b.is_ascii_alphabetic())
            })
        })
    })
}

/// Unix ms of an RFC 3339 date-time (`T` or `t`, a real date, seconds 00 to 59, a fraction cut to
/// milliseconds, `Z`, `z` or `+hh:mm`/`-hh:mm`), or None for anything else.
pub(super) fn timestamp(s: &str) -> Option<i64> {
    let b = s.as_bytes();
    if b.len() < 20
        || b[4] != b'-'
        || b[7] != b'-'
        || !matches!(b[10], b'T' | b't')
        || b[13] != b':'
        || b[16] != b':'
    {
        return None;
    }
    let digits = |part: &[u8]| -> Option<i64> {
        part.iter().try_fold(0i64, |n, d| {
            d.is_ascii_digit().then(|| n * 10 + i64::from(d - b'0'))
        })
    };
    let (year, month, day) = (digits(&b[0..4])?, digits(&b[5..7])?, digits(&b[8..10])?);
    let (hour, minute, second) = (
        digits(&b[11..13])?,
        digits(&b[14..16])?,
        digits(&b[17..19])?,
    );
    let mut rest = &b[19..];
    let mut ms = 0;
    if let Some(fraction) = rest.strip_prefix(b".") {
        let len = fraction.iter().take_while(|d| d.is_ascii_digit()).count();
        if len == 0 {
            return None;
        }
        let mut cut = [b'0'; 3];
        for (slot, d) in cut.iter_mut().zip(&fraction[..len]) {
            *slot = *d;
        }
        ms = digits(&cut)?;
        rest = &fraction[len..];
    }
    let offset = match rest {
        [b'Z' | b'z'] => 0,
        [sign @ (b'+' | b'-'), h @ .., b':', m1, m2] if h.len() == 2 => {
            let (h, m) = (digits(h)?, digits(&[*m1, *m2])?);
            if h > 23 || m > 59 {
                return None;
            }
            (h * 60 + m) * if *sign == b'-' { -1 } else { 1 }
        }
        _ => return None,
    };
    if hour > 23 || minute > 59 || second > 59 {
        return None;
    }
    let date = time::Date::from_calendar_date(
        i32::try_from(year).ok()?,
        time::Month::try_from(u8::try_from(month).ok()?).ok()?,
        u8::try_from(day).ok()?,
    )
    .ok()?;
    let days = i64::from(date.to_julian_day()) - 2_440_588;
    Some((days * 86_400 + hour * 3_600 + minute * 60 + second) * 1_000 + ms - offset * 60_000)
}
pub(super) fn no_secret(s: &str) -> Result<()> {
    if secret(s) {
        Err(Error::new(
            "secret_refused",
            "the input looks like it carries a credential",
        ))
    } else {
        Ok(())
    }
}
pub(super) fn seqs(p: &Value) -> Result<Vec<i64>> {
    let list = p["seqs"]
        .as_array()
        .ok_or_else(|| invalid("seqs must be a list of integers"))?;
    if list.iter().any(|v| v.as_i64().is_none()) {
        return Err(invalid("seqs must be a list of integers"));
    }
    if list.len() > 100 {
        return Err(invalid("at most 100 seqs per ack"));
    }
    let mut out: Vec<i64> = list.iter().filter_map(Value::as_i64).collect();
    out.sort_unstable();
    out.dedup();
    Ok(out)
}
pub(super) fn cursor(p: &Value) -> Result<i64> {
    match p.get("after") {
        None => Ok(0),
        Some(v) => v
            .as_i64()
            .filter(|n| *n >= 0)
            .ok_or_else(|| invalid("after is a seq")),
    }
}

/// `prefix`, the creation millisecond as 9 base-36 digits, then 16 random hex digits.
pub(super) fn new_id(prefix: &str) -> String {
    let mut ms = u64::try_from(crate::now_ms()).unwrap_or(0);
    let mut stamp = [b'0'; 9];
    for digit in stamp.iter_mut().rev() {
        *digit = b"0123456789abcdefghijklmnopqrstuvwxyz"[(ms % 36) as usize];
        ms /= 36;
    }
    let random = crate::random("");
    format!(
        "{prefix}{}{}",
        String::from_utf8_lossy(&stamp),
        &random[..16]
    )
}

#[cfg(test)]
mod tests {
    #[test]
    fn ids_match_the_envelope_schema() {
        let id = super::new_id("msg_");
        let rest = id.strip_prefix("msg_").expect("prefix");
        assert_eq!(rest.len(), 25);
        assert!(
            rest[..9]
                .bytes()
                .all(|b| b.is_ascii_digit() || b.is_ascii_lowercase())
        );
        assert!(
            rest[9..]
                .bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
        );
    }
    #[test]
    fn timestamps_are_rfc3339_date_times() {
        let at = 1_764_928_800_000;
        for (text, ms) in [
            ("2025-12-05T10:00:00Z", at),
            ("2025-12-05t10:00:00z", at),
            ("2025-12-05T10:00:00.5Z", at + 500),
            ("2025-12-05T10:00:00.123456789Z", at + 123),
            ("2025-12-05T12:30:00+02:30", at),
            ("2025-12-05T08:00:00-02:00", at),
            ("2024-02-29T00:00:00Z", 1_709_164_800_000),
            ("1970-01-01T00:00:00Z", 0),
        ] {
            assert_eq!(super::timestamp(text), Some(ms), "{text}");
        }
        for text in [
            "2025-12-05",
            "2025-12-05T10:00:00",
            "2025-12-05 10:00:00Z",
            "2025-12-05T10:00Z",
            "2025-12-05T10:00:00.Z",
            "2025-12-05T10:00:60Z",
            "2025-12-05T24:00:00Z",
            "2025-02-29T00:00:00Z",
            "2025-13-01T00:00:00Z",
            "2025-00-01T00:00:00Z",
            "2025-12-00T00:00:00Z",
            "2025-12-05T10:00:00+2:00",
            "2025-12-05T10:00:00+0200",
            "2025-12-05T10:00:00+24:00",
            "Dec 5 2025 10:00:00 GMT",
            "yesterday",
            "",
        ] {
            assert_eq!(super::timestamp(text), None, "{text}");
        }
    }
}
