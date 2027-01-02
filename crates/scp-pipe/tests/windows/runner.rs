use crate::common::{Log, Result, Security, outcome, owned, signal, wait, wide};
use crate::plan::{Case, cases};
use crate::{process, report, token};
use scp_pipe::{Error, existing_state_dir, fixtures, state_dir};
use std::collections::BTreeMap;
use std::fs;
use std::os::windows::io::{AsRawHandle, OwnedHandle};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitCode, Stdio};
use std::ptr::null_mut;
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::{
    ERROR_ALREADY_EXISTS, GENERIC_READ, GENERIC_WRITE, GetLastError,
};
use windows_sys::Win32::Security::Cryptography::{
    BCRYPT_USE_SYSTEM_PREFERRED_RNG, BCryptGenRandom,
};
use windows_sys::Win32::System::Threading::CreateEventW;

struct Suite {
    launcher: PathBuf,
    root: PathBuf,
    exe: PathBuf,
    tag: String,
    a: String,
    b: String,
    admin: token::Facts,
    end: Instant,
}

impl Suite {
    fn new(launcher: PathBuf, end: Instant) -> Result<Self> {
        let launcher = std::path::absolute(launcher)?;
        process::debug_privilege()?;
        let a = process::account("scp-a")?;
        let b = process::account("scp-b")?;
        if a == b {
            return Err("identical account SIDs".into());
        }
        let admin = token::read()?;
        let mut bytes = [0; 16];
        // SAFETY: The system RNG receives the entire writable array with a null algorithm.
        let status = unsafe {
            BCryptGenRandom(
                null_mut(),
                bytes.as_mut_ptr(),
                16,
                BCRYPT_USE_SYSTEM_PREFERRED_RNG,
            )
        };
        if status != 0 {
            return Err(format!("BCryptGenRandom: {status:#x}").into());
        }
        let tag = format!("scp-pipe-{:032x}", u128::from_le_bytes(bytes));
        let root = match std::env::var_os("SCP_PIPE_TEST_DIR") {
            Some(path) => std::path::absolute(path)?,
            None => PathBuf::from(std::env::var("ProgramData")?).join(&tag),
        };
        Security::new(&format!(
            "D:P(A;OICI;FA;;;BA)(A;OICI;FA;;;SY)(A;OICI;FRFX;;;{a})(A;OICI;FRFX;;;{b})(A;OICI;FRFX;;;LS)"
        ))?.mkdir(&root)?;
        println!("Windows reports in {}", root.display());
        let bin = root.join("bin");
        fs::create_dir(&bin)?;
        let exe = bin.join("scp-pipe-helper.exe");
        let image = fs::read(env!("CARGO_BIN_EXE_scp-pipe-helper"))?;
        if let Err(error) = fs::write(&exe, image) {
            let _ = fs::remove_file(&exe);
            return Err(error.into());
        }
        Ok(Self {
            launcher,
            root,
            exe,
            tag,
            a,
            b,
            admin,
            end,
        })
    }

    fn sid(&self, account: &str) -> &str {
        match account {
            "a" | "low" => &self.a,
            "b" => &self.b,
            "service" => "S-1-5-19",
            _ => unreachable!(),
        }
    }

    fn output(&self, path: &Path, account: &str) -> Result {
        let sid = self.sid(account);
        let label = if account == "low" {
            "S:(ML;OICI;NW;;;LW)"
        } else {
            ""
        };
        Security::new(&format!(
            "D:P(A;OICI;FA;;;BA)(A;OICI;FA;;;SY)(A;OICI;FRFX;;;{})(A;OICI;FRFX;;;{})\
             (A;OICI;FRFX;;;LS)(A;OICI;0x1301bf;;;{sid}){label}",
            self.a, self.b
        ))?
        .mkdir(path)?;
        Ok(())
    }

    fn events(&self, case: &Case, prefix: &str) -> Result<BTreeMap<String, OwnedHandle>> {
        let sa = Security::new(&format!(
            "D:P(A;;GA;;;BA)(A;;GA;;;SY)(A;;0x100002;;;{})(A;;0x100002;;;{})\
             (A;;0x100002;;;LS)S:(ML;;NW;;;LW)",
            self.a, self.b
        ))?;
        let mut events = BTreeMap::new();
        for name in case.events() {
            let path = wide(format!("{prefix}-{name}"));
            // SAFETY: The live attributes and terminated name create a new manual-reset event.
            let event = unsafe {
                let event = owned(CreateEventW(&sa.0, 1, 0, path.as_ptr()))?;
                if GetLastError() == ERROR_ALREADY_EXISTS {
                    return Err(format!("event already exists: {name}").into());
                }
                event
            };
            events.insert(name, event);
        }
        Ok(events)
    }
}

struct Launch {
    child: Child,
    until: Instant,
    helper: Option<OwnedHandle>,
    role: &'static str,
}

struct Round<'a> {
    suite: &'a Suite,
    case: &'a Case,
    path: PathBuf,
    prefix: String,
    events: BTreeMap<String, OwnedHandle>,
    launches: Vec<Launch>,
}

impl Round<'_> {
    fn wait(&self, name: &str) -> Result {
        let mut handles = vec![self.events[name].as_raw_handle()];
        let mut until = self.suite.end;
        for launch in &self.launches {
            handles.push(launch.child.as_raw_handle());
            until = until.min(launch.until);
        }
        let index = wait(&handles, until).map_err(|e| format!("waiting for {name}: {e}"))?;
        if index != 0 {
            return Err(format!("{} exited before {name}", self.launches[index - 1].role).into());
        }
        Ok(())
    }

    fn prepare(&self, role: &str, account: &str, child: bool) -> Result {
        let suite = self.suite;
        let output = self.path.join(role);
        suite.output(&output, account)?;
        let job = self.path.join(format!("{role}.job"));
        let seconds = self.case.seconds.clamp(1, 150);
        let id = self.case.id;
        fs::write(
            &job,
            format!(
                "role={role}\nchild={child}\ncase={id}\nrun={}\nseconds={seconds}\nevents={}\nleaf={}-{id}\na={}\nb={}\nadmin={}\ncreated={}\n",
                suite.tag.strip_prefix("scp-pipe-").ok_or("invalid tag")?,
                self.prefix,
                suite.tag,
                suite.a,
                suite.b,
                std::process::id(),
                suite.admin.created
            ),
        )?;
        Ok(())
    }

    fn service(&self) -> Command {
        let mut command = Command::new("powershell.exe");
        command
            .args([
                "-NoProfile",
                "-NonInteractive",
                "-Command",
                include_str!("service.ps1"),
            ])
            .env_remove("PSModulePath")
            .env("SCP_PIPE_TASK", &self.suite.tag)
            .env("SCP_PIPE_IMAGE", &self.suite.exe)
            .env("SCP_PIPE_JOB", self.path.join("s.job"))
            .env("SCP_PIPE_REMOVE", "no");
        command
    }

    fn launch(&mut self, role: &'static str, account: &str) -> Result {
        let suite = self.suite;
        if Instant::now() >= suite.end {
            return Err("suite timeout".into());
        }
        let id = self.case.id;
        let seconds = self.case.seconds;
        let output = self.path.join(role);
        self.prepare(role, account, false)?;
        let until = (Instant::now() + Duration::from_secs(seconds + 15)).min(suite.end);
        let mut command = if account == "service" {
            self.service()
        } else {
            let mut command = Command::new("pwsh");
            command
                .args(["-NoProfile", "-NonInteractive", "-File"])
                .arg(&suite.launcher)
                .args(["run", account])
                .arg(&suite.exe)
                .arg(self.path.join(format!("{role}.job")));
            command
        };
        let log = fs::File::create_new(self.path.join(format!("{role}.launcher.txt")))?;
        let errors = if account == "service" {
            fs::File::create_new(self.path.join("service-errors"))?
        } else {
            log.try_clone()?
        };
        let child = command
            .current_dir(&suite.root)
            .stdin(Stdio::null())
            .stdout(log)
            .stderr(errors)
            .spawn()?;
        self.launches.push(Launch {
            child,
            until,
            helper: None,
            role,
        });
        self.wait(&format!("ready-{role}"))?;
        let identity = fs::read_to_string(output.join("identity"))?;
        let (pid, created) = report::process(&identity)?;
        let handle = process::helper(pid, created, &suite.exe)?;
        self.launches.last_mut().unwrap().helper = Some(handle);
        if id != 1 {
            report::identity(&identity, account, suite.sid(account))?;
        }
        Ok(())
    }

    fn elevated(&self) -> Result {
        let dir = self.path.join("admin");
        fs::create_dir(&dir)?;
        let mut log = Log::create(&dir.join("result"))?;
        let admin = &self.suite.admin;
        let valid = admin.id.elevated && admin.id.integrity == 0x3000;
        log.check("token", valid, "elevated 0x3000", admin.record());
        if !valid {
            return Err("runner must be elevated".into());
        }
        let local = PathBuf::from(std::env::var("LOCALAPPDATA")?);
        let leaf = local.join(format!("{}-3", self.suite.tag));
        let path = Some(leaf.as_os_str());
        let expected = "mixed elevation: run both processes in a normal, non-elevated shell";
        for (name, result) in [
            ("broker", state_dir(path)),
            ("client", existing_state_dir(path)),
        ] {
            let pass = matches!(&result, Err(Error::MixedElevation))
                && result.as_ref().is_err_and(|e| e.to_string() == expected);
            log.check(name, pass, expected, outcome(&result));
        }
        let exists = leaf.try_exists()?;
        log.check("absent", !exists, false, exists);
        self.wait("serving")?;
        let pipe = fs::read_to_string(self.path.join("s/name"))?;
        if !pipe.starts_with(r"\\.\pipe\scp-") || pipe.len() != 175 {
            return Err("bad pipe name".into());
        }
        let result = fixtures::open_client(&pipe, GENERIC_READ | GENERIC_WRITE);
        let denied = result.as_ref().is_err_and(|e| e.raw_os_error() == Some(5));
        log.check("elevated", denied, "code 5", outcome(&result));
        log.end()?;
        signal(&self.events["tested"])?;
        Ok(())
    }

    fn print_launchers(&self) {
        for &(role, account, _) in self.case.roles {
            if account == "admin" {
                continue;
            }
            let name = format!("{role}.launcher.txt");
            if let Ok(bytes) = fs::read(self.path.join(&name)) {
                eprintln!("{name}\n{}", String::from_utf8_lossy(&bytes));
            }
            if account == "service"
                && let Ok(bytes) = fs::read(self.path.join("service-errors"))
            {
                eprintln!("service-errors\n{}", String::from_utf8_lossy(&bytes));
            }
        }
    }

    fn launch_all(&mut self) -> Result {
        for (role, account, _) in self.case.children() {
            self.prepare(&role, account, true)?;
        }
        for &(role, account, _) in self.case.roles {
            if account != "admin" {
                self.launch(role, account)?;
            }
        }
        signal(&self.events["start"])?;
        Ok(())
    }

    fn execute(&self) -> Result {
        if self.case.id == 3 {
            self.elevated()?;
        }
        for launch in &self.launches {
            self.wait(&format!("done-{}", launch.role))?;
        }
        Ok(())
    }

    fn stop(&mut self) -> bool {
        let mut clean = signal(&self.events["stop"]).is_ok();
        for launch in &mut self.launches {
            let child = &mut launch.child;
            if wait(&[child.as_raw_handle()], launch.until).is_err() {
                eprintln!("{} launcher timeout", launch.role);
                clean = false;
                let _ = child.kill();
            }
            let failure = match child.try_wait() {
                Ok(Some(status)) if status.success() => None,
                Ok(Some(status)) => Some(status.to_string()),
                Ok(None) => Some("still running".into()),
                Err(error) => Some(error.to_string()),
            };
            if let Some(status) = failure {
                eprintln!("{} launcher: {status}", launch.role);
                clean = false;
            }
            if launch.helper.is_none()
                && let Ok(text) = fs::read_to_string(self.path.join(launch.role).join("identity"))
                && let Ok((pid, time)) = report::process(&text)
            {
                launch.helper = process::helper(pid, time, &self.suite.exe).ok();
            }
            if let Some(helper) = &launch.helper
                && let Err(error) = process::ensure_stopped(helper)
            {
                eprintln!("{}: {error}", launch.role);
                clean = false;
            }
        }
        for (role, _, _) in self.case.children() {
            if let Ok(text) = fs::read_to_string(self.path.join(&role).join("identity"))
                && let Ok((pid, created)) = report::process(&text)
                && let Ok(handle) = process::helper(pid, created, &self.suite.exe)
                && let Err(error) = process::ensure_stopped(&handle)
            {
                eprintln!("{role}: {error}");
                clean = false;
            }
        }
        if self.case.id == 11 && !clean {
            let cleanup = self
                .service()
                .env("SCP_PIPE_REMOVE", "yes")
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn();
            if let Ok(mut child) = cleanup {
                let until = Instant::now() + Duration::from_secs(10);
                if wait(&[child.as_raw_handle()], until).is_err() {
                    let _ = child.kill();
                }
                if !matches!(child.try_wait(), Ok(Some(status)) if status.success()) {
                    eprintln!("scheduled task cleanup failed");
                }
            } else {
                eprintln!("scheduled task cleanup failed to start");
            }
        }
        clean
    }
}

fn collect(round: &Round<'_>, mut pass: bool, checks: &mut usize) -> bool {
    let mut log = String::new();
    let case = round.case;
    let path = &round.path;
    for (role, account, names) in case.reports() {
        let output = path.join(&role);
        let text = fs::read_to_string(output.join("result"));
        let identity = fs::read_to_string(output.join("identity")).unwrap_or_default();
        if account != "admin"
            && let Err(error) = report::identity(&identity, account, round.suite.sid(account))
        {
            eprintln!("case {} {role}: {error}", case.id);
            pass = false;
        }
        log.push_str(&format!(
            "{role}\n{identity}{}\n",
            text.as_deref().unwrap_or("<missing>")
        ));
        match report::judge(text.as_deref().ok(), &names) {
            Ok(n) => *checks += n,
            Err(error) => {
                eprintln!("case {} {role}: {error}", case.id);
                pass = false;
            }
        }
    }
    if !pass {
        round.print_launchers();
    }
    if !pass
        || matches!(
            case.id,
            1 | 4 | 5 | 11 | 12 | 15 | 20 | 22 | 23 | 25 | 27 | 28
        )
    {
        print!("{log}");
    } else {
        for line in log.lines().filter(|line| line.starts_with("fact=cleanup ")) {
            println!("case {} {line}", case.id);
        }
    }
    println!("case {} {}", case.id, if pass { "ok" } else { "FAILED" });
    pass
}

fn run_case(suite: &Suite, case: &Case, checks: &mut usize) -> Result<bool> {
    let path = suite.root.join(case.id.to_string());
    fs::create_dir(&path)?;
    let prefix = format!(r"Global\{}-{}", suite.tag, case.id);
    let events = suite.events(case, &prefix)?;
    let mut round = Round {
        suite,
        case,
        path,
        prefix,
        events,
        launches: Vec::new(),
    };
    let result = round.launch_all().and_then(|_| round.execute());
    let clean = round.stop();
    if let Err(error) = &result {
        eprintln!("case {}: {error}", case.id);
    }
    Ok(collect(&round, clean && result.is_ok(), checks))
}

pub fn run(launcher: PathBuf) -> ExitCode {
    let cases = cases();
    let expected = cases.len();
    let mut passed = 0;
    let mut checks = 0;
    let end = Instant::now() + Duration::from_secs(12 * 60);
    match Suite::new(launcher, end) {
        Ok(mut suite) => {
            for case in &cases {
                if case.id == 31 {
                    suite.end = end.min(Instant::now() + Duration::from_secs(120));
                }
                if Instant::now() >= suite.end {
                    eprintln!("Windows suite deadline reached before case {}", case.id);
                    break;
                }
                match run_case(&suite, case, &mut checks) {
                    Ok(true) => passed += 1,
                    Ok(false) => {}
                    Err(error) => eprintln!("case {}: {error}", case.id),
                }
            }
            for result in [
                process::no_helpers(&suite.a, &suite.b),
                fs::remove_file(&suite.exe).map_err(Into::into),
            ] {
                if let Err(error) = result {
                    eprintln!("cleanup: {error}");
                    passed = passed.min(expected - 1);
                }
            }
        }
        Err(error) => eprintln!("Windows suite setup: {error}"),
    }
    let failed = expected - passed;
    println!(
        "scp-pipe windows cases: expected={expected} passed={passed} failed={failed} checks={checks}"
    );
    ExitCode::from(u8::from(failed != 0))
}
