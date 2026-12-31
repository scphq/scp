//! Generated handles and their labels for untitled agents.

use crate::tools::quote;
use serde_json::Value;

/// the harness in words, by the short name a generated handle starts with
const HARNESS_WORDS: [(&str, &str); 17] = [
    ("agy", "Agy"),
    ("claude", "Claude"),
    ("claude-desktop", "Claude Desktop"),
    ("cli", "CLI"),
    ("codex", "Codex"),
    ("codex-desktop", "Codex Desktop"),
    ("cowork", "Cowork"),
    ("gemini", "Gemini"),
    ("grok", "Grok"),
    ("hook", "Hook"),
    ("kimi", "Kimi"),
    ("mcp", "MCP"),
    ("muse", "Muse"),
    ("opencode", "OpenCode"),
    ("pi", "Pi"),
    ("shell", "Shell"),
    ("t3code", "T3 Code"),
];

/// six lowercase hex digits with a digit and a letter among them, so a folder named `facade` or `202612` is no code
fn is_code(code: &str) -> bool {
    code.len() == 6
        && code.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
        && code.bytes().any(|b| b.is_ascii_digit())
        && code.bytes().any(|b| b.is_ascii_lowercase())
}

/// 24 random bits, rejecting codes that look like words or numbers.
pub fn draw_code() -> String {
    loop {
        let code = hex::encode(rand::random::<[u8; 3]>());
        if is_code(&code) {
            return code;
        }
    }
}

pub fn draw_handle(harness: &str) -> String {
    let short = match harness {
        "claude-cowork" => "cowork",
        _ => crate::identity::short_name(harness),
    };
    let prefix = crate::identity::handle_prefix(short, 56);
    format!("{prefix}-{}", draw_code())
}

/// the `<n>` of the `-<n>` a broker adds to a taken handle, 2 to 999
fn is_suffix(n: &str) -> bool {
    n.len() <= 3
        && n.bytes().all(|b| b.is_ascii_digit())
        && !n.starts_with('0')
        && !matches!(n, "" | "1")
}

/// "Claude 3fa9c2" for `local/claude-3fa9c2`; none when the handle is not a known harness and a code
pub fn code_label(address: &str) -> Option<String> {
    let handle = address.rsplit('/').next()?;
    HARNESS_WORDS.iter().find_map(|(short, words)| {
        let rest = handle.strip_prefix(short)?.strip_prefix('-')?;
        let (code, n) = match rest.split_once('-') {
            Some((code, n)) => (code, Some(n)),
            None => (rest, None),
        };
        (is_code(code) && n.is_none_or(is_suffix)).then(|| format!("{words} {rest}"))
    })
}

fn field<'a>(e: &'a Value, key: &str) -> Option<&'a str> {
    e.get(key).and_then(Value::as_str).filter(|v| !v.is_empty())
}

fn label_of(e: &Value) -> Option<String> {
    code_label(field(e, "address")?)
}

/// an agent's title in a list line; the label of a code goes without the quotes that mark what an agent wrote
pub fn title_note(e: &Value) -> Option<String> {
    let shown = field(e, "title").map(quote).or_else(|| label_of(e))?;
    Some(format!("title {shown}"))
}

/// the title line of relay_whoami: it still says when none is set
pub fn own_title(e: &Value) -> String {
    match (field(e, "title"), label_of(e)) {
        (Some(title), _) => quote(title),
        (None, Some(label)) => format!("none, shown as {label}"),
        (None, None) => "none".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn draws_valid_handles_with_a_mixed_hex_code() {
        let cases: Vec<Value> = serde_json::from_str(include_str!(
            "../../../packages/core/src/testing/fixtures/draw-handle.json"
        ))
        .unwrap();
        for case in cases {
            let mut handles = std::collections::HashSet::new();
            for _ in 0..16 {
                let handle = draw_handle(case["harness"].as_str().unwrap());
                assert!(scp_core::address::valid_handle(&handle));
                let (prefix, code) = handle.rsplit_once('-').unwrap();
                assert_eq!(case["prefix"], prefix);
                assert!(is_code(code));
                handles.insert(handle);
            }
            assert!(handles.len() > 1);
        }
        assert!(!is_code("facade"));
        assert!(!is_code("123456"));
    }

    #[test]
    fn a_handle_of_a_known_harness_and_a_code_has_a_label() {
        let fixture: Value = serde_json::from_str(include_str!(
            "../../../packages/core/src/testing/fixtures/agent-code.json"
        ))
        .unwrap();
        for case in fixture["labels"].as_array().unwrap() {
            assert_eq!(label_of(case).as_deref(), case["label"].as_str(), "{case}");
        }
        let words = fixture["words"].as_object().unwrap();
        assert_eq!(words.len(), HARNESS_WORDS.len());
        for (short, words) in HARNESS_WORDS {
            assert_eq!(fixture["words"][short], words);
        }
    }

    #[test]
    fn a_label_goes_without_quotes_and_whoami_still_says_none() {
        let coded = json!({"address": "local/claude-3fa9c2", "title": null});
        assert_eq!(title_note(&coded).unwrap(), "title Claude 3fa9c2");
        assert_eq!(own_title(&coded), "none, shown as Claude 3fa9c2");
        let titled = json!({"address": "local/claude-3fa9c2", "title": "Index \"docs\""});
        assert_eq!(title_note(&titled).unwrap(), r#"title "Index \"docs\"""#);
        assert_eq!(own_title(&titled), r#""Index \"docs\"""#);
        let named = json!({"address": "local/indexer", "title": null});
        assert_eq!(title_note(&named), None);
        assert_eq!(own_title(&named), "none");
    }
}
