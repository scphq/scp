use super::open::{self, Mode};
use super::{Handle, state, token, volume};
use crate::publication::{self, Observation};
use crate::status::Budget;
use crate::{Error, descriptor::Kind, directory_bytes, identity::Identity, path};
use std::env;
use std::ffi::{OsStr, OsString};
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::{AsHandle, BorrowedHandle};
use std::sync::Arc;

#[derive(Clone, Debug)]
pub struct PrivateDir {
    handle: Arc<Handle>,
    pub(super) identity: Identity,
    bytes: Vec<u8>,
}

#[derive(Debug)]
pub struct PrivateFile {
    pub(super) handle: Handle,
    name: String,
    sid: Vec<u8>,
    publication: bool,
}

pub use crate::path::FileOptions;

pub fn state_dir(over: Option<&OsStr>) -> Result<PrivateDir, Error> {
    directory(over, true)
}

pub fn existing_state_dir(over: Option<&OsStr>) -> Result<PrivateDir, Error> {
    directory(over, false)
}

fn location(over: Option<&OsStr>, token: &Handle) -> Result<OsString, Error> {
    if let Some(path) = over.filter(|s| !s.is_empty()) {
        return Ok(path.to_owned());
    }
    if let Some(path) = env::var_os("SCP_DIR").filter(|s| !s.is_empty()) {
        return Ok(path);
    }
    let (mut base, suffix) = match env::var_os("LOCALAPPDATA").filter(|s| !s.is_empty()) {
        Some(local) => (local, "scp"),
        None => (token::profile(token)?, r"AppData\Local\scp"),
    };
    let last = base.encode_wide().last();
    if last == Some(u16::from(b':')) {
        return Err(state("directory", "drive-relative base path"));
    }
    if !matches!(last, Some(47 | 92)) {
        base.push("\\");
    }
    base.push(suffix);
    Ok(base)
}

fn verified_bytes(handle: &Handle) -> Result<Vec<u8>, Error> {
    directory_bytes(&volume::final_path(handle)?)
        .map_err(|_| state("directory", "invalid final path"))
}

fn directory(over: Option<&OsStr>, create: bool) -> Result<PrivateDir, Error> {
    let (identity, token) = token::own()?;
    let path: Vec<_> = location(over, &token)?.encode_wide().collect();
    let invalid = || state("directory", "invalid path");
    let (drive, parts) = path::parse(&path).ok_or_else(invalid)?;
    let (leaf, parents) = parts.split_last().ok_or_else(invalid)?;
    let budget = Budget::new(None);
    let root = volume::root(drive, budget)?;
    open::check(&root, &format!(r"{drive}:\"), None, &identity.sid, false)?;
    let mut ancestors = Vec::new();
    for name in parents {
        let parent = ancestors.last().unwrap_or(&root);
        let next = open::relative(parent, name, Mode::Ancestor, &identity.sid, budget)?;
        ancestors.push(next);
    }
    let parent = ancestors.last().unwrap_or(&root);
    let handle = open::relative(
        parent,
        leaf,
        Mode::Directory { create },
        &identity.sid,
        budget,
    )?;
    Ok(PrivateDir {
        bytes: verified_bytes(&handle)?,
        handle: Arc::new(handle),
        identity,
    })
}

impl PrivateDir {
    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }

    pub fn check(&self) -> Result<(), Error> {
        open::check(
            &self.handle,
            "directory",
            Some(Kind::Directory),
            &self.identity.sid,
            false,
        )?;
        if verified_bytes(&self.handle)? != self.bytes {
            return Err(state("directory", "final path changed"));
        }
        Ok(())
    }

    pub(super) fn observe_publication(&self, expected: &[u8]) -> Observation {
        let opened = open::publication_once(&self.handle, &self.identity.sid);
        publication::observe(expected, opened, |file| Ok(file.metadata()?.len()))
    }

    pub fn open_file(&self, name: &str, options: FileOptions) -> Result<PrivateFile, Error> {
        self.open_with(name, options, Budget::new(None))
    }

    pub(super) fn open_with(
        &self,
        name: &str,
        options: FileOptions,
        budget: Budget,
    ) -> Result<PrivateFile, Error> {
        let handle = open::relative(
            &self.handle,
            name,
            Mode::File(options),
            &self.identity.sid,
            budget,
        )?;
        Ok(PrivateFile {
            handle,
            name: name.to_owned(),
            sid: self.identity.sid.clone(),
            publication: options.publication_reader(name),
        })
    }

    pub fn create_file(&self, name: &str) -> Result<PrivateFile, Error> {
        self.open_file(name, FileOptions::CreateNew)
    }

    pub fn check_file(&self, name: &str) -> Result<(), Error> {
        self.open_file(name, FileOptions::Read).map(drop)
    }
}

impl PrivateFile {
    pub fn check(&self) -> Result<(), Error> {
        open::check(
            &self.handle,
            &self.name,
            Some(Kind::File),
            &self.sid,
            self.publication,
        )
    }
}

impl AsHandle for PrivateFile {
    fn as_handle(&self) -> BorrowedHandle<'_> {
        self.handle.as_handle()
    }
}

impl From<PrivateFile> for std::fs::File {
    fn from(file: PrivateFile) -> Self {
        file.handle.into()
    }
}
