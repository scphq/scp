//! Process starts in a local calendar and in the host's kernel coordinates.

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Platform {
    Linux,
    Mac,
    Other,
}

pub const HOST: Platform = if cfg!(target_os = "linux") {
    Platform::Linux
} else if cfg!(target_os = "macos") {
    Platform::Mac
} else {
    Platform::Other
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Observation {
    pub pid: u32,
    pub key: String,
    pub seconds: i64,
}

fn base36(mut n: u128) -> String {
    let mut digits = [b'0'; 25];
    let mut offset = digits.len();
    loop {
        offset -= 1;
        digits[offset] = b"0123456789abcdefghijklmnopqrstuvwxyz"[(n % 36) as usize];
        n /= 36;
        if n == 0 {
            return String::from_utf8_lossy(&digits[offset..]).into_owned();
        }
    }
}

pub fn linux_key(pid: u32, boot: u128, ticks: u64) -> String {
    format!("pid:{pid}:b{:0>25}-{}", base36(boot), base36(ticks.into()))
}

fn full_parts(process: &str) -> Option<(&str, &str)> {
    let (pid, start) = process.strip_prefix("pid:")?.split_once(':')?;
    (!pid.is_empty()
        && pid.bytes().all(|b| b.is_ascii_digit())
        && (1..=64).contains(&start.len())
        && start
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b":-".contains(&b)))
    .then_some((pid, start))
}

pub fn full_pid(process: &str) -> Option<u32> {
    let (pid, _) = full_parts(process)?;
    if pid.starts_with('0') || pid.len() > 10 {
        return None;
    }
    pid.parse::<i32>().ok().map(|n| n as u32)
}

pub fn valid_key(platform: Platform, key: &str) -> bool {
    let Some(pid) = full_pid(key) else {
        return false;
    };
    let start = key.splitn(3, ':').nth(2).unwrap_or_default();
    match platform {
        Platform::Linux => {
            let Some((boot, ticks)) = start.strip_prefix('b').and_then(|v| v.split_once('-'))
            else {
                return false;
            };
            boot.len() == 25
                && ticks.len() <= 13
                && u128::from_str_radix(boot, 36)
                    .ok()
                    .zip(u64::from_str_radix(ticks, 36).ok())
                    .is_some_and(|(b, t)| linux_key(pid, b, t) == key)
        }
        Platform::Mac => start
            .strip_prefix('u')
            .and_then(|s| s.parse::<u64>().ok())
            .is_some_and(|s| s <= 253_402_300_799 && start == format!("u{s}")),
        Platform::Other => false,
    }
}

fn naive_utc(process: &str) -> Option<i64> {
    let (_, start) = full_parts(process)?;
    let mut parts = start.split('-');
    let weekday = parts.next()?;
    let month = parts.next()?;
    let day = parts.next()?;
    let time = parts.next()?;
    let year = parts.next()?;
    if parts.next().is_some() || year.len() != 4 || day.starts_with('0') || day.len() > 2 {
        return None;
    }
    let year = year.parse::<i64>().ok()?;
    let day = day.parse::<i64>().ok()?;
    let month = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ]
    .iter()
    .position(|m| *m == month)?;
    let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
    let lengths = [
        31,
        28 + i64::from(leap),
        31,
        30,
        31,
        30,
        31,
        31,
        30,
        31,
        30,
        31,
    ];
    if !(1970..=9999).contains(&year) || !(1..=lengths[month]).contains(&day) {
        return None;
    }
    let leaps = |y: i64| y / 4 - y / 100 + y / 400;
    let days = 365 * (year - 1970) + leaps(year - 1) - leaps(1969)
        + lengths[..month].iter().sum::<i64>()
        + day
        - 1;
    if ["Thu", "Fri", "Sat", "Sun", "Mon", "Tue", "Wed"][days as usize % 7] != weekday {
        return None;
    }
    let mut clock = time.split(':');
    let mut component = || clock.next().filter(|s| s.len() == 2)?.parse::<i64>().ok();
    let (h, m, s) = (component()?, component()?, component()?);
    if clock.next().is_some() || h > 23 || m > 59 || s > 59 {
        return None;
    }
    Some(days * 86400 + h * 3600 + m * 60 + s)
}

pub fn recognized(platform: Platform, process: &str) -> bool {
    full_pid(process).is_some() && (valid_key(platform, process) || naive_utc(process).is_some())
}

#[derive(PartialEq, Eq)]
pub enum Grade {
    Exact,
    Near,
}

pub fn legacy_offset_grade(process: &str, seconds: i64) -> Option<Grade> {
    let delta = naive_utc(process)?.checked_sub(seconds)?;
    if !(-43201..=50401).contains(&delta) {
        return None;
    }
    let k = (delta + delta.signum() * 450) / 900;
    match (delta - 900 * k).abs() {
        0 => Some(Grade::Exact),
        1 => Some(Grade::Near),
        _ => None,
    }
}

pub fn canonical<'a>(
    platform: Platform,
    process: &str,
    hint: Option<&str>,
    observed: Option<&'a Observation>,
    near_ok: bool,
) -> Option<&'a str> {
    let o = observed?;
    if full_pid(process)? != o.pid
        || full_pid(&o.key)? != o.pid
        || o.seconds < 0
        || (platform == Platform::Mac && o.key != format!("pid:{}:u{}", o.pid, o.seconds))
        || !valid_key(platform, &o.key)
        || hint.is_some_and(|h| h != o.key)
    {
        return None;
    }
    (process == o.key
        || legacy_offset_grade(process, o.seconds).is_some_and(|g| g == Grade::Exact || near_ok))
    .then_some(o.key.as_str())
}

pub fn carried<'a>(platform: Platform, process: &'a str, hint: Option<&'a str>) -> Option<&'a str> {
    if !recognized(platform, process) {
        return None;
    }
    if valid_key(platform, process) {
        return hint.is_none_or(|h| h == process).then_some(process);
    }
    hint.filter(|h| full_pid(h) == full_pid(process) && valid_key(platform, h))
}

pub fn same_instance(
    platform: Platform,
    p: &str,
    p_hint: Option<&str>,
    q: &str,
    q_hint: Option<&str>,
    observed: Option<&Observation>,
    near_ok: bool,
) -> bool {
    if p == q {
        return full_pid(p).is_some();
    }
    carried(platform, p, p_hint)
        .zip(carried(platform, q, q_hint))
        .is_some_and(|(a, b)| a == b)
        || canonical(platform, p, p_hint, observed, near_ok)
            .zip(canonical(platform, q, q_hint, observed, near_ok))
            .is_some_and(|(a, b)| a == b)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shared_vectors() {
        let vectors = r#"1704067200|pid:42:u1704067200|pid:42:Mon-Jan-1-00:00:00-2024|-|pid:42:Mon-Jan-1-00:00:00-2024|-|111
1704067200|pid:42:u1704067200|pid:42:Sun-Dec-31-12:00:00-2023|-|pid:42:Mon-Jan-1-14:00:00-2024|-|111
1704067200|pid:42:u1704067200|pid:42:Mon-Jan-1-05:30:00-2024|-|pid:42:Sun-Dec-31-20:30:00-2023|-|111
1704067200|pid:42:u1704067200|pid:42:Mon-Jan-1-05:45:00-2024|-|pid:42:Mon-Jan-1-12:45:00-2024|-|111
1709164800|pid:42:u1709164800|pid:42:Thu-Feb-29-00:00:00-2024|-|pid:42:u1709164800|-|111
1710053999|pid:42:u1710053999|pid:42:Sun-Mar-10-01:59:59-2024|-|pid:42:u1710053999|-|111
1710054000|pid:42:u1710054000|pid:42:Sun-Mar-10-03:00:00-2024|-|pid:42:u1710054000|-|111
1730611800|pid:42:u1730611800|pid:42:Sun-Nov-3-01:30:00-2024|-|pid:42:u1730611800|-|111
1730615400|pid:42:u1730615400|pid:42:Sun-Nov-3-01:30:00-2024|-|pid:42:u1730615400|-|111
1704067200|pid:42:u1704067200|pid:42:Sun-Dec-31-11:45:00-2023|-|pid:42:Mon-Jan-1-00:00:00-2024|-|010
1704067200|pid:42:u1704067200|pid:42:Mon-Jan-1-14:15:00-2024|-|pid:42:Mon-Jan-1-00:00:00-2024|-|010
1704067200|pid:42:u1704067200|pid:42:Mon-Jan-1-00:14:00-2024|-|pid:42:Mon-Jan-1-00:00:00-2024|-|010
1704067200|pid:42:u1704067200|pid:42:Mon-Jan-1-00:00:01-2024|-|pid:42:Mon-Jan-1-00:00:00-2024|-|010
1704067200|pid:42:u1704067200|pid:42:Sun-Dec-31-23:59:59-2023|-|pid:42:Mon-Jan-1-00:00:00-2024|-|010
1704067200|pid:42:u1704067200|pid:42:Tue-Jan-1-00:00:00-2024|-|pid:42:Mon-Jan-1-00:00:00-2024|-|010
1704067200|pid:42:u1704067200|pid:42:Mon-Jan-01-00:00:00-2024|-|pid:42:Mon-Jan-1-00:00:00-2024|-|010
1704067200|pid:42:u1704067200|pid:42:mon-Jan-1-00:00:00-2024|-|pid:42:Mon-Jan-1-00:00:00-2024|-|010
1704067200|pid:42:u1704067200|pid:42:Mon-Jax-1-00:00:00-2024|-|pid:42:Mon-Jan-1-00:00:00-2024|-|010
1704067200|pid:42:u1704067200|pid:42:Mon-Jan-0-00:00:00-2024|-|pid:42:Mon-Jan-1-00:00:00-2024|-|010
1704067200|pid:42:u1704067200|pid:42:Mon-Jan-1-24:00:00-2024|-|pid:42:Mon-Jan-1-00:00:00-2024|-|010
1704067200|pid:42:u1704067200|pid:42:Mon-Jan-1-00:60:00-2024|-|pid:42:Mon-Jan-1-00:00:00-2024|-|010
1704067200|pid:42:u1704067200|pid:42:Mon-Jan-1-00:00:60-2024|-|pid:42:Mon-Jan-1-00:00:00-2024|-|010
1704067200|pid:42:u1704067200|pid:42:Mon-Jan-1-00:00-2024|-|pid:42:Mon-Jan-1-00:00:00-2024|-|010
1704067200|pid:42:u1704067200|pid:42:Mon-Jan-1-00:00:00-2024\n|-|pid:42:Mon-Jan-1-00:00:00-2024|-|010
1704067200|pid:42:u1704067200|pid:42:opaque|-|pid:42:Mon-Jan-1-00:00:00-2024|-|010
1704067200|pid:42:u1704067200|pid:42:u01704067200|-|pid:42:Mon-Jan-1-00:00:00-2024|-|010
1704067200|pid:42:u1704067200|pid:42:u253402300800|-|pid:42:Mon-Jan-1-00:00:00-2024|-|010
1704067200|pid:42:u1704067200|pid:42:u1704067201|-|pid:42:Mon-Jan-1-00:00:00-2024|-|010
1677628800|pid:42:u1677628800|pid:42:Wed-Feb-29-00:00:00-2023|-|pid:42:u1677628800|-|010
4107542400|pid:42:u4107542400|pid:42:Mon-Feb-29-00:00:00-2100|-|pid:42:u4107542400|-|010
1704067200|pid:42:u1704067200|pid:42|-|pid:42:Mon-Jan-1-00:00:00-2024|-|010
1704067200|pid:42:u1704067200|pid:042:Mon-Jan-1-00:00:00-2024|-|pid:42:Mon-Jan-1-00:00:00-2024|-|010
1704067200|pid:42:u1704067200|pid:2147483648:Mon-Jan-1-00:00:00-2024|-|pid:42:Mon-Jan-1-00:00:00-2024|-|010
1704067200|pid:42:u1704067200|pid:43:Mon-Jan-1-00:00:00-2024|-|pid:42:Mon-Jan-1-00:00:00-2024|-|010
1704067200|pid:42:u1704067200|pid:42:Mon-Jan-1-00:00:00-2024|pid:42:u1704067200|pid:42:Mon-Jan-1-14:00:00-2024|pid:42:u1704067201|100
1704067200|pid:42:u1704067200|pid:42:Mon-Jan-1-00:00:00-2024|pid:42:u1704067200|pid:42:Mon-Jan-1-00:00:00-2024|pid:42:u1704067201|101
1704067200|pid:42:u1704067200|pid:42:Mon-Jan-1-00:00:00-2024|pid:43:u1704067200|pid:42:Mon-Jan-1-14:00:00-2024|-|010
-|-|pid:42:Mon-Jan-1-00:00:00-2024|pid:42:u1704067200|pid:42:Mon-Jan-1-14:00:00-2024|pid:42:u1704067200|001
-|-|pid:42:Mon-Jan-1-00:00:00-2024|pid:42:u1704067200|pid:42:Mon-Jan-1-14:00:00-2024|-|000
-|-|pid:42:Sun-Dec-31-12:00:00-2023|-|pid:42:Sun-Dec-31-12:00:00-2023|-|001
1704067200|pid:42:u1704067200|pid:42:opaque|-|pid:42:opaque|-|001
1704067200|pid:42:u1704067200|pid:42:opaque|pid:42:u1704067200|pid:42:Mon-Jan-1-14:00:00-2024|pid:42:u1704067200|010
1704067200|pid:42:b0000000000000000000000001-10|pid:42:b0000000000000000000000001-10|-|pid:42:Mon-Jan-1-14:00:00-2024|pid:42:b0000000000000000000000001-10|111
1704067200|pid:42:b0000000000000000000000001-10|pid:42:Mon-Jan-1-00:00:00-2024|pid:42:b0000000000000000000000002-10|pid:42:Mon-Jan-1-14:00:00-2024|-|010
1704067201|pid:42:b0000000000000000000000001-10|pid:42:Mon-Jan-1-00:00:00-2024|pid:42:b0000000000000000000000001-10|pid:42:Mon-Jan-1-14:00:00-2024|pid:42:b0000000000000000000000001-10|001
1704067201|pid:42:b0000000000000000000000001-10|pid:42:Mon-Jan-1-00:00:00-2024|-|pid:42:Mon-Jan-1-14:00:00-2024|-|000
1704067200|pid:42:b0000000000000000000000001-10|pid:42:b0000000000000000000000001-100|-|pid:42:Mon-Jan-1-00:00:00-2024|-|010
1704067200|pid:42:b0000000000000000000000001-10|pid:42:b0000000000000000000000001-010|-|pid:42:Mon-Jan-1-00:00:00-2024|-|010
1704067200|pid:42:b0000000000000000000000001-10|pid:42:b000000000000000000000001-10|-|pid:42:Mon-Jan-1-00:00:00-2024|-|010
1704067200|pid:42:b0000000000000000000000001-10|pid:42:b0000000000000000000000001-3w5e11264sgsg|-|pid:42:Mon-Jan-1-00:00:00-2024|-|010
1704067200|pid:42:b0000000000000000000000001-10|pid:42:bf5lxx1zz5pnorynqglhzmsp34-0|-|pid:42:Mon-Jan-1-00:00:00-2024|-|010
fmt|00000000000000000000000000000001|36|pid:42:b0000000000000000000000001-10
fmt|00000000000000000000000000000000|0|pid:42:b0000000000000000000000000-0
fmt|000102030405060708090a0b0c0d0e0f|1|pid:42:b000avh9he7dy896m08s18udxr-1
fmt|ffffffffffffffffffffffffffffffff|18446744073709551615|pid:42:bf5lxx1zz5pnorynqglhzmsp33-3w5e11264sgsf
near|1704067200|pid:42:u1704067200|pid:42:Mon-Jan-1-00:00:01-2024|-|pid:42:Mon-Jan-1-00:00:00-2024|-|111
near|1704067200|pid:42:u1704067200|pid:42:Sun-Dec-31-23:59:59-2023|-|pid:42:Mon-Jan-1-14:00:00-2024|-|111
near|1704067200|pid:42:u1704067200|pid:42:Mon-Jan-1-14:00:01-2024|-|pid:42:Mon-Jan-1-00:00:00-2024|-|111
near|1704067200|pid:42:u1704067200|pid:42:Sun-Dec-31-11:59:59-2023|-|pid:42:Mon-Jan-1-00:00:00-2024|-|111
near|1704067200|pid:42:u1704067200|pid:42:Mon-Jan-1-00:14:59-2024|-|pid:42:Mon-Jan-1-00:00:00-2024|-|111
near|1704067200|pid:42:u1704067200|pid:42:Mon-Jan-1-00:00:02-2024|-|pid:42:Mon-Jan-1-00:00:00-2024|-|010
near|1704067200|pid:42:u1704067200|pid:42:Mon-Jan-1-14:00:02-2024|-|pid:42:Mon-Jan-1-00:00:00-2024|-|010
near|1704067200|pid:42:u1704067200|pid:42:Sun-Dec-31-11:44:59-2023|-|pid:42:Mon-Jan-1-00:00:00-2024|-|010
near|1704067200|pid:42:u1704067200|pid:42:Mon-Jan-1-00:00:00-2024|pid:42:u1704067201|pid:42:Mon-Jan-1-00:00:01-2024|-|010
near|1704067200|pid:42:u1704067200|pid:42:Tue-Jan-1-00:00:01-2024|-|pid:42:Mon-Jan-1-00:00:00-2024|-|010
"#;
        for line in vectors.lines() {
            let decoded = line.replace("\\n", "\n");
            let near = decoded.starts_with("near|");
            let columns: Vec<_> = decoded
                .strip_prefix("near|")
                .unwrap_or(&decoded)
                .split('|')
                .collect();
            if let &["fmt", boot, ticks, expected] = columns.as_slice() {
                assert_eq!(
                    linux_key(
                        42,
                        u128::from_str_radix(boot, 16).unwrap(),
                        ticks.parse().unwrap()
                    ),
                    expected
                );
                continue;
            }
            let &[seconds, key, p, ph, q, qh, bits] = columns.as_slice() else {
                panic!("{line}");
            };
            let platform = if key.starts_with("pid:42:b") {
                Platform::Linux
            } else {
                Platform::Mac
            };
            let o = (key != "-").then(|| Observation {
                pid: 42,
                key: key.into(),
                seconds: seconds.parse().unwrap(),
            });
            let (ph, qh) = ((ph != "-").then_some(ph), (qh != "-").then_some(qh));
            let expected = |i: usize| bits.as_bytes()[i] == b'1';
            for (i, start, hint) in [(0, p, ph), (1, q, qh)] {
                assert_eq!(
                    canonical(platform, start, hint, o.as_ref(), near),
                    expected(i).then_some(key),
                    "{line}"
                );
            }
            for (a, ah, b, bh) in [(p, ph, q, qh), (q, qh, p, ph)] {
                assert_eq!(
                    same_instance(platform, a, ah, b, bh, o.as_ref(), near),
                    expected(2),
                    "{line}"
                );
            }
        }
    }

    #[test]
    fn strict_hint_bounds() {
        for key in [
            "pid:0:u0",
            "pid:01:u0",
            "pid:2147483648:u0",
            "pid:1:u01",
            "pid:1:u253402300800",
            "pid:1:u0\n",
        ] {
            assert!(!valid_key(Platform::Mac, key));
        }
        assert!(valid_key(Platform::Mac, "pid:2147483647:u253402300799"));
        assert!(!valid_key(Platform::Linux, "pid:1:u1"));
        assert!(!valid_key(
            Platform::Linux,
            "pid:1:b000000000000000000000000A-1"
        ));
        assert!(!same_instance(
            HOST, "pid:1", None, "pid:1", None, None, false
        ));
    }
}
