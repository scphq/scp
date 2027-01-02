use super::{peer, private, start};
use crate::common::{Result, ok, outcome, owned};
use crate::frame::{Job, check, success};
use crate::{access, raw, token};
use scp_pipe::fixtures::{open_client, raw_client, raw_server, with_waiting};
use scp_pipe::state_dir;
use std::io;
use std::mem::offset_of;
use std::os::windows::io::{AsRawHandle, OwnedHandle};
use std::ptr::null_mut;
use windows_sys::Win32::Foundation::{
    ERROR_CANT_OPEN_ANONYMOUS, GENERIC_READ, GENERIC_WRITE, GetLastError,
};
use windows_sys::Win32::Security::{
    RevertToSelf, SID_AND_ATTRIBUTES, SecurityImpersonation, TOKEN_GROUPS, TOKEN_QUERY,
    TokenGroups, TokenImpersonationLevel, TokenUser,
};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_FLAG_FIRST_PIPE_INSTANCE, FILE_FLAG_OVERLAPPED,
};
use windows_sys::Win32::System::Pipes::{
    GetNamedPipeClientProcessId, ImpersonateNamedPipeClient, PIPE_REJECT_REMOTE_CLIENTS,
};
use windows_sys::Win32::System::Threading::{GetCurrentThread, OpenThreadToken};

const ACCESS: u32 = GENERIC_READ | GENERIC_WRITE;

enum Observation {
    Denied(u32),
    User(String, i32),
    Groups(Vec<String>),
}

fn observe(job: &Job, pipe: &OwnedHandle, key: &str, network: bool) -> Result<Observation> {
    raw::read_byte(job, pipe, key)?;
    let handle = pipe.as_raw_handle();
    if !network {
        let mut pid = 0;
        // SAFETY: The connected test pipe and writable DWORD outlive the query.
        unsafe { ok(GetNamedPipeClientProcessId(handle, &mut pid))? };
        if pid != job.pid("c")? {
            return Err("unexpected local client".into());
        }
    }
    let mut raw = null_mut();
    // SAFETY: The pipe stays live. Only query access is requested and no return precedes revert.
    let token = unsafe {
        ok(ImpersonateNamedPipeClient(handle))?;
        let opened = OpenThreadToken(GetCurrentThread(), TOKEN_QUERY, 1, &mut raw);
        let code = GetLastError();
        if RevertToSelf() == 0 {
            std::process::abort();
        }
        if opened == 0 {
            return Ok(Observation::Denied(code));
        }
        owned(raw)?
    };
    if network {
        let data = token::info(&token, TokenGroups)?;
        // SAFETY: The TokenGroups buffer owns the inline array and every referenced SID.
        let groups = unsafe {
            let ptr = data.as_ptr().cast::<u8>();
            let entries = std::slice::from_raw_parts(
                ptr.add(offset_of!(TOKEN_GROUPS, Groups))
                    .cast::<SID_AND_ATTRIBUTES>(),
                *ptr.cast::<u32>() as usize,
            );
            entries
                .iter()
                .map(|g| token::sid_text(g.Sid))
                .collect::<io::Result<Vec<_>>>()?
        };
        Ok(Observation::Groups(groups))
    } else {
        let data = token::info(&token, TokenUser)?;
        // SAFETY: TokenUser starts with SID_AND_ATTRIBUTES and owns its SID storage.
        let user = unsafe { token::sid_text((*data.as_ptr().cast::<SID_AND_ATTRIBUTES>()).Sid)? };
        let level = token::info(&token, TokenImpersonationLevel)?[0] as i32;
        Ok(Observation::User(user, level))
    }
}

fn send(job: &Job, key: &str, client: io::Result<OwnedHandle>) -> Result {
    let client = success(key, client)?;
    raw::write_byte(&client)?;
    job.send(&format!("sent-{key}"))?;
    job.wait(&format!("seen-{key}"))
}

pub fn sqos(job: &Job) -> Result {
    for key in ["anonymous", "default"] {
        let name = format!(r"\\.\pipe\{}-{key}", job.args["leaf"]);
        if job.role == "s" {
            let sddl = format!("D:P(A;;FA;;;LS)(A;;FA;;;{})", job.args["a"]);
            let pipe = raw::server(&name, &sddl)?;
            let result = observe(job, &pipe, key, false)?;
            let expected = if key == "anonymous" {
                "1347".to_owned()
            } else {
                format!("{} SecurityImpersonation", job.args["a"])
            };
            let (pass, got) = match result {
                Observation::Denied(code) => (
                    key == "anonymous" && code == ERROR_CANT_OPEN_ANONYMOUS,
                    code.to_string(),
                ),
                Observation::User(user, level) => (
                    key == "default" && user == job.args["a"] && level == SecurityImpersonation,
                    format!("{user} level={level}"),
                ),
                Observation::Groups(_) => unreachable!(),
            };
            check(key, pass, expected, got);
            job.send(&format!("seen-{key}"))?;
        } else {
            job.wait(key)?;
            let client = if key == "anonymous" {
                open_client(&name, ACCESS)
            } else {
                raw_client(&name, ACCESS, FILE_FLAG_OVERLAPPED, 0)
            };
            send(job, key, client)?;
        }
    }
    Ok(())
}

fn loopback(name: &str) -> io::Result<OwnedHandle> {
    let suffix = name
        .strip_prefix(r"\\.\pipe\")
        .ok_or(io::ErrorKind::InvalidInput)?;
    let remote = format!(r"\\localhost\pipe\{suffix}");
    raw_client(&remote, ACCESS, FILE_FLAG_OVERLAPPED, 0)
}

fn client(job: &Job, key: &str) -> Result {
    job.wait(key)?;
    let name = job.get("s", key)?;
    if matches!(key, "first" | "last") {
        let client = loopback(&name);
        let code = client.as_ref().err().and_then(io::Error::raw_os_error);
        check(
            key,
            client.is_ok(),
            "Ok",
            format!("{} code={code:?}", outcome(&client)),
        );
        if let Ok(pipe) = &client {
            raw::write_byte(pipe)?;
        }
        job.send(&format!("sent-{key}"))?;
        return job.wait(&format!("seen-{key}"));
    }
    let _local = success(&format!("local-{key}"), open_client(&name, ACCESS))?;
    job.send(&format!("local-{key}"))?;
    job.wait(&format!("free-{key}"))?;
    let result = loopback(&name);
    let code = result.as_ref().err().and_then(io::Error::raw_os_error);
    let (pass, expected) = match key {
        "loopback" | "grant" => (result.is_ok(), "Ok"),
        "reject" | "product" => (code == Some(5), "code 5"),
        _ => unreachable!(),
    };
    check(
        key,
        pass,
        expected,
        format!("{} code={code:?}", outcome(&result)),
    );
    drop(result);
    job.send(&format!("tried-{key}"))?;
    job.wait(&format!("seen-{key}"))?;
    if key == "product" {
        super::ownership::control(job, &name)?;
    }
    Ok(())
}

fn product(job: &Job, grant: &access::Descriptor) -> Result {
    let dir = state_dir(Some(job.leaf().as_os_str()))?;
    let (mut listener, name) = start(job, &dir)?;
    with_waiting(&mut listener, |pipe| access::authz::verify(pipe, grant))??;
    job.put("product", &name)?;
    job.send("product")?;
    job.wait("local-product")?;
    let conn = listener.accept()?;
    peer("local", &conn, job.pid("c")?);
    super::nobody(
        job,
        &mut listener,
        "free-product",
        "tried-product",
        "only-local",
    )?;
    listener.close()?;
    job.send("seen-product")?;
    super::ownership::control(job, &name)
}

pub fn network(job: &Job) -> Result {
    let mut grant = None;
    for key in ["first", "reject", "loopback", "grant", "product", "last"] {
        if job.role == "c" {
            client(job, key)?;
            continue;
        }
        if key == "product" {
            product(job, grant.as_ref().ok_or("missing grant pipe")?)?;
            continue;
        }
        let name = format!(r"\\.\pipe\{}-{key}", job.args["leaf"]);
        let mode = if key == "reject" {
            PIPE_REJECT_REMOTE_CLIENTS
        } else {
            0
        };
        let sddl = match key {
            "loopback" => private(job),
            "grant" => format!("D:P(A;;FA;;;{})S:(ML;;NWNRNX;;;ME)", job.me.sid),
            _ => raw::PUBLIC.to_owned(),
        };
        let pipe = raw_server(
            &name,
            raw::FLAGS | FILE_FLAG_FIRST_PIPE_INSTANCE,
            mode,
            &sddl,
        )?;
        if key == "grant" {
            grant = Some(access::pipe_descriptor(&pipe)?);
        }
        job.put(key, &name)?;
        if matches!(key, "first" | "last") {
            match observe(job, &pipe, key, true) {
                Ok(Observation::Groups(groups)) => {
                    let network = groups.iter().any(|g| g == "S-1-5-2");
                    check(
                        key,
                        !groups.is_empty() && !network,
                        "no NETWORK",
                        format!("{groups:?}"),
                    );
                }
                Ok(Observation::Denied(code)) => {
                    check(
                        key,
                        false,
                        "no NETWORK",
                        format!("OpenThreadToken code={code}"),
                    );
                }
                Ok(Observation::User(_, _)) => unreachable!(),
                Err(error) => check(key, false, "no NETWORK", format!("{error:?} ({error})")),
            }
        } else {
            job.send(key)?;
            job.wait(&format!("local-{key}"))?;
            let _free = success(key, raw_server(&name, raw::FLAGS, mode, &sddl))?;
            job.send(&format!("free-{key}"))?;
            job.wait(&format!("tried-{key}"))?;
        }
        job.send(&format!("seen-{key}"))?;
    }
    Ok(())
}
