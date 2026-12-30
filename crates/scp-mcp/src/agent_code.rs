//! The label of an agent that has a generated code for a handle and no title.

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
    fn a_handle_of_a_known_harness_and_a_code_has_a_label() {
        let fixture: Value = serde_json::from_str(include_str!(
            "../../../packages/core/src/testing/fixtures/agent-code.json"
        ))
        .unwrap();
        for case in fixture["labels"].as_array().unwrap() {
            let address = case["address"].as_str().unwrap();
            assert_eq!(
                code_label(address).as_deref(),
                case["label"].as_str(),
                "{address}"
            );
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
