use super::super::cleanup;
use crate::access;
use crate::common::{Security, ok, wide};
use crate::frame::{Job, fact};
use scp_pipe::fixtures::state_descriptor;
use std::fs;
use std::io;
use std::path::Path;
use std::ptr::null;
use windows_sys::Win32::Security::{SE_SACL_PROTECTED, SECURITY_ATTRIBUTES};
use windows_sys::Win32::Storage::FileSystem::CreateDirectoryW;

fn product(job: &Job, path: &Path, directory: bool, protected: bool) -> io::Result<()> {
    let mut words = state_descriptor(&job.me.id.sid, directory)?;
    if protected {
        words[0] |= u32::from(SE_SACL_PROTECTED) << 16;
    }
    let attributes = SECURITY_ATTRIBUTES {
        nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: words.as_mut_ptr().cast(),
        bInheritHandle: 0,
    };
    // SAFETY: The aligned descriptor and terminated name live through synchronous creation.
    unsafe {
        if directory {
            ok(CreateDirectoryW(wide(path).as_ptr(), &attributes))
        } else {
            access::create_file(path, &attributes)
        }
    }
}

fn probe(name: &str, path: &Path, call: &str, create: impl FnOnce() -> io::Result<()>) {
    let (code, sddl) = match create() {
        Ok(()) => {
            let text = access::file(path)
                .map(|view| view.sddl)
                .unwrap_or_else(|error| format!("<read: {error}>"));
            (0, text)
        }
        Err(error) => (error.raw_os_error().unwrap_or(-1), format!("<{error}>")),
    };
    fact(format!("probe {name} {call} code={code} sddl={sddl}"));
}

pub(super) fn run(job: &Job) {
    let root = job.leaf();
    if let Err(error) = fs::create_dir(&root) {
        fact(format!("probe scratch {}: {error}", root.display()));
        return;
    }
    let me = &job.me.sid;
    let dacl = format!("D:P(D;OICI;FA;;;NU)(A;OICI;FA;;;{me})");
    for (name, sddl) in [
        ("no-label", format!("O:{me}{dacl}")),
        ("label", format!("{dacl}S:(ML;OICI;NWNRNX;;;ME)")),
    ] {
        let path = root.join(name);
        probe(name, &path, "CreateDirectoryW", || {
            Security::new(&sddl)?.mkdir(&path)
        });
    }
    for name in ["product", "protected"] {
        let path = root.join(name);
        probe(name, &path, "CreateDirectoryW", || {
            product(job, &path, true, name == "protected")
        });
    }
    let folder = root.join("product");
    let explicit = folder.join("file-explicit");
    probe("file-explicit", &explicit, "CreateFileW", || {
        product(job, &explicit, false, false)
    });
    let inherited = folder.join("file-inherited");
    probe("file-inherited", &inherited, "CreateFileW", || {
        // SAFETY: Null attributes request normal inheritance.
        unsafe { access::create_file(&inherited, null()) }
    });
    cleanup::removed(&root, fs::remove_dir_all(&root));
}
