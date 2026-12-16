//! The filter grammar, keyset cursors, ranks, dates and the term index.
//!
//! Values that arrive as untyped JSON are read with JavaScript semantics (`String(v)`, `JSON.stringify`, `Date.parse`,
//! `Intl` time zones), so both engines refuse, accept and encode the same inputs.

use std::collections::HashSet;
use std::sync::LazyLock;

use regex::Regex;
use scp_core::protocol::{ErrorCode, RelayError};
use serde::{Deserialize, Serialize};
use serde_json::{Number, Value};
use unicode_normalization::UnicodeNormalization;

use crate::types::{ObjCond, ObjFilter, ObjOp, ObjSort, ObjSortDir};

pub const OBJ_FIELDS: &[&str] = &[
    "kind",
    "state",
    "state_category",
    "status",
    "priority",
    "estimate",
    "due",
    "start_on",
    "target_on",
    "created_at",
    "updated_at",
    "completed_at",
    "review",
    "reviewer",
    "owner",
    "agent",
    "creator",
    "labels",
    "members",
    "project",
    "parent",
    "item",
    "initiative",
    "cycle",
    "milestone",
    "space",
    "blocked",
    "blocking",
    "subscribed",
    "archived",
    "needs_human",
    "ext_key",
    "external",
];

/// A text-grammar value that names an external entry: `<system>:<id>`.
fn external_pair(v: &str) -> bool {
    v.split_once(':')
        .is_some_and(|(system, id)| super::external::system_ok(system) && !id.is_empty())
}

const FLAGS: &[&str] = &[
    "blocked",
    "blocking",
    "subscribed",
    "archived",
    "needs_human",
    "mine",
];

pub const SORT_FIELDS: &[&str] = &[
    "rank",
    "priority",
    "updated_at",
    "created_at",
    "due",
    "target_on",
    "number",
    "title",
    "state",
];

const MAX_DEPTH: usize = 8;

fn alias(name: &str) -> Option<&'static str> {
    match name {
        "ext" => Some("ext_key"),
        "label" => Some("labels"),
        "member" => Some("members"),
        "category" => Some("state_category"),
        "assignee" => Some("agent"),
        "lead" => Some("owner"),
        _ => None,
    }
}

fn is_field(name: &str) -> bool {
    OBJ_FIELDS.contains(&name)
}

fn invalid(message: impl Into<String>) -> RelayError {
    RelayError::new(ErrorCode::InvalidParams, message)
}

/// JavaScript `Number.prototype.toString` of a double.
fn js_number(x: f64) -> String {
    if x.is_nan() {
        return "NaN".into();
    }
    if x.is_infinite() {
        return if x > 0.0 {
            "Infinity".into()
        } else {
            "-Infinity".into()
        };
    }
    if x == 0.0 {
        return "0".into();
    }
    if x < 0.0 {
        return format!("-{}", js_number(-x));
    }
    let sci = format!("{x:e}");
    let (mantissa, exp) = sci.split_once('e').unwrap_or((&sci, "0"));
    let digits: String = mantissa.chars().filter(|c| *c != '.').collect();
    let k = digits.len() as i64;
    let n = exp.parse::<i64>().unwrap_or(0) + 1;
    if k <= n && n <= 21 {
        format!("{digits}{}", "0".repeat((n - k) as usize))
    } else if 0 < n && n <= 21 {
        format!("{}.{}", &digits[..n as usize], &digits[n as usize..])
    } else if -6 < n && n <= 0 {
        format!("0.{}{digits}", "0".repeat((-n) as usize))
    } else {
        let e = n - 1;
        let sign = if e < 0 { '-' } else { '+' };
        if k == 1 {
            format!("{digits}e{sign}{}", e.abs())
        } else {
            format!("{}.{}e{sign}{}", &digits[..1], &digits[1..], e.abs())
        }
    }
}

/// A double as a JSON number, integral values within 2^53 as integers.
fn js_number_value(x: f64) -> Value {
    if x.fract() == 0.0 && x.abs() <= 9_007_199_254_740_992.0 {
        Value::from(x as i64)
    } else {
        Number::from_f64(x)
            .map(Value::Number)
            .unwrap_or(Value::Null)
    }
}

pub(crate) fn js_normalize(v: Value) -> Value {
    match v {
        Value::Number(n) => js_number_value(n.as_f64().unwrap_or(f64::NAN)),
        Value::Array(a) => Value::Array(a.into_iter().map(js_normalize).collect()),
        Value::Object(o) => {
            Value::Object(o.into_iter().map(|(k, v)| (k, js_normalize(v))).collect())
        }
        other => other,
    }
}

/// JavaScript `String(v)`; `None` is `undefined`.
fn js_string(v: Option<&Value>) -> String {
    match v {
        None => "undefined".into(),
        Some(Value::Null) => "null".into(),
        Some(Value::Bool(b)) => b.to_string(),
        Some(Value::Number(n)) => js_number(n.as_f64().unwrap_or(f64::NAN)),
        Some(Value::String(s)) => s.clone(),
        Some(Value::Array(a)) => a
            .iter()
            .map(|x| {
                if x.is_null() {
                    String::new()
                } else {
                    js_string(Some(x))
                }
            })
            .collect::<Vec<_>>()
            .join(","),
        Some(Value::Object(_)) => "[object Object]".into(),
    }
}

/// JavaScript `JSON.stringify` of a JSON value (object keys in map order).
/// `JSON.stringify(v)`, numbers as JavaScript prints them.
pub fn js_stringify(v: &Value) -> String {
    let mut out = String::new();
    js_json(v, &mut out);
    out
}

/// An array index as JavaScript reads a property key: a canonical decimal below 2^32 - 1.
fn array_index(k: &str) -> Option<u32> {
    let n: u32 = k.parse().ok()?;
    (n != u32::MAX && n.to_string() == k).then_some(n)
}

/// A value with every object's keys in JavaScript's property order, as a JavaScript engine walks a parsed request.
pub(crate) fn js_ordered(v: Value) -> Value {
    match v {
        Value::Array(a) => Value::Array(a.into_iter().map(js_ordered).collect()),
        Value::Object(o) => Value::Object(js_ordered_map(o)),
        other => other,
    }
}

pub(crate) fn js_ordered_map(o: serde_json::Map<String, Value>) -> serde_json::Map<String, Value> {
    let (mut indices, rest): (Vec<_>, Vec<_>) = o
        .into_iter()
        .map(|(k, v)| (k, js_ordered(v)))
        .partition(|(k, _)| array_index(k).is_some());
    indices.sort_by_key(|(k, _)| array_index(k));
    indices.into_iter().chain(rest).collect()
}

/// An object's entries in JavaScript's property order: array indices ascending, then the rest as inserted.
fn js_entries(o: &serde_json::Map<String, Value>) -> Vec<(&String, &Value)> {
    let mut indices: Vec<(u32, &String, &Value)> = o
        .iter()
        .filter_map(|(k, v)| array_index(k).map(|n| (n, k, v)))
        .collect();
    indices.sort_by_key(|e| e.0);
    indices
        .into_iter()
        .map(|(_, k, v)| (k, v))
        .chain(o.iter().filter(|(k, _)| array_index(k).is_none()))
        .collect()
}

fn js_json(v: &Value, out: &mut String) {
    match v {
        Value::Null => out.push_str("null"),
        Value::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        Value::Number(n) => out.push_str(&js_number(n.as_f64().unwrap_or(f64::NAN))),
        Value::String(s) => out.push_str(&serde_json::to_string(s).unwrap_or_default()),
        Value::Array(a) => {
            out.push('[');
            for (i, x) in a.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                js_json(x, out);
            }
            out.push(']');
        }
        Value::Object(o) => {
            out.push('{');
            for (i, (k, x)) in js_entries(o).into_iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                out.push_str(&serde_json::to_string(k).unwrap_or_default());
                out.push(':');
                js_json(x, out);
            }
            out.push('}');
        }
    }
}

/// ECMAScript WhiteSpace and LineTerminator, what `/\s/` and `trim()` match.
fn is_js_space(c: char) -> bool {
    matches!(
        c,
        '\u{9}'..='\u{d}'
            | ' '
            | '\u{a0}'
            | '\u{1680}'
            | '\u{2000}'..='\u{200a}'
            | '\u{2028}'
            | '\u{2029}'
            | '\u{202f}'
            | '\u{205f}'
            | '\u{3000}'
            | '\u{feff}'
    )
}

/// A filter's node count and depth, refused past the limits.
pub fn check_filter(filter: &Value, max_nodes: usize) -> Result<ObjFilter, RelayError> {
    let mut nodes = 0;
    walk_filter(filter, 1, max_nodes, &mut nodes)
}

fn walk_filter(
    f: &Value,
    depth: usize,
    max_nodes: usize,
    nodes: &mut usize,
) -> Result<ObjFilter, RelayError> {
    *nodes += 1;
    if *nodes > max_nodes {
        return Err(RelayError::new(
            ErrorCode::TooLarge,
            format!("a filter has at most {max_nodes} nodes"),
        ));
    }
    if depth > MAX_DEPTH {
        return Err(invalid(format!("a filter nests at most {MAX_DEPTH} deep")));
    }
    let Some(o) = f.as_object() else {
        return Err(invalid(
            "a filter is an object: {and}, {or}, {not} or {field, op, value}",
        ));
    };
    if o.contains_key("and") || o.contains_key("or") {
        let list = match o.get("and") {
            Some(v) if !v.is_null() => Some(v),
            _ => o.get("or"),
        };
        let Some(Value::Array(list)) = list else {
            return Err(invalid("and and or take a list of filters"));
        };
        let kids = list
            .iter()
            .map(|x| walk_filter(x, depth + 1, max_nodes, nodes))
            .collect::<Result<Vec<_>, _>>()?;
        return Ok(if o.contains_key("and") {
            ObjFilter::And { and: kids }
        } else {
            ObjFilter::Or { or: kids }
        });
    }
    if let Some(not) = o.get("not") {
        return Ok(ObjFilter::Not {
            not: Box::new(walk_filter(not, depth + 1, max_nodes, nodes)?),
        });
    }
    let raw_field = o.get("field");
    let shown = js_string(raw_field);
    let field = match alias(&shown) {
        Some(a) => Some(a),
        None => raw_field.and_then(Value::as_str),
    };
    let Some(field) = field.filter(|f| is_field(f)) else {
        return Err(invalid(format!("unknown filter field {shown}")));
    };
    let op = match o.get("op") {
        None | Some(Value::Null) => Some(ObjOp::Eq),
        Some(v) => v.as_str().and_then(|s| s.parse::<ObjOp>().ok()),
    };
    let Some(op) = op else {
        return Err(invalid(format!(
            "unknown filter op {}",
            js_string(o.get("op"))
        )));
    };
    let value = o.get("value");
    let list = match value {
        Some(Value::Array(a)) => Some(a),
        _ => None,
    };
    if matches!(op, ObjOp::In | ObjOp::Nin | ObjOp::HasAny | ObjOp::HasAll) && list.is_none() {
        return Err(invalid(format!("{op} takes a list")));
    }
    if list.is_some_and(|a| a.len() > 500) {
        return Err(RelayError::new(
            ErrorCode::TooLarge,
            "a filter list has at most 500 values",
        ));
    }
    let condition = ObjFilter::Cond(ObjCond {
        field: field.to_string(),
        op,
        value: value.cloned(),
    });
    super::review::check_review_filter(&condition, true)?;
    Ok(condition)
}

fn split_terms(text: &str) -> Result<Vec<String>, RelayError> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quoted = false;
    for ch in text.chars() {
        if ch == '"' {
            quoted = !quoted;
            cur.push(ch);
        } else if is_js_space(ch) && !quoted {
            if !cur.is_empty() {
                out.push(std::mem::take(&mut cur));
            }
        } else {
            cur.push(ch);
        }
    }
    if quoted {
        return Err(invalid("an unclosed quote in the query"));
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    Ok(out)
}

const CMP: &[(&str, ObjOp)] = &[
    ("<=", ObjOp::Lte),
    (">=", ObjOp::Gte),
    ("<", ObjOp::Lt),
    (">", ObjOp::Gt),
    ("~", ObjOp::Under),
];

/// A parsed text query: the structured filter and the remaining search text.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ObjQuery {
    pub filter: Option<ObjFilter>,
    pub q: String,
}

fn cond(field: &str, op: ObjOp, value: Option<Value>) -> ObjFilter {
    ObjFilter::Cond(ObjCond {
        field: field.to_string(),
        op,
        value,
    })
}

/// The text grammar: `field:[cmp]v1,v2`, `-field:…`, `is:flag`, `has:field`, words and "phrases"; words become search
/// text.
pub fn parse_obj_query(text: &str) -> Result<ObjQuery, RelayError> {
    parse_query(text, true)
}

/// A forwarding broker checks the grammar but leaves review values to the serving home.
pub fn query_has_review_filter(text: &str) -> Result<bool, RelayError> {
    Ok(parse_query(text, false)?
        .filter
        .is_some_and(|tree| super::review::check_review_filter(&tree, false).is_err()))
}

fn parse_query(text: &str, validate_reviews: bool) -> Result<ObjQuery, RelayError> {
    let mut conds = Vec::new();
    let mut words = Vec::new();
    for raw in split_terms(text.trim_matches(is_js_space))? {
        if raw.starts_with('"') {
            words.push(raw.replace('"', ""));
            continue;
        }
        let neg = raw.starts_with('-') && raw.contains(':');
        let term = if neg { &raw[1..] } else { &raw[..] };
        let colon = term.find(':').filter(|c| *c > 0);
        let head = colon.map(|c| term[..c].to_lowercase()).unwrap_or_default();
        let known = head == "is" || head == "has" || is_field(alias(&head).unwrap_or(&head));
        let Some(colon) = colon.filter(|_| known) else {
            words.push(raw.replace('"', ""));
            continue;
        };
        let rest = &term[colon + 1..];
        let c = if head == "is" {
            let flag = rest.to_lowercase();
            if !FLAGS.contains(&flag.as_str()) {
                return Err(invalid(format!("unknown flag is:{rest}")));
            }
            if flag == "mine" {
                ObjFilter::Or {
                    or: vec![
                        cond("owner", ObjOp::Eq, Some(Value::from("me"))),
                        cond("agent", ObjOp::Eq, Some(Value::from("me"))),
                    ],
                }
            } else {
                cond(&flag, ObjOp::Eq, Some(Value::Bool(true)))
            }
        } else if head == "has" {
            let field = alias(rest).unwrap_or(rest);
            if !is_field(field) {
                return Err(invalid(format!("unknown field has:{rest}")));
            }
            cond(field, ObjOp::NotNull, None)
        } else {
            let field = alias(&head).unwrap_or(&head);
            let mut op = ObjOp::Eq;
            let mut value = rest;
            for (prefix, o) in CMP {
                if let Some(v) = value.strip_prefix(*prefix) {
                    op = *o;
                    value = v;
                    break;
                }
            }
            let values: Vec<String> = value
                .split(',')
                .filter(|v| !v.is_empty())
                .map(|v| v.replace('"', ""))
                .collect();
            if values.is_empty() {
                return Err(invalid(format!("{head}: needs a value")));
            }
            let mut typed: Vec<Value> = if field == "ext_key" {
                values.iter().map(|v| Value::from(v.as_str())).collect()
            } else {
                values.iter().map(|v| scalar(v)).collect::<Result<_, _>>()?
            };
            let set = field == "labels" || field == "members";
            let pairs: Vec<Value> = values
                .iter()
                .filter(|v| external_pair(v))
                .map(|v| Value::from(v.as_str()))
                .collect();
            if head == "ext" && op == ObjOp::Eq && !pairs.is_empty() {
                let mut keys: Vec<Value> = values
                    .iter()
                    .filter(|v| super::items::ext_key_ok(v))
                    .map(|v| Value::from(format!("key:{v}")))
                    .collect();
                keys.extend(pairs);
                cond("external", ObjOp::In, Some(Value::Array(keys)))
            } else if typed.len() > 1 {
                if op == ObjOp::Eq {
                    cond(
                        field,
                        if set { ObjOp::HasAny } else { ObjOp::In },
                        Some(Value::Array(typed)),
                    )
                } else {
                    ObjFilter::Or {
                        or: typed
                            .into_iter()
                            .map(|v| cond(field, op, Some(v)))
                            .collect(),
                    }
                }
            } else if set {
                cond(field, ObjOp::Has, typed.pop())
            } else {
                cond(field, op, typed.pop())
            }
        };
        if validate_reviews {
            super::review::check_review_filter(&c, true)?;
        }
        conds.push(if neg {
            ObjFilter::Not { not: Box::new(c) }
        } else {
            c
        });
    }
    let filter = match conds.len() {
        0 => None,
        1 => conds.pop(),
        _ => Some(ObjFilter::And { and: conds }),
    };
    Ok(ObjQuery {
        filter,
        q: words.join(" "),
    })
}

fn ascii_digits(s: &[u8]) -> bool {
    !s.is_empty() && s.iter().all(u8::is_ascii_digit)
}

fn scalar(v: &str) -> Result<Value, RelayError> {
    match v {
        "true" => return Ok(Value::Bool(true)),
        "false" => return Ok(Value::Bool(false)),
        "null" => return Ok(Value::Null),
        _ => {}
    }
    let body = v.strip_prefix('-').unwrap_or(v).as_bytes();
    let numeric = match body.iter().position(|b| *b == b'.') {
        Some(dot) => ascii_digits(&body[..dot]) && ascii_digits(&body[dot + 1..]),
        None => ascii_digits(body),
    };
    match v.parse::<f64>() {
        Ok(x) if numeric && !x.is_finite() => Err(invalid(format!("{v} is a number out of range"))),
        Ok(x) if numeric => Ok(js_number_value(x)),
        _ => Ok(Value::String(v.to_string())),
    }
}

/// A priority as 0..4, from a number or a name.
pub fn priority_of(value: &Value) -> Result<i64, RelayError> {
    let p = match value {
        Value::String(s) => match s.as_str() {
            "none" => Some(0),
            "urgent" => Some(1),
            "high" => Some(2),
            "medium" => Some(3),
            "low" => Some(4),
            _ => None,
        },
        Value::Number(n) => n
            .as_f64()
            .filter(|x| x.fract() == 0.0 && (0.0..=4.0).contains(x))
            .map(|x| x as i64),
        _ => None,
    };
    p.ok_or_else(|| invalid("priority is 0 to 4 or none, urgent, high, medium, low"))
}

/// Urgency order: urgent 1 first, none last.
pub fn prio_rank(p: i64) -> i64 {
    if p == 0 { 5 } else { p }
}

/// `YYYY-MM-DD` in shape (ASCII digits), not checked as a calendar date.
pub fn is_date(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() == 10
        && b.iter().enumerate().all(|(i, c)| {
            if i == 4 || i == 7 {
                *c == b'-'
            } else {
                c.is_ascii_digit()
            }
        })
}

const MS_PER_DAY: i64 = 86_400_000;

fn civil_from_days(z: i64) -> (i64, i64, i64) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

/// JavaScript `new Date(ms).toISOString()`.
pub fn iso(ms: i64) -> String {
    let (y, m, d) = civil_from_days(ms.div_euclid(MS_PER_DAY));
    let t = ms.rem_euclid(MS_PER_DAY);
    let year = if (0..=9999).contains(&y) {
        format!("{y:04}")
    } else if y < 0 {
        format!("-{:06}", -y)
    } else {
        format!("+{y:06}")
    };
    format!(
        "{year}-{m:02}-{d:02}T{:02}:{:02}:{:02}.{:03}Z",
        t / 3_600_000,
        t / 60_000 % 60,
        t / 1000 % 60,
        t % 1000
    )
}

/// A fixed-offset zone as `Intl` takes it: `±HH`, `±HHMM` or `±HH:MM`; its offset in seconds.
fn offset_zone(tz: &str) -> Option<i64> {
    let b = tz.as_bytes();
    let sign = match b.first()? {
        b'+' => 1,
        b'-' => -1,
        _ => return None,
    };
    let two = |i: usize| -> Option<i64> {
        let pair = b.get(i..i + 2)?;
        ascii_digits(pair).then(|| i64::from(pair[0] - b'0') * 10 + i64::from(pair[1] - b'0'))
    };
    let h = two(1)?;
    let m = match b.len() {
        3 => 0,
        5 => two(3)?,
        6 if b[3] == b':' => two(4)?,
        _ => return None,
    };
    (h <= 23 && m <= 59).then_some(sign * (h * 3600 + m * 60))
}

/// Zones in the bundled database that `Intl` refuses.
const NOT_INTL: &[&str] = &[
    "CST6CDT",
    "EST5EDT",
    "MST7MDT",
    "PST8PDT",
    "Factory",
    "Etc/Unknown",
];

fn named_zone(tz: &str) -> Option<jiff::tz::TimeZone> {
    if NOT_INTL.iter().any(|n| n.eq_ignore_ascii_case(tz)) {
        return None;
    }
    let name = if tz.eq_ignore_ascii_case("US/Pacific-New") {
        "America/Los_Angeles"
    } else {
        tz
    };
    jiff::tz::TimeZone::get(name).ok()
}

/// Whether `Intl.DateTimeFormat` takes this time zone: an IANA name (any case) or a fixed offset.
pub fn valid_timezone(tz: &str) -> bool {
    offset_zone(tz).is_some() || named_zone(tz).is_some()
}

fn zone_offset_s(tz: &str, now: i64) -> Option<i64> {
    if let Some(o) = offset_zone(tz) {
        return Some(o);
    }
    let zone = named_zone(tz)?;
    let margin = 2 * 86_400;
    let second = now.div_euclid(1000).clamp(
        jiff::Timestamp::MIN.as_second() + margin,
        jiff::Timestamp::MAX.as_second() - margin,
    );
    let ts = jiff::Timestamp::from_second(second).ok()?;
    Some(i64::from(zone.to_offset(ts).seconds()))
}

/// Today in a time zone, as `YYYY-MM-DD` (the `en-CA` form, so years before 1 show as era years). An unknown zone is
/// refused as `validTimezone` refuses it.
pub fn today_in(tz: &str, now: i64) -> Result<String, RelayError> {
    let offset =
        zone_offset_s(tz, now).ok_or_else(|| invalid(format!("{tz} is not a time zone")))?;
    let (y, m, d) = civil_from_days((now + offset * 1000).div_euclid(MS_PER_DAY));
    let year = if y <= 0 { 1 - y } else { y };
    Ok(format!("{year}-{m:02}-{d:02}"))
}

/// `date` plus `days`, as `YYYY-MM-DD`; `None` where the TS throws (an invalid date or one out of range).
pub fn add_days(date: &str, days: i64) -> Option<String> {
    let ms = date_parse(&format!("{date}T00:00:00Z"))?;
    let t = ms.checked_add(days.checked_mul(MS_PER_DAY)?)?;
    if t.abs() > 8_640_000_000_000_000 {
        return None;
    }
    Some(iso(t).chars().take(10).collect())
}

/// `^(sign)(\d{1,max_digits})([units])$` on bytes, the sign optional unless `sign_required`: the sign, the number and
/// the unit.
fn relative(
    s: &str,
    signs: &[u8],
    sign_required: bool,
    max_digits: usize,
    units: &[u8],
) -> Option<(i64, i64, u8)> {
    let b = s.as_bytes();
    let (sign, body) = match b.first() {
        Some(c) if signs.contains(c) => (if *c == b'-' { -1 } else { 1 }, &b[1..]),
        _ if !sign_required => (1, b),
        _ => return None,
    };
    let (unit, digits) = body.split_last()?;
    if !units.contains(unit) || digits.len() > max_digits || !ascii_digits(digits) {
        return None;
    }
    Some((
        sign,
        digits.iter().fold(0, |a, d| a * 10 + i64::from(d - b'0')),
        *unit,
    ))
}

fn not_a_date(value: &Value) -> RelayError {
    invalid(format!(
        "{} is not a date: YYYY-MM-DD, today, ±<n>d or ±<n>w",
        js_string(Some(value))
    ))
}

/// A date value: `YYYY-MM-DD`, `today`, `±<n>d` or `±<n>w`.
pub fn date_value(value: &Value, tz: &str, now: i64) -> Result<String, RelayError> {
    let s = value.as_str();
    if let Some(s) = s.filter(|s| is_date(s) && date_parse(&format!("{s}T00:00:00Z")).is_some()) {
        return Ok(s.to_string());
    }
    let today = today_in(tz, now)?;
    if s == Some("today") {
        return Ok(today);
    }
    match s.and_then(|s| relative(s, b"+-", false, 4, b"dw")) {
        Some((sign, n, unit)) => add_days(&today, sign * n * if unit == b'w' { 7 } else { 1 })
            .ok_or_else(|| not_a_date(value)),
        None => Err(not_a_date(value)),
    }
}

/// A timestamp value in ms: ISO (any form `Date.parse` takes), or `-<n>h` / `-<n>d` / `-<n>w` before now.
/// Days since 1970-01-01 of a proleptic Gregorian date.
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// An RFC 3339 timestamp with its offset (`Z` or `±hh:mm`), in ms; None for anything else.
pub fn timestamp_ms(text: &str) -> Option<i64> {
    let b = text.as_bytes();
    let num = |r: std::ops::Range<usize>| -> Option<i64> {
        let part = b.get(r)?;
        ascii_digits(part).then(|| part.iter().fold(0, |n, c| n * 10 + i64::from(c - b'0')))
    };
    if b.len() < 20
        || b[4] != b'-'
        || b[7] != b'-'
        || !matches!(b[10], b'T' | b't')
        || b[13] != b':'
        || b[16] != b':'
    {
        return None;
    }
    let (y, mo, d) = (num(0..4)?, num(5..7)?, num(8..10)?);
    let (h, mi, s) = (num(11..13)?, num(14..16)?, num(17..19)?);
    let mut i = 19;
    let mut ms = 0;
    if b[i] == b'.' {
        let start = i + 1;
        let mut end = start;
        while end < b.len() && b[end].is_ascii_digit() {
            end += 1;
        }
        if end == start {
            return None;
        }
        let digits = &b[start..end];
        for k in 0..3 {
            ms = ms * 10 + digits.get(k).map_or(0, |c| i64::from(c - b'0'));
        }
        i = end;
    }
    let offset = match b.get(i..)? {
        [b'Z' | b'z'] => 0,
        [sign @ (b'+' | b'-'), _, _, b':', _, _] => {
            let (oh, om) = (num(i + 1..i + 3)?, num(i + 4..i + 6)?);
            if oh > 23 || om > 59 {
                return None;
            }
            (if *sign == b'-' { -1 } else { 1 }) * (oh * 60 + om)
        }
        _ => return None,
    };
    let leap = y % 4 == 0 && (y % 100 != 0 || y % 400 == 0);
    let days = [
        31,
        if leap { 29 } else { 28 },
        31,
        30,
        31,
        30,
        31,
        31,
        30,
        31,
        30,
        31,
    ];
    let dim = *days.get(usize::try_from(mo - 1).ok()?)?;
    if d < 1 || d > dim || h > 23 || mi > 59 || s > 59 {
        return None;
    }
    Some(
        days_from_civil(y, mo, d) * MS_PER_DAY + ((h * 60 + mi) * 60 + s) * 1000 + ms
            - offset * 60_000,
    )
}

pub fn time_value(value: &Value, now: i64) -> Result<i64, RelayError> {
    let s = value.as_str();
    if let Some((_, n, unit)) = s.and_then(|s| relative(s, b"-", true, 5, b"hdw")) {
        let unit_ms = match unit {
            b'h' => 3_600_000,
            b'd' => 86_400_000,
            _ => 604_800_000,
        };
        return Ok(now - n * unit_ms);
    }
    s.and_then(timestamp_ms).ok_or_else(|| {
        invalid(format!(
            "{} is not a time: RFC 3339 with an offset, or -<n>h, -<n>d, -<n>w",
            js_string(Some(value))
        ))
    })
}

pub fn check_sort(sort: &Value) -> Result<Vec<ObjSort>, RelayError> {
    let list = match sort {
        Value::Null => return Ok(Vec::new()),
        Value::Array(a) if a.len() <= 3 => a,
        _ => return Err(invalid("sort is a list of at most 3 {field, dir}")),
    };
    let mut seen = std::collections::HashSet::new();
    list.iter()
        .map(|s| {
            let o = s.as_object();
            let field = o.and_then(|o| o.get("field"));
            let dir = o.and_then(|o| o.get("dir")).filter(|d| !d.is_null());
            let Some(f) = field
                .and_then(Value::as_str)
                .filter(|f| SORT_FIELDS.contains(f))
            else {
                return Err(invalid(format!("cannot sort by {}", js_string(field))));
            };
            let dir = match dir.map(Value::as_str) {
                None | Some(Some("asc")) => ObjSortDir::Asc,
                Some(Some("desc")) => ObjSortDir::Desc,
                _ => return Err(invalid("dir is asc or desc")),
            };
            if !seen.insert(f) {
                return Err(invalid(format!("sort names {f} twice")));
            }
            Ok(ObjSort {
                field: f.to_string(),
                dir,
            })
        })
        .collect()
}

static WORD: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"[\p{L}\p{N}]{2,}").expect("a valid pattern"));

/// A text's search terms: lowercased word runs of at least 2 characters, deduplicated.
pub fn terms_of(text: &str) -> Vec<String> {
    let norm: String = text.to_lowercase().nfkc().collect();
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for m in WORD.find_iter(&norm) {
        let term = super::js_slice(m.as_str(), 64);
        if seen.insert(term.clone()) {
            out.push(term);
        }
    }
    out
}

/// A query's search tokens, at most 16.
pub fn query_tokens(q: &str) -> Vec<String> {
    let mut t = terms_of(q);
    t.truncate(16);
    t
}

/// The upper bound of a prefix range.
pub fn prefix_end(prefix: &str) -> String {
    format!("{prefix}\u{10ffff}")
}

const B64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

pub fn encode_cursor(values: &[Value]) -> String {
    let mut json = String::new();
    js_json(&Value::Array(values.to_vec()), &mut json);
    let bytes = json.as_bytes();
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let n = chunk
            .iter()
            .enumerate()
            .fold(0u32, |a, (i, b)| a | (u32::from(*b) << (16 - 8 * i)));
        for i in 0..=chunk.len() {
            out.push(match B64[((n >> (18 - 6 * i)) & 63) as usize] {
                b'+' => '-',
                b'/' => '_',
                c => char::from(c),
            });
        }
    }
    out
}

/// The WHATWG forgiving-base64 decode that `atob` runs.
fn atob(s: &str) -> Option<Vec<u8>> {
    if !s.is_ascii() {
        return None;
    }
    let mut data: Vec<u8> = s
        .bytes()
        .filter(|b| !matches!(b, b'\t' | b'\n' | b'\x0c' | b'\r' | b' '))
        .collect();
    if data.len().is_multiple_of(4) {
        if data.ends_with(b"==") {
            data.truncate(data.len() - 2);
        } else if data.ends_with(b"=") {
            data.truncate(data.len() - 1);
        }
    }
    if data.len() % 4 == 1 {
        return None;
    }
    let mut out = Vec::with_capacity(data.len() * 3 / 4);
    let mut acc = 0u32;
    let mut bits = 0;
    for b in data {
        let v = B64.iter().position(|c| *c == b)? as u32;
        acc = (acc << 6) | v;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
            acc &= (1 << bits) - 1;
        }
    }
    Some(out)
}

pub fn decode_cursor(cursor: &Value, length: usize) -> Result<Vec<Value>, RelayError> {
    let refused = || invalid("unknown or expired cursor: list again from the start");
    let Some(s) = cursor.as_str() else {
        return Err(refused());
    };
    if s.encode_utf16().count() > 4096 {
        return Err(refused());
    }
    let bytes = atob(&s.replace('-', "+").replace('_', "/")).ok_or_else(refused)?;
    let bytes = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&bytes);
    let text = String::from_utf8_lossy(bytes);
    match serde_json::from_str::<Value>(&text) {
        Ok(Value::Array(a)) if a.len() == length => Ok(a.into_iter().map(js_normalize).collect()),
        _ => Err(refused()),
    }
}

const DIGITS: &[u8; 36] = b"0123456789abcdefghijklmnopqrstuvwxyz";

fn digit_of(unit: u32) -> i64 {
    DIGITS
        .iter()
        .position(|d| u32::from(*d) == unit)
        .map_or(-1, |i| i as i64)
}

/// The next rank after `last` for an append: a base-36 increment of fixed width, so appends stay short.
pub fn rank_after(last: Option<&str>) -> String {
    let Some(last) = last else {
        return "i0000".into();
    };
    let mut digits: Vec<char> = last.chars().collect();
    let mut i = digits.len();
    while i > 0 {
        i -= 1;
        let d = digit_of(u32::from(digits[i]));
        if d < 35 {
            digits[i] = char::from(DIGITS[(d + 1) as usize]);
            return digits.into_iter().collect();
        }
        digits[i] = '0';
    }
    format!("{last}i")
}

/// A rank strictly between `a` and `b` (`None`: open end), as a base-36 fraction string.
pub fn rank_between(a: Option<&str>, b: Option<&str>) -> Result<String, RelayError> {
    let lo: Vec<u16> = a.unwrap_or("").encode_utf16().collect();
    let hi: Option<Vec<u16>> = b.map(|b| b.encode_utf16().collect());
    if hi.as_ref().is_some_and(|hi| lo >= *hi) {
        return Err(invalid("before and after are out of order"));
    }
    rank_between_units(&lo, hi.as_deref())
}

fn push_digit(out: &mut String, d: i64) {
    if d < 0 {
        out.push_str("undefined");
    } else {
        out.push(char::from(DIGITS[d as usize]));
    }
}

fn rank_between_units(lo: &[u16], hi: Option<&[u16]>) -> Result<String, RelayError> {
    let mut out = String::new();
    for i in 0..256 {
        let l = lo.get(i).map_or(0, |u| digit_of(u32::from(*u)));
        let h = match hi {
            None => 36,
            Some(hi) => hi.get(i).map_or(0, |u| digit_of(u32::from(*u))),
        };
        if h - l > 1 {
            push_digit(&mut out, (l + h).div_euclid(2));
            return Ok(out);
        }
        push_digit(&mut out, l);
        if hi.is_some() && h > l {
            let rest = rank_between_units(lo.get(i + 1..).unwrap_or(&[]), None)?;
            return Ok(out + &rest);
        }
    }
    Err(invalid("no rank fits between those items"))
}

/// JavaScript `Date.parse` (the V8 grammar Bun runs: ES5 ISO strings, then legacy dates), in ms; `None` for NaN.
/// A date-time without an offset is read as UTC.
pub fn date_parse(s: &str) -> Option<i64> {
    if s.is_ascii() {
        return jsdate::parse(s.as_bytes());
    }
    let latin1 = s.chars().all(|c| u32::from(c) <= 0xff);
    let folded: String = s
        .chars()
        .map(|c| {
            let space = if latin1 {
                c == '\u{a0}'
            } else {
                matches!(
                    c,
                    '\t' | '\u{b}' | '\u{c}' | ' ' | '\u{a0}' | '\u{feff}' | '\u{1680}' | '\u{2000}'
                        ..='\u{200a}' | '\u{202f}' | '\u{205f}' | '\u{3000}'
                )
            };
            if space { ' ' } else { c }
        })
        .collect();
    jsdate::parse(folded.as_bytes())
}

mod jsdate {
    const NONE: i64 = i32::MAX as i64;
    const MAX_SIGNIFICANT_DIGITS: usize = 9;

    fn between(x: i64, lo: i64, hi: i64) -> bool {
        (lo..=hi).contains(&x)
    }

    fn is_ascii_ws(c: u32) -> bool {
        matches!(c, 0x20 | 0x09 | 0x0a | 0x0d | 0x0c)
    }

    struct Reader<'a> {
        buf: &'a [u8],
        index: usize,
        ch: u32,
    }

    impl<'a> Reader<'a> {
        fn new(buf: &'a [u8]) -> Self {
            let mut r = Self {
                buf,
                index: 0,
                ch: 0,
            };
            r.next();
            r
        }
        fn next(&mut self) {
            self.ch = self.buf.get(self.index).map_or(0, |b| u32::from(*b));
            self.index += 1;
        }
        fn read_unsigned_numeral(&mut self) -> i64 {
            let mut n = 0;
            let mut i = 0;
            while self.ch == u32::from(b'0') {
                self.next();
            }
            while self.is_digit() {
                if i < MAX_SIGNIFICANT_DIGITS {
                    n = n * 10 + i64::from(self.ch - u32::from(b'0'));
                }
                i += 1;
                self.next();
            }
            n
        }
        fn read_word(&mut self, prefix: &mut [u32; 3]) -> i64 {
            let mut len = 0;
            while self.is_alpha_or_above() && !is_ascii_ws(self.ch) {
                if len < 3 {
                    prefix[len] = self.ch | 0x20;
                }
                self.next();
                len += 1;
            }
            for p in prefix.iter_mut().skip(len) {
                *p = 0;
            }
            len as i64
        }
        fn skip(&mut self, c: u8) -> bool {
            let hit = self.ch == u32::from(c);
            if hit {
                self.next();
            }
            hit
        }
        fn skip_white_space(&mut self) -> bool {
            let hit = is_ascii_ws(self.ch);
            if hit {
                self.next();
            }
            hit
        }
        fn skip_parentheses(&mut self) -> bool {
            if self.ch != u32::from(b'(') {
                return false;
            }
            let mut balance = 0;
            loop {
                if self.ch == u32::from(b')') {
                    balance -= 1;
                } else if self.ch == u32::from(b'(') {
                    balance += 1;
                }
                self.next();
                if balance <= 0 || self.ch == 0 {
                    return true;
                }
            }
        }
        fn is_digit(&self) -> bool {
            (u32::from(b'0')..=u32::from(b'9')).contains(&self.ch)
        }
        fn is_alpha_or_above(&self) -> bool {
            self.ch >= u32::from(b'A')
        }
    }

    const INVALID: i64 = 0;
    const MONTH_NAME: i64 = 1;
    const TIME_ZONE_NAME: i64 = 2;
    const TIME_SEPARATOR: i64 = 3;
    const AM_PM: i64 = 4;

    const TAG_INVALID: i64 = -6;
    const TAG_UNKNOWN: i64 = -5;
    const TAG_WHITE_SPACE: i64 = -4;
    const TAG_NUMBER: i64 = -3;
    const TAG_SYMBOL: i64 = -2;
    const TAG_END: i64 = -1;

    /// A token: a keyword when `tag >= 0` (its keyword type), else one of the `TAG_*` kinds.
    #[derive(Clone, Copy)]
    struct Token {
        tag: i64,
        length: i64,
        value: i64,
    }

    impl Token {
        const END: Token = Token {
            tag: TAG_END,
            length: 0,
            value: -1,
        };
        const BAD: Token = Token {
            tag: TAG_INVALID,
            length: 0,
            value: -1,
        };
        const UNKNOWN: Token = Token {
            tag: TAG_UNKNOWN,
            length: 1,
            value: -1,
        };

        fn number(value: i64, length: i64) -> Token {
            Token {
                tag: TAG_NUMBER,
                length,
                value,
            }
        }
        fn symbol(c: u8) -> Token {
            Token {
                tag: TAG_SYMBOL,
                length: 1,
                value: i64::from(c),
            }
        }
        fn is_invalid(self) -> bool {
            self.tag == TAG_INVALID
        }
        fn is_number(self) -> bool {
            self.tag == TAG_NUMBER
        }
        fn is_symbol(self, c: u8) -> bool {
            self.tag == TAG_SYMBOL && self.value == i64::from(c)
        }
        fn is_white_space(self) -> bool {
            self.tag == TAG_WHITE_SPACE
        }
        fn is_end(self) -> bool {
            self.tag == TAG_END
        }
        fn is_keyword(self) -> bool {
            self.tag >= 0
        }
        fn is_fixed_length_number(self, len: i64) -> bool {
            self.is_number() && self.length == len
        }
        fn is_ascii_sign(self) -> bool {
            self.is_symbol(b'-') || self.is_symbol(b'+')
        }
        fn ascii_sign(self) -> i64 {
            44 - self.value
        }
        fn is_keyword_z(self) -> bool {
            self.tag == TIME_ZONE_NAME && self.length == 1 && self.value == 0
        }
    }

    const KEYWORDS: &[([u8; 3], i64, i64)] = &[
        (*b"jan", MONTH_NAME, 1),
        (*b"feb", MONTH_NAME, 2),
        (*b"mar", MONTH_NAME, 3),
        (*b"apr", MONTH_NAME, 4),
        (*b"may", MONTH_NAME, 5),
        (*b"jun", MONTH_NAME, 6),
        (*b"jul", MONTH_NAME, 7),
        (*b"aug", MONTH_NAME, 8),
        (*b"sep", MONTH_NAME, 9),
        (*b"oct", MONTH_NAME, 10),
        (*b"nov", MONTH_NAME, 11),
        (*b"dec", MONTH_NAME, 12),
        (*b"am\0", AM_PM, 0),
        (*b"pm\0", AM_PM, 12),
        (*b"ut\0", TIME_ZONE_NAME, 0),
        (*b"utc", TIME_ZONE_NAME, 0),
        (*b"z\0\0", TIME_ZONE_NAME, 0),
        (*b"gmt", TIME_ZONE_NAME, 0),
        (*b"cdt", TIME_ZONE_NAME, -5),
        (*b"cst", TIME_ZONE_NAME, -6),
        (*b"edt", TIME_ZONE_NAME, -4),
        (*b"est", TIME_ZONE_NAME, -5),
        (*b"mdt", TIME_ZONE_NAME, -6),
        (*b"mst", TIME_ZONE_NAME, -7),
        (*b"pdt", TIME_ZONE_NAME, -7),
        (*b"pst", TIME_ZONE_NAME, -8),
        (*b"t\0\0", TIME_SEPARATOR, 0),
    ];

    fn lookup(pre: &[u32; 3], len: i64) -> (i64, i64) {
        KEYWORDS
            .iter()
            .find(|(word, kind, _)| {
                word.iter().zip(pre).all(|(w, p)| u32::from(*w) == *p)
                    && (len <= 3 || *kind == MONTH_NAME)
            })
            .map_or((INVALID, 0), |(_, kind, value)| (*kind, *value))
    }

    fn scan(r: &mut Reader<'_>) -> Token {
        let pre = r.index;
        if r.ch == 0 {
            return Token::END;
        }
        if r.is_digit() {
            let n = r.read_unsigned_numeral();
            return Token::number(n, (r.index - pre) as i64);
        }
        for c in *b":-+.)" {
            if r.skip(c) {
                return Token::symbol(c);
            }
        }
        if r.is_alpha_or_above() && !is_ascii_ws(r.ch) {
            let mut buf = [0; 3];
            let len = r.read_word(&mut buf);
            let (tag, value) = lookup(&buf, len);
            return Token {
                tag,
                length: len,
                value,
            };
        }
        if r.skip_white_space() {
            return Token {
                tag: TAG_WHITE_SPACE,
                length: (r.index - pre) as i64,
                value: -1,
            };
        }
        if !r.skip_parentheses() {
            r.next();
        }
        Token::UNKNOWN
    }

    struct Scanner<'a> {
        input: Reader<'a>,
        next: Token,
    }

    impl<'a> Scanner<'a> {
        fn new(buf: &'a [u8]) -> Self {
            let mut input = Reader::new(buf);
            let next = scan(&mut input);
            Self { input, next }
        }
        fn next(&mut self) -> Token {
            let r = self.next;
            self.next = scan(&mut self.input);
            r
        }
        fn peek(&self) -> Token {
            self.next
        }
        fn skip_symbol(&mut self, c: u8) -> bool {
            let hit = self.next.is_symbol(c);
            if hit {
                self.next = scan(&mut self.input);
            }
            hit
        }
    }

    struct Tz {
        sign: i64,
        hour: i64,
        minute: i64,
    }

    impl Tz {
        fn set(&mut self, offset_in_hours: i64) {
            self.sign = if offset_in_hours < 0 { -1 } else { 1 };
            self.hour = offset_in_hours * self.sign;
            self.minute = 0;
        }
        fn set_sign(&mut self, sign: i64) {
            self.sign = if sign < 0 { -1 } else { 1 };
        }
        fn is_expecting(&self, n: i64) -> bool {
            self.hour != NONE && self.minute == NONE && between(n, 0, 59)
        }
        fn is_utc(&self) -> bool {
            self.hour == 0 && self.minute == 0
        }
        fn is_empty(&self) -> bool {
            self.hour == NONE
        }
        /// The offset in seconds, `Some(None)` when no zone was given, `None` when it overflows.
        fn write(&mut self) -> Option<Option<i64>> {
            if self.sign == NONE {
                return Some(None);
            }
            if self.hour == NONE {
                self.hour = 0;
            }
            if self.minute == NONE {
                self.minute = 0;
            }
            let total = (self.hour as u32)
                .wrapping_mul(3600)
                .wrapping_add((self.minute as u32).wrapping_mul(60));
            if total > i32::MAX as u32 {
                return None;
            }
            let total = i64::from(total);
            Some(Some(if self.sign < 0 { -total } else { total }))
        }
    }

    struct Time {
        comp: [i64; 4],
        index: usize,
        hour_offset: i64,
    }

    impl Time {
        fn is_empty(&self) -> bool {
            self.index == 0
        }
        fn is_expecting(&self, n: i64) -> bool {
            (self.index == 1 && between(n, 0, 59))
                || (self.index == 2 && between(n, 0, 59))
                || (self.index == 3 && between(n, 0, 999))
        }
        fn add(&mut self, n: i64) -> bool {
            if self.index >= 4 {
                return false;
            }
            self.comp[self.index] = n;
            self.index += 1;
            true
        }
        fn add_final(&mut self, n: i64) -> bool {
            if !self.add(n) {
                return false;
            }
            while self.index < 4 {
                self.comp[self.index] = 0;
                self.index += 1;
            }
            true
        }
        fn write(&mut self) -> Option<[i64; 4]> {
            while self.index < 4 {
                self.comp[self.index] = 0;
                self.index += 1;
            }
            let [mut hour, minute, second, ms] = self.comp;
            if self.hour_offset != NONE {
                if !between(hour, 0, 12) {
                    return None;
                }
                hour %= 12;
                hour += self.hour_offset;
            }
            let normal = between(hour, 0, 23)
                && between(minute, 0, 59)
                && between(second, 0, 59)
                && between(ms, 0, 999);
            if !normal && (hour != 24 || minute != 0 || second != 0 || ms != 0) {
                return None;
            }
            Some([hour, minute, second, ms])
        }
    }

    struct Day {
        comp: [i64; 3],
        index: usize,
        named_month: i64,
        iso: bool,
    }

    impl Day {
        fn is_empty(&self) -> bool {
            self.index == 0
        }
        fn add(&mut self, n: i64) -> bool {
            if self.index >= 3 {
                return false;
            }
            self.comp[self.index] = n;
            self.index += 1;
            true
        }
        /// `[year, month (0-based), day]`.
        fn write(&mut self) -> Option<[i64; 3]> {
            if self.index < 1 {
                return None;
            }
            while self.index < 3 {
                self.comp[self.index] = 1;
                self.index += 1;
            }
            let c = self.comp;
            let (mut year, month, day) = if self.named_month == NONE {
                if self.iso || (self.index == 3 && !between(c[0], 1, 31)) {
                    (c[0], c[1], c[2])
                } else {
                    (if self.index == 3 { c[2] } else { 0 }, c[0], c[1])
                }
            } else if self.index == 1 {
                (0, self.named_month, c[0])
            } else if !between(c[0], 1, 31) {
                (c[0], self.named_month, c[1])
            } else {
                (c[1], self.named_month, c[0])
            };
            if !self.iso {
                if between(year, 0, 49) {
                    year += 2000;
                } else if between(year, 50, 99) {
                    year += 1900;
                }
            }
            if !between(month, 1, 12) || !between(day, 1, 31) {
                return None;
            }
            Some([year, month - 1, day])
        }
    }

    fn read_milliseconds(t: Token) -> i64 {
        let mut number = t.value;
        let mut length = t.length;
        if length == 1 {
            number *= 100;
        } else if length == 2 {
            number *= 10;
        } else if length > 3 {
            length = length.min(MAX_SIGNIFICANT_DIGITS as i64);
            let mut factor = 1;
            while length > 3 {
                factor *= 10;
                length -= 1;
            }
            number /= factor;
        }
        number
    }

    fn parse_es5(s: &mut Scanner<'_>, day: &mut Day, time: &mut Time, tz: &mut Tz) -> Token {
        if s.peek().is_ascii_sign() {
            let sign_token = s.next();
            if !s.peek().is_fixed_length_number(6) {
                return sign_token;
            }
            let sign = sign_token.ascii_sign();
            let year = s.next().value;
            if sign < 0 && year == 0 {
                return sign_token;
            }
            day.add(sign * year);
        } else if s.peek().is_fixed_length_number(4) {
            let y = s.next().value;
            day.add(y);
        } else {
            return s.next();
        }
        if s.skip_symbol(b'-') {
            if !s.peek().is_fixed_length_number(2) || !between(s.peek().value, 1, 12) {
                return s.next();
            }
            let m = s.next().value;
            day.add(m);
            if s.skip_symbol(b'-') {
                if !s.peek().is_fixed_length_number(2) || !between(s.peek().value, 1, 31) {
                    return s.next();
                }
                let d = s.next().value;
                day.add(d);
            }
        }
        if s.peek().tag != TIME_SEPARATOR {
            if !s.peek().is_end() {
                return s.next();
            }
        } else {
            s.next();
            if !s.peek().is_fixed_length_number(2) || !between(s.peek().value, 0, 24) {
                return Token::BAD;
            }
            let hour_is_24 = s.peek().value == 24;
            let h = s.next().value;
            time.add(h);
            if !s.skip_symbol(b':') {
                return Token::BAD;
            }
            let p = s.peek();
            if !p.is_fixed_length_number(2)
                || !between(p.value, 0, 59)
                || (hour_is_24 && p.value > 0)
            {
                return Token::BAD;
            }
            let m = s.next().value;
            time.add(m);
            if s.skip_symbol(b':') {
                let p = s.peek();
                if !p.is_fixed_length_number(2)
                    || !between(p.value, 0, 59)
                    || (hour_is_24 && p.value > 0)
                {
                    return Token::BAD;
                }
                let sec = s.next().value;
                time.add(sec);
                if s.skip_symbol(b'.') {
                    if !s.peek().is_number() || (hour_is_24 && s.peek().value > 0) {
                        return Token::BAD;
                    }
                    let ms = read_milliseconds(s.next());
                    time.add(ms);
                }
            }
            if s.peek().is_keyword_z() {
                s.next();
                tz.set(0);
            } else if s.peek().is_ascii_sign() {
                let sign = if s.next().value == i64::from(b'+') {
                    1
                } else {
                    -1
                };
                tz.set_sign(sign);
                if s.peek().is_fixed_length_number(4) {
                    let hourmin = s.next().value;
                    let (hour, min) = (hourmin / 100, hourmin % 100);
                    if !between(hour, 0, 23) || !between(min, 0, 59) {
                        return Token::BAD;
                    }
                    tz.hour = hour;
                    tz.minute = min;
                } else {
                    if !s.peek().is_fixed_length_number(2) || !between(s.peek().value, 0, 23) {
                        return Token::BAD;
                    }
                    tz.hour = s.next().value;
                    if !s.skip_symbol(b':') {
                        return Token::BAD;
                    }
                    if !s.peek().is_fixed_length_number(2) || !between(s.peek().value, 0, 59) {
                        return Token::BAD;
                    }
                    tz.minute = s.next().value;
                }
            }
            if !s.peek().is_end() {
                return Token::BAD;
            }
        }
        if tz.is_empty() && time.is_empty() {
            tz.set(0);
        }
        day.iso = true;
        Token::END
    }

    struct Parsed {
        day: [i64; 3],
        time: [i64; 4],
        offset_s: Option<i64>,
    }

    fn parse_fields(buf: &[u8]) -> Option<Parsed> {
        let mut s = Scanner::new(buf);
        let mut tz = Tz {
            sign: NONE,
            hour: NONE,
            minute: NONE,
        };
        let mut time = Time {
            comp: [0; 4],
            index: 0,
            hour_offset: NONE,
        };
        let mut day = Day {
            comp: [0; 3],
            index: 0,
            named_month: NONE,
            iso: false,
        };
        let mut token = parse_es5(&mut s, &mut day, &mut time, &mut tz);
        if token.is_invalid() {
            return None;
        }
        let mut has_read_number = !day.is_empty();
        while !token.is_end() {
            if token.is_number() {
                has_read_number = true;
                let n = token.value;
                if s.skip_symbol(b':') {
                    if s.skip_symbol(b':') {
                        if !time.is_empty() {
                            return None;
                        }
                        time.add(n);
                        time.add(0);
                    } else {
                        if !time.add(n) {
                            return None;
                        }
                        if s.peek().is_symbol(b'.') {
                            s.next();
                        }
                    }
                } else if s.skip_symbol(b'.') && time.is_expecting(n) {
                    time.add(n);
                    if !s.peek().is_number() {
                        return None;
                    }
                    let ms = read_milliseconds(s.next());
                    if ms < 0 {
                        return None;
                    }
                    time.add_final(ms);
                } else if tz.is_expecting(n) {
                    tz.minute = n;
                } else if time.is_expecting(n) {
                    time.add_final(n);
                    let p = s.peek();
                    if !p.is_end() && !p.is_white_space() && !p.is_keyword_z() && !p.is_ascii_sign()
                    {
                        return None;
                    }
                } else {
                    if !day.add(n) {
                        return None;
                    }
                    s.skip_symbol(b'-');
                }
            } else if token.is_keyword() {
                let (kind, value) = (token.tag, token.value);
                if kind == AM_PM && !time.is_empty() {
                    time.hour_offset = value;
                } else if kind == MONTH_NAME {
                    day.named_month = value;
                    s.skip_symbol(b'-');
                } else if kind == TIME_ZONE_NAME && has_read_number {
                    tz.set(value);
                } else if has_read_number || s.peek().is_number() {
                    return None;
                }
            } else if token.is_ascii_sign() && (tz.is_utc() || !time.is_empty()) {
                tz.set_sign(token.ascii_sign());
                let (mut n, mut length) = (0, 0);
                if s.peek().is_number() {
                    let t = s.next();
                    length = t.length;
                    n = t.value;
                }
                has_read_number = true;
                if s.peek().is_symbol(b':') {
                    tz.hour = n;
                    tz.minute = NONE;
                } else if length == 2 || length == 1 {
                    tz.hour = n;
                    tz.minute = 0;
                } else if length == 4 || length == 3 {
                    tz.hour = n / 100;
                    tz.minute = n % 100;
                } else {
                    return None;
                }
            } else if (token.is_ascii_sign() || token.is_symbol(b')')) && has_read_number {
                return None;
            }
            token = s.next();
        }
        let day = day.write()?;
        let time = time.write()?;
        let offset_s = tz.write()?;
        Some(Parsed {
            day,
            time,
            offset_s,
        })
    }

    const MAX_TIME_MS: f64 = 8.64e15;
    const MS_PER_DAY: f64 = 86_400_000.0;

    fn make_day(year: i64, month: i64, date: i64) -> Option<f64> {
        if !(-1_000_000..=1_000_000).contains(&year) || !(-10_000_000..=10_000_000).contains(&month)
        {
            return None;
        }
        let mut y = year + month / 12;
        let mut m = month % 12;
        if m < 0 {
            m += 12;
            y -= 1;
        }
        const DELTA: i64 = 399_999;
        const COMMON: [i64; 12] = [0, 31, 59, 90, 120, 151, 181, 212, 243, 273, 304, 334];
        const LEAP: [i64; 12] = [0, 31, 60, 91, 121, 152, 182, 213, 244, 274, 305, 335];
        let from =
            |y: i64| 365 * (y + DELTA) + (y + DELTA) / 4 - (y + DELTA) / 100 + (y + DELTA) / 400;
        let common = y % 4 != 0 || (y % 100 == 0 && y % 400 != 0);
        let day = from(y) - from(1970)
            + if common {
                COMMON[m as usize]
            } else {
                LEAP[m as usize]
            };
        Some((day - 1) as f64 + date as f64)
    }

    pub(super) fn parse(buf: &[u8]) -> Option<i64> {
        let p = parse_fields(buf)?;
        let day = make_day(p.day[0], p.day[1], p.day[2])?;
        let [h, mi, sec, ms] = p.time.map(|x| x as f64);
        let time = h * 3_600_000.0 + mi * 60_000.0 + sec * 1000.0 + ms;
        let mut date = time + day * MS_PER_DAY;
        match p.offset_s {
            None if date.abs() > MAX_TIME_MS + MS_PER_DAY * 30.0 => return None,
            None => {}
            Some(o) => date -= o as f64 * 1000.0,
        }
        (date.abs() <= MAX_TIME_MS).then_some(date as i64)
    }
}
