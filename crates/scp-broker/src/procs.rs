use std::{
    collections::HashMap,
    sync::Arc,
    time::{Duration, Instant},
};

use scp_mcp::ps::start_key::{self, HOST, Observation, Platform};

use tokio::{
    io::AsyncReadExt,
    process::Command,
    sync::{Mutex, OnceCell},
    time::timeout,
};

const STARTS_TTL: Duration = Duration::from_secs(5);
const STARTS_TIMEOUT: Duration = Duration::from_secs(10);
const STARTS_MAX_BUFFER: u64 = 16 * 1024 * 1024;

type Flight = Arc<OnceCell<Option<Table>>>;

#[derive(Clone)]
struct Table {
    at: Instant,
    by_pid: HashMap<u32, String>,
}

#[derive(Default)]
struct State {
    table: Option<Table>,
    reading: Option<Flight>,
    doubted: HashMap<String, Instant>,
}

#[derive(Default)]
pub struct Procs {
    state: Mutex<State>,
    #[cfg(test)]
    spawns: std::sync::atomic::AtomicUsize,
}

impl Procs {
    pub fn new() -> Self {
        Self::default()
    }

    async fn table(&self, after: Option<Instant>) -> Option<Table> {
        let flight = {
            let mut state = self.state.lock().await;
            if let Some(table) = &state.table
                && table.at.elapsed() < STARTS_TTL
                && after.is_none_or(|after| table.at > after)
            {
                return Some(table.clone());
            }
            Arc::clone(
                state
                    .reading
                    .get_or_insert_with(|| Arc::new(OnceCell::new())),
            )
        };
        let result = flight.get_or_init(|| self.read_table()).await.clone();
        let mut state = self.state.lock().await;
        if state
            .reading
            .as_ref()
            .is_some_and(|reading| Arc::ptr_eq(reading, &flight))
        {
            if let Some(table) = &result {
                state.table = Some(table.clone());
            }
            state.reading = None;
        }
        result.or_else(|| state.table.clone())
    }

    async fn read_table(&self) -> Option<Table> {
        let at = Instant::now();
        #[cfg(test)]
        self.spawns
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let output = timeout(STARTS_TIMEOUT, async {
            let mut command = Command::new("ps");
            command
                .args(["-A", "-o", "pid=,lstart="])
                .env_clear()
                .env(
                    "PATH",
                    std::env::var_os("PATH").unwrap_or_else(|| "/usr/bin:/bin".into()),
                )
                .env("LC_ALL", "C")
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::null())
                .kill_on_drop(true);
            let mut child = command.spawn().ok()?;
            let mut output = Vec::new();
            child
                .stdout
                .take()?
                .take(STARTS_MAX_BUFFER + 1)
                .read_to_end(&mut output)
                .await
                .ok()?;
            if output.len() as u64 > STARTS_MAX_BUFFER {
                return None;
            }
            if !child.wait().await.ok()?.success() {
                return None;
            }
            Some(output)
        })
        .await
        .ok()??;
        Some(Table {
            at,
            by_pid: parse_starts(&String::from_utf8_lossy(&output)),
        })
    }

    pub async fn start_times(&self, pids: &[u32]) -> HashMap<u32, String> {
        if pids.is_empty() {
            return HashMap::new();
        }
        let Some(table) = self.table(None).await else {
            return HashMap::new();
        };
        pids.iter()
            .filter_map(|pid| table.by_pid.get(pid).map(|start| (*pid, start.clone())))
            .collect()
    }

    pub async fn alive(&self, process_key: &str) -> bool {
        self.alive_on(process_key, HOST).await
    }

    async fn alive_on(&self, process_key: &str, platform: Platform) -> bool {
        let Some((pid, expected)) = parse_key(process_key) else {
            return true;
        };
        if !pid_alive(pid) {
            return false;
        }
        let Some(expected) = expected else {
            return true;
        };
        if platform == Platform::Other
            && (start_key::valid_key(Platform::Mac, process_key)
                || start_key::valid_key(Platform::Linux, process_key))
        {
            return true;
        }
        let supplied = SUPPLIED.try_with(|starts| starts.get(&pid).cloned().flatten());
        if platform != Platform::Other && start_key::recognized(platform, process_key) {
            let canonical = start_key::valid_key(platform, process_key);
            if !canonical {
                match &supplied {
                    Ok(None) => return true,
                    Ok(Some(start)) if start == expected => return true,
                    Err(_) => {
                        let state = self.state.lock().await;
                        if state.table.as_ref().is_some_and(|table| {
                            table.at.elapsed() < STARTS_TTL
                                && table.by_pid.get(&pid).is_some_and(|s| s == expected)
                        }) {
                            return true;
                        }
                    }
                    _ => {}
                }
            }
            if let Some(o) = observe(pid) {
                return start_key::canonical(platform, process_key, None, Some(&o), false)
                    .is_some();
            }
            if canonical {
                return true;
            }
        }
        if let Ok(started) = supplied {
            return started.is_none_or(|start| start == expected);
        }
        let Some(mut table) = self.table(None).await else {
            return true;
        };
        if table
            .by_pid
            .get(&pid)
            .is_some_and(|start| start == expected)
        {
            self.state.lock().await.doubted.remove(process_key);
            return true;
        }
        let since = {
            let mut state = self.state.lock().await;
            if state.doubted.len() > 1024 {
                state.doubted.clear();
            }
            *state
                .doubted
                .entry(process_key.to_owned())
                .or_insert_with(Instant::now)
        };
        if table.at <= since {
            let Some(fresh) = self.table(Some(since)).await else {
                return true;
            };
            if fresh.at <= since {
                return true;
            }
            table = fresh;
        }
        table.by_pid.get(&pid).is_none_or(|start| start == expected)
    }
}

/// process start times by pid, as a hook client supplied them
pub type Starts = Arc<HashMap<u32, Option<String>>>;

tokio::task_local! {
    static SUPPLIED: Starts;
}

tokio::task_local! {
    static SAMPLE: std::sync::OnceLock<Option<Observation>>;
}

tokio::task_local! {
    static OBSERVER: Arc<dyn Fn(u32) -> Option<Observation> + Send + Sync>;
}

/// The broker reads kernel evidence independently of the hook's ancestry table.
pub(crate) fn observe(pid: u32) -> Option<Observation> {
    OBSERVER
        .try_with(|read| read(pid))
        .unwrap_or_else(|_| scp_mcp::ps::observe_start(pid))
        .filter(|o| o.pid == pid)
}

pub(crate) fn sample(pid: u32) -> Option<Observation> {
    SAMPLE
        .try_with(|sample| {
            sample
                .get_or_init(|| observe(pid))
                .clone()
                .filter(|o| o.pid == pid)
        })
        .unwrap_or_else(|_| observe(pid))
}

/// A changed kernel start rolls the whole tentative binding back. Retry once without new evidence.
pub(crate) async fn checked_transaction<T>(
    store: Arc<dyn crate::store::Storage>,
    retry: bool,
    work: impl std::future::Future<Output = Result<T, crate::proto::RpcError>>,
) -> Result<Option<T>, crate::proto::RpcError> {
    let sample = std::sync::OnceLock::new();
    if retry {
        let _ = sample.set(None);
    }
    let mut changed = false;
    let result = SAMPLE
        .scope(
            sample,
            crate::store::transaction(store, async {
                let result = work.await;
                changed = SAMPLE.with(|cell| {
                    cell.get()
                        .and_then(Option::as_ref)
                        .is_some_and(|o| observe(o.pid).as_ref() != Some(o))
                });
                if changed {
                    return Err(crate::proto::RpcError::internal());
                }
                result
            }),
        )
        .await;
    if changed { Ok(None) } else { result.map(Some) }
}

#[doc(hidden)]
pub async fn with_observer<F: std::future::Future>(
    read: impl Fn(u32) -> Option<Observation> + Send + Sync + 'static,
    future: F,
) -> F::Output {
    OBSERVER.scope(Arc::new(read), future).await
}

/// runs `future` with `alive` reading `starts` instead of the process table, as for a hook run's in-process connections: a pid they
/// leave out, or name without a start time, counts as started when expected
pub async fn with_starts<F: std::future::Future>(starts: Starts, future: F) -> F::Output {
    SUPPLIED.scope(starts, future).await
}

pub fn parse_starts(text: &str) -> HashMap<u32, String> {
    text.lines()
        .filter_map(|line| {
            let mut words = line.split_whitespace();
            let pid = words.next()?.parse().ok()?;
            let start = words.collect::<Vec<_>>().join("-");
            valid_start(&start).then_some((pid, start))
        })
        .collect()
}

fn valid_start(start: &str) -> bool {
    !start.is_empty()
        && start.len() <= 64
        && start
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b':' || byte == b'-')
}

fn parse_key(key: &str) -> Option<(u32, Option<&str>)> {
    let key = key.strip_prefix("pid:")?;
    let (pid, expected) = key
        .split_once(':')
        .map_or((key, None), |(pid, expected)| (pid, Some(expected)));
    if pid.is_empty()
        || !pid.bytes().all(|byte| byte.is_ascii_digit())
        || expected.is_some_and(|start| {
            start.is_empty()
                || !start
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b':' || byte == b'-')
        })
    {
        return None;
    }
    let pid = pid.parse().unwrap_or(u32::MAX);
    (pid != 0).then_some((pid, expected))
}

fn pid_alive(pid: u32) -> bool {
    let Ok(pid) = i32::try_from(pid) else {
        return false;
    };
    // Signal zero checks existence without delivering a signal.
    unsafe {
        libc::kill(pid, 0) == 0
            || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn supplied_starts_answer_without_the_process_table() {
        let procs = Procs::new();
        let pid = std::process::id();
        let key = format!("pid:{pid}:Thu-Oct-15-10:00:00-2026");
        let starts: Starts = Arc::new(HashMap::from([(
            pid,
            Some("Thu-Oct-15-10:00:00-2026".to_owned()),
        )]));
        assert!(with_starts(starts, procs.alive(&key)).await);
        let other: Starts = Arc::new(HashMap::from([(
            pid,
            Some("Fri-Oct-16-10:00:00-2026".to_owned()),
        )]));
        assert!(!with_starts(other, procs.alive(&key)).await);
        assert!(with_starts(Arc::new(HashMap::new()), procs.alive(&key)).await);
        assert_eq!(procs.spawns.load(std::sync::atomic::Ordering::Relaxed), 0);
        assert!(!procs.alive(&key).await);
    }

    #[tokio::test]
    async fn a_host_without_an_observer_uses_the_legacy_table() {
        let procs = Procs::new();
        let pid = std::process::id();
        let key = format!("pid:{pid}:Mon-Jan-1-01:00:00-2024");
        let canonical = [
            format!("pid:{pid}:u1704067200"),
            start_key::linux_key(pid, 1, 36),
        ];
        for (start, running) in [
            (Some("Mon-Jan-1-01:00:00-2024"), true),
            (Some("Mon-Jan-1-02:00:00-2024"), false),
            (None, true),
        ] {
            let starts = Arc::new(HashMap::from([(pid, start.map(str::to_owned))]));
            let check = with_starts(starts, async {
                assert_eq!(procs.alive_on(&key, Platform::Other).await, running);
                for key in &canonical {
                    assert!(procs.alive_on(key, Platform::Other).await);
                }
            });
            with_observer(|_| None, check).await;
        }
        assert_eq!(procs.spawns.load(std::sync::atomic::Ordering::Relaxed), 0);
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[tokio::test]
    async fn cached_mcp_start_survives_a_zone_change() {
        let procs = Procs::new();
        let pid = std::process::id();
        let key = format!("pid:{pid}:Mon-Jan-1-01:00:00-2024");
        let starts = Arc::new(HashMap::from([(
            pid,
            Some("Mon-Jan-1-02:00:00-2024".into()),
        )]));
        let canonical = if cfg!(target_os = "macos") {
            format!("pid:{pid}:u1704067200")
        } else {
            start_key::linux_key(pid, 1, 36)
        };
        let observed = Observation {
            pid,
            key: canonical.clone(),
            seconds: 1_704_067_200,
        };
        with_observer(
            move |_| Some(observed.clone()),
            with_starts(starts, async {
                assert!(procs.alive(&key).await);
                assert!(procs.alive(&canonical).await);
                assert!(!procs.alive(&key.replace("01:00:00", "01:00:01")).await);
                assert!(!procs.alive(&format!("{canonical}1")).await);
                assert!(!with_observer(|_| None, procs.alive(&key)).await);
                assert!(with_observer(|_| None, procs.alive(&canonical)).await);
            }),
        )
        .await;
        assert_eq!(procs.spawns.load(std::sync::atomic::Ordering::Relaxed), 0);
    }

    #[tokio::test]
    async fn batched_and_concurrent_lookups_share_one_spawn() {
        let procs = Procs::new();
        let pid = std::process::id();
        let pids = [pid, 1, u32::MAX];
        let single = [pid];
        let (first, second, third) = tokio::join!(
            procs.start_times(&pids),
            procs.start_times(&single),
            procs.start_times(&single)
        );
        assert!(first.contains_key(&pid));
        assert_eq!(first.get(&pid), second.get(&pid));
        assert_eq!(second, third);
        assert_eq!(procs.spawns.load(std::sync::atomic::Ordering::Relaxed), 1);
        procs.start_times(&pids).await;
        assert_eq!(procs.spawns.load(std::sync::atomic::Ordering::Relaxed), 1);
        procs
            .state
            .lock()
            .await
            .table
            .as_mut()
            .expect("cached table")
            .at -= STARTS_TTL;
        procs.start_times(&pids).await;
        assert_eq!(procs.spawns.load(std::sync::atomic::Ordering::Relaxed), 2);
    }

    #[tokio::test]
    async fn a_confirmed_start_mismatch_uses_the_cached_table() {
        let procs = Procs::new();
        let key = format!("pid:{}:Mon-Jan-1-00:00:00-1900", std::process::id());
        assert!(!procs.alive(&key).await);
        let spawns = procs.spawns.load(std::sync::atomic::Ordering::Relaxed);
        assert!(!procs.alive(&key).await);
        assert_eq!(
            procs.spawns.load(std::sync::atomic::Ordering::Relaxed),
            spawns
        );
    }
}
