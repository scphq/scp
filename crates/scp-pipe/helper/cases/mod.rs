pub mod cleanup;
mod descriptors;
mod folders;
mod integrity;
mod lifecycle;
mod oplock;
mod ownership;
mod records;
mod reliability;
mod remote;
mod restart;
mod starters;

use crate::common::{Result, Security, outcome, owned};
use crate::frame::{Job, check, fact, success};
use crate::{access, raw, token};
use scp_pipe::fixtures::{self, open_client, raw_server};
use scp_pipe::{
    Acquired, Conn, Error, Listener, PrivateDir, RunLock, dial, existing_state_dir, pipe_name,
    state_dir,
};
use std::io;
use std::os::windows::io::{AsRawHandle, OwnedHandle};
use std::path::Path;
use std::thread;
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::{GENERIC_READ, GENERIC_WRITE};
use windows_sys::Win32::Security::{SID_AND_ATTRIBUTES, TOKEN_QUERY, TokenElevation, TokenUser};
use windows_sys::Win32::Storage::FileSystem::SYNCHRONIZE;
use windows_sys::Win32::System::Pipes::PIPE_REJECT_REMOTE_CLIENTS;
use windows_sys::Win32::System::Threading::{OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};

pub fn run(job: &Job) -> Result {
    match job.args["case"].parse::<u8>()? {
        1 => groups(job),
        2 => baseline(job),
        3 => elevated(job),
        4 => descriptors::pipe(job),
        5 => folders::files(job),
        6 => denied(job),
        7 => descriptors::wrong(job),
        8 => descriptors::changed(job),
        9 => folders::wrong(job),
        10 => integrity::access(job),
        11 => remote::sqos(job),
        12 => remote::network(job),
        13 => ownership::preclaim(job),
        14 => ownership::owner(job),
        15 => ownership::pid(job),
        16 => lifecycle::loss(job),
        17 => lifecycle::starts(job),
        18 => starters::race(job),
        19 => starters::crashes(job),
        20 => records::stale(job),
        21 => ownership::substitute(job),
        22 => folders::default_dir(job),
        23 => folders::low(job),
        24 => folders::grant(job),
        25 => integrity::rights(job),
        27 => integrity::slot(job),
        28 => integrity::sharing(job),
        29 => oplock::run(job),
        30 => restart::run(job),
        31 => reliability::loss(job),
        32 => reliability::inheritance::run(job),
        33 => reliability::readers::run(job),
        _ => Err("unknown case".into()),
    }
}

fn groups(job: &Job) -> Result {
    let me = &job.me;
    for (sid, name, attributes) in &me.groups {
        fact(format!("{sid} {name} attributes={attributes:#x}"));
    }
    check(
        "interactive",
        me.has("S-1-5-4"),
        "S-1-5-4",
        me.has("S-1-5-4"),
    );
    check("local", !me.has("S-1-5-2"), "no S-1-5-2", me.has("S-1-5-2"));
    check("logon", me.logon == 2, 2, me.logon);
    Ok(())
}

pub fn deadline() -> Instant {
    Instant::now() + Duration::from_secs(10)
}

pub fn acquire(dir: &PrivateDir) -> Result<RunLock> {
    match RunLock::acquire(dir, deadline())? {
        Acquired::Ours(lock) => Ok(lock),
        Acquired::Held(holder) => Err(format!("held by {}", holder.pid).into()),
    }
}

pub fn start(job: &Job, dir: &PrivateDir) -> Result<(Listener, String)> {
    let lock = acquire(dir)?;
    let name = pipe_name(&job.me.id.sid, dir.bytes(), lock.run());
    let listener = Listener::bind(&lock)?;
    listener.publish()?;
    Ok((listener, name))
}

fn serve(job: &Job) -> Result<(Listener, String)> {
    let path = job.leaf();
    let dir = state_dir(Some(path.as_os_str()))?;
    let (listener, name) = start(job, &dir)?;
    job.put("name", &name)?;
    job.send("serving")?;
    Ok((listener, name))
}

fn existing(job: &Job) -> std::result::Result<PrivateDir, Error> {
    existing_state_dir(Some(job.leaf().as_os_str()))
}

fn peer(name: &str, conn: &Conn, pid: u32) {
    check(name, conn.peer_pid() == pid, pid, conn.peer_pid());
}

fn echo(conn: &Conn, size: usize) -> Result {
    let until = Some(deadline());
    let mut buffer = [0; 8192];
    let mut left = size;
    while left > 0 {
        let n = conn.read(&mut buffer, until)?;
        if n == 0 || n > left {
            return Err(format!("expected {left} more, read {n}").into());
        }
        conn.write_all(&buffer[..n], until)?;
        left -= n;
    }
    Ok(())
}

fn exchange(conn: &Conn, bytes: &[u8]) -> Result {
    let until = Some(deadline());
    thread::scope(|scope| {
        let writer = scope.spawn(|| conn.write_all(bytes, until));
        let mut got = vec![0; bytes.len()];
        let mut offset = 0;
        while offset < got.len() {
            let n = conn.read(&mut got[offset..], until)?;
            if n == 0 {
                return Err(format!("EOF at {offset}").into());
            }
            offset += n;
        }
        writer.join().unwrap()?;
        if got != bytes {
            return Err("echo mismatch".into());
        }
        Ok(())
    })
}

const LINE: &[u8] = b"hello\n";
const BULK: usize = 256 * 1024;

fn baseline(job: &Job) -> Result {
    if job.role == "s" {
        let dir = success("directory", state_dir(Some(job.leaf().as_os_str())))?;
        let lock = success("acquire", acquire(&dir))?;
        let listener = success("bind", Listener::bind(&lock))?;
        success("publish", listener.publish())?;
        job.send("serving")?;
        for round in 0..3 {
            let conn = listener.accept()?;
            match round {
                0 => {
                    peer("peer", &conn, job.pid("c")?);
                    success("line", echo(&conn, LINE.len()))?;
                    success("bulk", echo(&conn, BULK))?;
                }
                1 => {
                    let end = Instant::now() + Duration::from_secs(1);
                    let result = conn.read(&mut [0], Some(end));
                    let now = Instant::now();
                    let timed =
                        matches!(&result, Err(Error::Io(e)) if e.kind() == io::ErrorKind::TimedOut);
                    check(
                        "timeout",
                        timed && now >= end && now <= end + Duration::from_secs(2),
                        "Io(TimedOut) in 1..3s",
                        format!(
                            "{} late={:?}",
                            outcome(&result),
                            now.checked_duration_since(end)
                        ),
                    );
                    conn.close();
                }
                _ => success("resumed", echo(&conn, LINE.len()))?,
            }
        }
        listener.close()?;
    } else {
        job.wait("serving")?;
        let dir = success("existing", existing(job))?;
        let conn = success("dial", dial(&dir, deadline()))?;
        peer("peer", &conn, job.pid("s")?);
        success("line", exchange(&conn, LINE))?;
        let data: Vec<_> = (0..BULK).map(|i| (i % 251) as u8).collect();
        success("bulk", exchange(&conn, &data))?;
        conn.close();
        let silent = dial(&dir, deadline())?;
        let read = silent.read(&mut [0], Some(deadline()));
        check("closed", matches!(read, Ok(0)), "EOF", format!("{read:?}"));
        silent.close();
        success("resumed", exchange(&dial(&dir, deadline())?, LINE))?;
    }
    Ok(())
}

fn process(pid: u32) -> io::Result<OwnedHandle> {
    let access = PROCESS_QUERY_LIMITED_INFORMATION | SYNCHRONIZE;
    // SAFETY: OpenProcess returns a new non-inheritable handle or null.
    unsafe { owned(OpenProcess(access, 0, pid)) }
}

fn admin_token(pid: u32) -> Result<(String, bool)> {
    let process = process(pid).map_err(|e| format!("OpenProcess: {e}"))?;
    let token = token::open_for(process.as_raw_handle(), TOKEN_QUERY)
        .map_err(|e| format!("OpenProcessToken: {e}"))?;
    let user = token::info(&token, TokenUser)
        .map_err(|e| format!("GetTokenInformation(TokenUser): {e}"))?;
    // SAFETY: TokenUser starts with SID_AND_ATTRIBUTES and the buffer still owns the SID.
    let sid = unsafe { token::sid_text((*user.as_ptr().cast::<SID_AND_ATTRIBUTES>()).Sid) }
        .map_err(|e| format!("ConvertSidToStringSidW: {e}"))?;
    let elevation = token::info(&token, TokenElevation)
        .map_err(|e| format!("GetTokenInformation(TokenElevation): {e}"))?;
    Ok((sid, elevation[0] != 0))
}

fn admin_reason(job: &Job, pid: u32) -> (bool, String) {
    match admin_token(pid) {
        Ok((sid, elevated)) => (
            sid != job.me.sid && elevated,
            format!("sid={sid} elevated={elevated}"),
        ),
        Err(e) => (false, e.to_string()),
    }
}

fn system_reason() -> (bool, String) {
    let opened = process(4);
    (
        opened.as_ref().is_err_and(|e| e.raw_os_error() == Some(5)),
        format!("OpenProcess(4): {}", outcome(&opened)),
    )
}

fn elevated(job: &Job) -> Result {
    if job.role == "s" {
        let (listener, _) = serve(job)?;
        let pid = job.args["admin"].parse()?;
        let (valid, reason) = admin_reason(job, pid);
        let admin = fixtures::peer(pid, &job.me.id);
        check(
            "admin-peer",
            valid && matches!(admin, Err(Error::Identity)),
            "Identity: elevated process of another user",
            format!("{} {reason}", outcome(&admin)),
        );
        let (denied, reason) = system_reason();
        let system = fixtures::peer(4, &job.me.id);
        check(
            "system-peer",
            denied && matches!(system, Err(Error::PossiblyMixed)),
            "code 5, PossiblyMixed",
            format!("{reason} {}", outcome(&system)),
        );
        let client = fixtures::peer(job.pid("c")?, &job.me.id);
        check(
            "client-peer",
            matches!(client, Ok(Some(_))),
            "Ok(Some)",
            outcome(&client),
        );
        job.wait("tested")?;
        drop(listener.accept()?);
        job.send("accepted")?;
    } else {
        job.wait("tested")?;
        let name = job.get("s", "name")?;
        let _client = success("ordinary", open_client(&name, GENERIC_READ | GENERIC_WRITE))?;
        job.wait("accepted")?;
    }
    Ok(())
}

fn attempt<T>(name: &str, result: io::Result<T>, denied: bool) {
    let pass = if denied {
        result.as_ref().is_err_and(|e| e.raw_os_error() == Some(5))
    } else {
        result.is_ok()
    };
    check(
        name,
        pass,
        if denied { "code 5" } else { "Ok" },
        outcome(&result),
    );
}

fn opens(job: &Job, path: &Path, pipe: &str, denied: bool) -> Result {
    for (name, mask) in [
        ("read", GENERIC_READ),
        ("duplex", GENERIC_READ | GENERIC_WRITE),
    ] {
        let result = open_client(pipe, mask);
        if !denied && result.is_ok() {
            job.wait(&format!("{name}-open"))?;
        }
        attempt(name, result, denied);
    }
    let instance = raw_server(pipe, raw::FLAGS, PIPE_REJECT_REMOTE_CLIENTS, raw::PUBLIC);
    attempt("instance", instance, denied);
    for (name, file) in [
        ("folder", path.to_owned()),
        ("lock", path.join("broker.lock")),
        ("publication", path.join("broker.pipe")),
    ] {
        attempt(name, access::open(&file, GENERIC_READ), denied);
    }
    Ok(())
}

fn nobody(job: &Job, listener: &mut Listener, ready: &str, done: &str, key: &str) -> Result {
    let count = fixtures::with_waiting(listener, |pipe| raw::count(job, pipe, ready, done))??;
    check(
        key,
        count == (0, 0),
        "0 clients, 0 bytes",
        format!("{count:?}"),
    );
    job.wait(done)
}

fn controls(job: &Job, listener: &Listener, name: &str) -> Result {
    job.send("controls")?;
    for key in ["read", "duplex"] {
        let conn = listener.accept()?;
        peer(&format!("{key}-peer"), &conn, job.pid("c")?);
        job.send(&format!("{key}-open"))?;
    }
    job.wait("complete")?;
    ownership::control(job, name)
}

fn denied(job: &Job) -> Result {
    if job.role == "s" {
        let parent = job.leaf();
        let sddl = format!(
            "D:P(A;OICI;FA;;;{})(A;OICI;FR;;;{})",
            job.me.sid, job.args["b"]
        );
        Security::new(&sddl)?.mkdir(&parent)?;
        let path = parent.join("private");
        let dir = state_dir(Some(path.as_os_str()))?;
        let (mut listener, name) = start(job, &dir)?;
        std::fs::File::create_new(path.with_extension("inherited"))?;
        let public = Security::new(&format!("D:P(A;;FA;;;{})(A;;FR;;;WD)", job.me.sid))?;
        access::create(&path.with_extension("public"), &public)?;
        let _server = raw::server(&format!("{name}-public"), raw::PUBLIC)?;
        job.put("name", &name)?;
        job.put("path", path.display())?;
        nobody(job, &mut listener, "serving", "denied", "nobody")?;
        controls(job, &listener, &name)?;
    } else {
        let foreign = job.role == "b";
        job.wait(if foreign { "serving" } else { "controls" })?;
        let name = job.get("s", "name")?;
        let path = job.get("s", "path")?;
        let path = Path::new(&path);
        opens(job, path, &name, foreign)?;
        if foreign {
            for key in ["inherited", "public"] {
                let file = path.with_extension(key);
                attempt(
                    &format!("{key}-file"),
                    access::open(&file, GENERIC_READ),
                    false,
                );
            }
            attempt(
                "public-pipe",
                open_client(&format!("{name}-public"), GENERIC_READ),
                false,
            );
            job.send("denied")?;
        } else {
            job.send("complete")?;
            ownership::control(job, &name)?;
        }
    }
    Ok(())
}

fn busy<T>(
    key: &str,
    duration: Duration,
    call: impl FnOnce(Instant) -> std::result::Result<T, Error>,
) {
    let start = Instant::now();
    let result = call(start + duration);
    let elapsed = start.elapsed();
    let timed = elapsed >= duration && elapsed <= duration + Duration::from_secs(2);
    check(
        key,
        matches!(result, Err(Error::Busy)) && timed,
        format!("Busy at {duration:?} to +2s"),
        format!("{} elapsed={elapsed:?}", outcome(&result)),
    );
}

fn private(job: &Job) -> String {
    format!("D:P(D;;FA;;;NU)(A;;FA;;;{})S:(ML;;NWNRNX;;;ME)", job.me.sid)
}
