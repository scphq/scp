use std::collections::{BTreeMap, BTreeSet};

pub fn judge(file: Option<&str>, names: &str) -> Result<usize, &'static str> {
    let file = file.ok_or("missing file")?;
    if file.is_empty() {
        return Err("empty file");
    }
    let mut lines = file.strip_suffix('\n').ok_or("cut file")?.split('\n');
    let end = lines.next_back().unwrap_or_default();
    let count = end.strip_prefix("end=").ok_or("missing end")?;
    let mut remaining: BTreeSet<_> = names.split_whitespace().collect();
    let total = remaining.len();
    if total == 0 || total != names.split_whitespace().count() {
        return Err("invalid plan");
    }
    for line in lines {
        match line.split_once('=') {
            Some(("fact" | "refusal", value)) if !value.is_empty() => {}
            Some(("check", value)) => {
                let mut fields = value.split('\t');
                let name = fields.next().unwrap_or_default();
                if !remaining.remove(name) {
                    return Err("duplicate or unknown check");
                }
                if fields.next() != Some("ok") {
                    return Err("failed or skipped check");
                }
                for _ in 0..2 {
                    if fields.next().is_none_or(str::is_empty) {
                        return Err("missing expected or actual");
                    }
                }
                if fields.next().is_some() {
                    return Err("extra field");
                }
            }
            _ => return Err("unexpected line"),
        }
    }
    if !remaining.is_empty() {
        return Err("missing check");
    }
    if count != total.to_string() {
        return Err("wrong count");
    }
    Ok(total)
}

pub fn process(text: &str) -> Result<(u32, u64), &'static str> {
    let mut lines = text.lines();
    let pid = lines
        .next()
        .and_then(|v| v.strip_prefix("pid="))
        .ok_or("no pid")?;
    let time = lines
        .next()
        .and_then(|v| v.strip_prefix("created="))
        .ok_or("no creation time")?;
    let pid = pid.parse().map_err(|_| "bad pid")?;
    let created = time.parse().map_err(|_| "bad creation time")?;
    if pid == 0 || created == 0 {
        return Err("invalid process");
    }
    Ok((pid, created))
}

pub fn identity(text: &str, account: &str, sid: &str) -> Result<(), &'static str> {
    process(text)?;
    let mut fields = BTreeMap::new();
    for line in text.lines() {
        let (key, value) = line.split_once('=').ok_or("bad identity")?;
        if fields.insert(key, value).is_some() {
            return Err("duplicate identity field");
        }
    }
    let get = |key: &str| fields.get(key).copied().ok_or("missing identity field");
    if get("sid")? != sid || get("network")? != "false" {
        return Err("unexpected process or user");
    }
    let level = get("integrity")?;
    let elevated = get("elevated")?;
    let logon = get("logon")?;
    let impersonate = get("impersonate")?;
    if !matches!(impersonate, "true" | "false") {
        return Err("invalid privilege field");
    }
    let valid = match account {
        "a" | "b" | "low" => {
            let expected = if account == "low" { "0x1000" } else { "0x2000" };
            level == expected && elevated == "false" && logon == "2"
        }
        "service" => sid == "S-1-5-19" && impersonate == "true",
        _ => false,
    };
    if !valid {
        return Err("unexpected token");
    }
    Ok(())
}

pub fn self_test() {
    let one = "check=x\tok\t1\t1\n";
    let good = format!("fact=hello\n{one}refusal=reason\nend=1\n");
    assert_eq!(judge(Some(&good), "x"), Ok(1));
    assert_eq!(judge(None, "x"), Err("missing file"));
    for (text, why) in [
        (String::new(), "empty file"),
        (format!("{one}end=1"), "cut file"),
        (one.into(), "missing end"),
        ("end=0\n".into(), "missing check"),
        (format!("{one}{one}end=2\n"), "duplicate or unknown check"),
        (good.replace("=x", "=y"), "duplicate or unknown check"),
        (good.replace("ok", "skip"), "failed or skipped check"),
        (good.replace("ok", "bad"), "failed or skipped check"),
        (good.replace("\t1\t1", "\t1"), "missing expected or actual"),
        (good.replace("end=1", "end=0"), "wrong count"),
        (format!("panic=oops\n{good}"), "unexpected line"),
        (format!("end=1\n{good}"), "unexpected line"),
        (format!("skip=y\n{good}"), "unexpected line"),
    ] {
        assert_eq!(judge(Some(&text), "x"), Err(why), "{text:?}");
    }
    let id = "pid=1\ncreated=2\nsid=A\nnetwork=false\nintegrity=0x2000\n\
              elevated=false\nlogon=2\nimpersonate=false\n";
    assert_eq!(process(id), Ok((1, 2)));
    assert_eq!(identity(id, "a", "A"), Ok(()));
    for bad in [
        id.replace("sid=A", "sid=B"),
        id.replace("network=false", "network=true"),
        id.replace("elevated=false", "elevated=true"),
        id.replace("logon=2", "logon=3"),
        id.replace("0x2000", "0x1000"),
        id.replace("created=2", "created=0"),
    ] {
        assert!(identity(&bad, "a", "A").is_err());
    }
    assert!(identity(id, "low", "A").is_err());
    assert!(identity(id, "service", "A").is_err());
    let low = id.replace("0x2000", "0x1000");
    assert_eq!(identity(&low, "low", "A"), Ok(()));
    let service = id.replace("sid=A", "sid=S-1-5-19");
    assert!(identity(&service, "service", "S-1-5-19").is_err());
    let enabled = service.replace("impersonate=false", "impersonate=true");
    assert_eq!(identity(&enabled, "service", "S-1-5-19"), Ok(()));
}
