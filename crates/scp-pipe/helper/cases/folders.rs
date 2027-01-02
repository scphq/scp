mod probes;

use super::{LINE, deadline, echo, exchange, start};
use crate::access::{self, Ace};
use crate::common::{Result, Security, outcome};
use crate::frame::{Job, check, fact, success};
use scp_pipe::{Error, dial, existing_state_dir, state_dir};
use std::ffi::OsString;
use std::fs;
use std::os::windows::ffi::OsStringExt;
use std::path::{Path, PathBuf};
use std::ptr::null_mut;
use windows_sys::Win32::System::Com::CoTaskMemFree;
use windows_sys::Win32::UI::Shell::{
    FOLDERID_LocalAppDataLow, KF_FLAG_CREATE, SHGetKnownFolderPath,
};

pub fn files(job: &Job) -> Result {
    let path = job.leaf();
    let dir = state_dir(Some(path.as_os_str()))?;
    let (_listener, _) = start(job, &dir)?;
    let view = access::file(&path)?;
    fact(format!("folder {}", view.sddl));
    check(
        "folder",
        view.protected && view.private(&job.me.sid, 3),
        "protected, OICI deny NU / allow owner, OICI ME 7",
        format!("{view:?}"),
    );
    for (name, file) in [("lock", "broker.lock"), ("publication", "broker.pipe")] {
        let view = access::file(&path.join(file))?;
        fact(format!("{file} {}", view.sddl));
        let label =
            matches!(view.labels.as_slice(), [Ace(17, 0 | 16, 7, sid)] if sid == "S-1-16-8192");
        check(
            name,
            view.owner_and_dacl(&job.me.sid, 0) && label,
            "owner, deny NU / allow owner, one ME 7",
            format!("{view:?}"),
        );
    }
    fs::write(path.join("sqlite-wal"), b"sample")?;
    let view = access::file(&path.join("sqlite-wal"))?;
    fact(format!("sqlite-wal {}", view.sddl));
    check(
        "inherited",
        !view.protected
            && (view.owner_and_dacl(&job.me.sid, 0) || view.owner_and_dacl(&job.me.sid, 16))
            && view.labels == [Ace(17, 16, 7, "S-1-16-8192".into())],
        "not protected, deny NU / allow owner from the folder, one inherited ME 7",
        format!("{view:?}"),
    );
    success("verified", dir.check_file("sqlite-wal"))?;
    let sibling = path.with_extension("normal");
    fs::create_dir(&sibling)?;
    let file = sibling.join("sqlite-wal");
    fs::write(&file, b"sample")?;
    let normal = access::file(&file)?;
    check(
        "normal",
        normal.labels.is_empty() && normal.entries.iter().all(|ace| ace.3 != "S-1-5-2"),
        "no label, no S-1-5-2 entry",
        format!("{normal:?}"),
    );
    Ok(())
}

fn file_row(job: &Job, key: &str, file: bool, label: &str, reason: &str) -> Result {
    let base = job.leaf().join(key);
    let owner = &job.me.sid;
    let flags = if file { "" } else { "OICI" };
    let protected = if key == "unprotected" { "" } else { "P" };
    let extra = if key.ends_with("everyone") {
        "(A;;FR;;;WD)"
    } else {
        ""
    };
    let sacl = if label.is_empty() { "" } else { "S:" };
    let sddl =
        format!("D:{protected}(D;{flags};FA;;;NU)(A;{flags};FA;;;{owner}){extra}{sacl}{label}");
    let target = if file {
        base.join("broker.lock")
    } else {
        base.clone()
    };
    let security = Security::new(&sddl)?;
    let dir = if file {
        let dir = state_dir(Some(base.as_os_str()))?;
        if label.is_empty() {
            let source = job.leaf().join("unlabelled");
            access::create(&source, &security)?;
            fs::rename(source, &target)?;
        } else {
            access::create(&target, &security)?;
        }
        Some(dir)
    } else {
        security.mkdir(&target)?;
        None
    };
    let view = access::file(&target)?;
    if key == "file-absent" {
        check(
            "file-unlabelled",
            view.labels.is_empty(),
            "no label after rename",
            format!("{view:?}"),
        );
    }
    let before = view.sddl;
    let result = if let Some(dir) = dir {
        let result = dial(&dir, deadline()).map(drop);
        if reason.is_empty() {
            dir.check_file("broker.lock")?;
        }
        result
    } else {
        existing_state_dir(Some(base.as_os_str())).map(drop)
    };
    let after = access::file(&target)?.sddl;
    let object = if file { "broker.lock" } else { key };
    let expected = if reason.is_empty() {
        if file {
            "NotRunning".into()
        } else {
            "Ok".into()
        }
    } else {
        format!("{object}: {reason}")
    };
    let valid = match &result {
        Ok(()) => expected == "Ok",
        Err(Error::NotRunning) => expected == "NotRunning",
        Err(Error::State(detail)) => *detail == expected,
        _ => false,
    };
    check(
        key,
        valid && before == after,
        format!("{expected}, unchanged"),
        format!("{} before={before} after={after}", outcome(&result)),
    );
    Ok(())
}

pub fn wrong(job: &Job) -> Result {
    fs::create_dir(job.leaf())?;
    let full = "(ML;OICI;NWNRNX;;;ME)";
    let plain = "(ML;;NWNRNX;;;ME)";
    let absent = "found 0 mandatory labels";
    for (key, label, reason) in [
        ("absent", "", absent),
        (
            "flags",
            plain,
            "wrong mandatory label S-1-16-8192 mask 0x7 flags 0x0",
        ),
        (
            "nw",
            "(ML;OICI;NW;;;ME)",
            "wrong mandatory label S-1-16-8192 mask 0x1 flags 0x3",
        ),
        (
            "nwnr",
            "(ML;OICI;NWNR;;;ME)",
            "wrong mandatory label S-1-16-8192 mask 0x3 flags 0x3",
        ),
        ("unprotected", full, "unprotected DACL"),
        ("everyone", full, "untrusted grant"),
        ("good", full, ""),
        ("file-absent", "", absent),
        (
            "file-nwnr",
            "(ML;;NWNR;;;ME)",
            "wrong mandatory label S-1-16-8192 mask 0x3 flags 0x0",
        ),
        ("file-everyone", plain, "untrusted grant"),
        ("file-good", plain, ""),
    ] {
        file_row(job, key, key.starts_with("file-"), label, reason)?;
    }
    Ok(())
}

pub fn default_dir(job: &Job) -> Result {
    if job.role == "s" {
        let over = std::env::var_os("SCP_DIR");
        check("unset", over.is_none(), "unset", format!("{over:?}"));
        let path = PathBuf::from(std::env::var("LOCALAPPDATA")?).join("scp");
        probes::run(job);
        let result = state_dir(None);
        if let Err(error @ Error::State(_)) = &result {
            fact(error);
        }
        let mut walked = 0;
        let ancestors: Vec<_> = path.ancestors().collect();
        for folder in ancestors.iter().rev() {
            if !folder.try_exists()? {
                fact(format!("{} missing", folder.display()));
                continue;
            }
            let view = access::file(folder)?;
            fact(format!(
                "{} owner={} sddl={} free={} links={:?}",
                folder.display(),
                view.owner,
                view.sddl,
                view.free,
                access::links(folder),
            ));
            walked += 1;
        }
        check("walk", walked == ancestors.len(), ancestors.len(), walked);
        let dir = result?;
        let explicit = existing_state_dir(Some(path.as_os_str()))?;
        check(
            "default",
            dir.bytes() == explicit.bytes(),
            String::from_utf8_lossy(explicit.bytes()),
            String::from_utf8_lossy(dir.bytes()),
        );
        let (listener, _) = start(job, &dir)?;
        job.send("serving")?;
        success("answer", echo(&listener.accept()?, LINE.len()))?;
    } else {
        job.wait("serving")?;
        let conn = dial(&existing_state_dir(None)?, deadline())?;
        success("echo", exchange(&conn, LINE))?;
    }
    Ok(())
}

pub(super) fn local_low() -> Result<PathBuf> {
    let mut raw = null_mut();
    // SAFETY: The known folder GUID is fixed and a successful query returns a task-allocated path.
    unsafe {
        let status = SHGetKnownFolderPath(
            &FOLDERID_LocalAppDataLow,
            KF_FLAG_CREATE as u32,
            null_mut(),
            &mut raw,
        );
        if status < 0 {
            return Err(format!("SHGetKnownFolderPath: {status:#x}").into());
        }
        let mut len = 0;
        while *raw.add(len) != 0 {
            len += 1;
        }
        let path = OsString::from_wide(std::slice::from_raw_parts(raw, len));
        CoTaskMemFree(raw.cast());
        Ok(path.into())
    }
}

fn ancestor(job: &Job, key: &str, parent: &Path, reason: Option<&str>) -> Result {
    let leaf = parent.join(&job.args["leaf"]);
    let result = state_dir(Some(leaf.as_os_str()));
    let exists = leaf.try_exists()?;
    let expected = match reason {
        Some(why) => format!("{}: {why}", parent.file_name().unwrap().to_string_lossy()),
        None => "Ok".into(),
    };
    let valid = match &result {
        Err(Error::State(detail)) => !exists && *detail == expected,
        Ok(_) => exists && reason.is_none(),
        _ => false,
    };
    check(
        key,
        valid,
        expected,
        format!("{} exists={exists}", outcome(&result)),
    );
    Ok(())
}

pub fn low(job: &Job) -> Result {
    let low = local_low()?;
    let view = access::file(&low)?;
    fact(format!("{} {}", low.display(), view.sddl));
    let label = matches!(view.labels.as_slice(), [Ace(17, flags, _, sid)]
        if flags & 8 == 0 && sid == "S-1-16-4096");
    check("label", label, "effective low label", format!("{view:?}"));
    let reason = Some("state directory cannot live under a low-integrity folder");
    ancestor(job, "local-low", &low, reason)?;
    let explicit = job.leaf();
    Security::new(&format!("D:P(A;;FA;;;{})S:(ML;;NW;;;LW)", job.me.sid))?.mkdir(&explicit)?;
    ancestor(job, "explicit", &explicit, reason)?;
    let normal = job.leaf().with_extension("normal");
    fs::create_dir(&normal)?;
    ancestor(job, "normal", &normal, None)
}

pub fn grant(job: &Job) -> Result {
    let b = &job.args["b"];
    let reason = format!("{b} has FILE_ADD_FILE");
    for (key, mask) in [("file", 2), ("folder", 4), ("none", 0)] {
        let path = job.leaf().with_extension(key);
        let mut sddl = format!("D:P(A;;FA;;;{})", job.me.sid);
        if mask != 0 {
            sddl.push_str(&format!("(A;;0x{mask:x};;;{b})"));
        }
        Security::new(&sddl)?.mkdir(&path)?;
        ancestor(job, key, &path, (mask == 2).then_some(reason.as_str()))?;
    }
    Ok(())
}
