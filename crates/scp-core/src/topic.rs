//! Topic addresses and access levels (SPEC section 20), shared by the relay and the broker.

/// A topic address: `local/#<name>`, `me/#<name>` or `#<name>` names a local topic (`org` None), `<org>/#<name>` one of that org's hub.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TopicRef {
    pub name: String,
    pub org: Option<String>,
}

/// `^[a-z0-9][a-z0-9._-]{0,62}$`
pub fn valid_name(name: &str) -> bool {
    let b = name.as_bytes();
    let plain = |c: u8| c.is_ascii_lowercase() || c.is_ascii_digit();
    !b.is_empty()
        && b.len() <= 63
        && plain(b[0])
        && b[1..]
            .iter()
            .all(|&c| plain(c) || matches!(c, b'.' | b'_' | b'-'))
}

/// Whether an address names a topic: its last segment starts with `#`.
pub fn is_topic(address: &str) -> bool {
    let text = address.trim();
    text.rsplit('/')
        .next()
        .is_some_and(|last| last.starts_with('#'))
}

/// The topic `address` names; `local` lists the user parts that mean this machine. None for anything else.
pub fn parse(address: &str, local: &[&str]) -> Option<TopicRef> {
    let text = address.trim();
    if !is_topic(text) {
        return None;
    }
    let parts: Vec<&str> = text.split('/').collect();
    if parts.len() > 2 {
        return None;
    }
    let name = parts.last()?.strip_prefix('#')?;
    if !valid_name(name) {
        return None;
    }
    let org = if parts.len() == 2 {
        let owner = parts[0];
        if owner.is_empty() {
            return None;
        }
        (!local.contains(&owner)).then(|| owner.to_owned())
    } else {
        None
    };
    Some(TopicRef {
        name: name.to_owned(),
        org,
    })
}

/// `private`, `tree`, `org`, `all` or `group:<name>`; `open` and `--all` read as `all`.
pub fn access(value: &str) -> Option<String> {
    match value.trim() {
        "open" | "--all" | "all" => Some("all".into()),
        v @ ("private" | "tree" | "org") => Some(v.into()),
        v => v
            .strip_prefix("group:")
            .filter(|g| valid_name(g))
            .map(|_| v.to_owned()),
    }
}

/// Whether opening a topic `to` from `from` admits no endpoint `from` did not: the same access, private, or a subset of org or all.
pub fn narrows(from: &str, to: &str) -> bool {
    to == from || to == "private" || from == "all" || (from == "org" && to != "all")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addresses() {
        let local = ["me", "local"];
        assert_eq!(
            parse("#news", &local),
            Some(TopicRef {
                name: "news".into(),
                org: None
            })
        );
        assert_eq!(
            parse("me/#news", &local),
            Some(TopicRef {
                name: "news".into(),
                org: None
            })
        );
        assert_eq!(
            parse("acme/#news", &local),
            Some(TopicRef {
                name: "news".into(),
                org: Some("acme".into())
            })
        );
        assert_eq!(parse("acme/#Bad", &local), None);
        assert_eq!(parse("a/b/#x", &local), None);
        assert_eq!(parse("/#x", &local), None);
        assert!(!is_topic("me/agent"));
    }

    #[test]
    fn access_levels() {
        assert_eq!(access("--all").as_deref(), Some("all"));
        assert_eq!(access("group:qa").as_deref(), Some("group:qa"));
        assert_eq!(access("group:Q"), None);
        assert!(narrows("org", "tree"));
        assert!(!narrows("group:qa", "tree"));
        assert!(!narrows("tree", "org"));
    }
}
