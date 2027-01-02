use crate::common::Result;
use crate::frame::{Job, fact};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

#[derive(Default)]
pub struct Cleanup {
    trees: Vec<PathBuf>,
    directories: Vec<PathBuf>,
    files: Vec<PathBuf>,
}

fn exists(path: &Path) -> io::Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

pub fn prepare(job: &Job) -> Result<Cleanup> {
    let mut cleanup = Cleanup::default();
    let case = job.args["case"].parse::<u8>()?;
    let owner = if matches!(case, 23 | 24) { "a" } else { "s" };
    if job.role != owner || case == 11 {
        return Ok(cleanup);
    }
    let run = scp_pipe::RunId::parse(&job.args["run"])?;
    if job.args["leaf"] != format!("scp-pipe-{run}-{case}") {
        return Err("invalid case leaf".into());
    }
    let leaf = job.leaf();
    if case == 22 {
        let path = leaf.with_file_name("scp");
        let existed = exists(&path)?;
        fact(format!("{} existed={existed}", path.display()));
        if !existed {
            cleanup.files.push(path.join("broker.lock"));
            cleanup.directories.push(path);
        }
        return Ok(cleanup);
    }
    let siblings: &[&str] = match case {
        5 | 23 => &["normal"],
        17 => &["other"],
        18 => &["w0", "w1"],
        20 => &["hard", "symbolic"],
        24 => &["file", "folder", "none"],
        31 => &[
            "kept",
            "moved",
            "record",
            "free",
            "lock",
            "folder",
            "publication",
        ],
        32 => &["broker", "moved", "sibling", "control"],
        33 => &["crash", "close", "foreign"],
        _ => &[],
    };
    for suffix in siblings {
        cleanup.trees.push(leaf.with_extension(suffix));
    }
    match case {
        19 => {
            for index in 0..8 {
                let path = leaf.with_extension(format!("crash{index}"));
                cleanup.trees.push(path);
            }
        }
        20 => cleanup.directories.push(leaf.with_extension("link")),
        23 => {
            let low = super::folders::local_low()?;
            cleanup.directories.push(low.join(&job.args["leaf"]));
        }
        _ => {}
    }
    if !matches!(case, 19 | 24 | 31..=33) {
        cleanup.trees.push(leaf);
    }
    for path in cleanup.trees.iter().chain(&cleanup.directories) {
        if exists(path)? {
            return Err(format!("case path already exists: {}", path.display()).into());
        }
    }
    Ok(cleanup)
}

pub(super) fn removed(path: &Path, result: io::Result<()>) {
    if let Err(error) = result
        && error.kind() != io::ErrorKind::NotFound
    {
        fact(format!("cleanup {}: {error}", path.display()));
    }
}

impl Cleanup {
    pub fn remove(self) {
        for path in self.files {
            removed(&path, fs::remove_file(&path));
        }
        for path in self.directories {
            removed(&path, fs::remove_dir(&path));
        }
        for path in self.trees {
            removed(&path, fs::remove_dir_all(&path));
        }
    }
}
