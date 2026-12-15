use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Command;

pub fn write_executable(path: impl AsRef<Path>, script: &str, mode: u32) {
    let path = path.as_ref();
    // Only the child opens the script for writing. A concurrent fork inheriting
    // a writer can make exec fail with ETXTBSY even after we close it.
    let status = Command::new("/bin/sh")
        .args(["-c", r#"printf '%s' "$1" > "$2""#, "sh", script])
        .arg(path)
        .status()
        .unwrap();
    assert!(status.success(), "writing {}: {status}", path.display());
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
}
