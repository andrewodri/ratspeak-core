//! Who holds a profile, beside its owner lock. A Ratspeak 2 host writes an
//! [`OwnerRecord`] right after it takes the lock and removes it when it stops,
//! so a held lock with no live record is a Ratspeak 1.x app. A host that could
//! not open the profile leaves a [`FailureRecord`] saying why, which every
//! launcher reads, whoever started the host.

use std::io;
use std::path::Path;

use serde::{Deserialize, Serialize};

/// The holding host's record, in the data root beside [`crate::OWNER_LOCK_FILE`].
pub const OWNER_RECORD_FILE: &str = ".ratspeak-host.owner";
/// Why the last host could not open the profile, in the data root.
pub const FAILURE_RECORD_FILE: &str = ".ratspeak-host.failure";
/// The person turned Ratspeak Core off on this computer; only Turn on clears it.
pub const OFF_MARKER_FILE: &str = ".ratspeak-host.off";
/// The stop a full host asks of an offline one before it takes the profile.
pub const YIELD_REASON: &str = "yield";

/// What the holding host is doing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    Starting,
    /// Adopting a Ratspeak 1.x profile, once.
    Adopting,
    Serving,
    /// Serving storage alone while Ratspeak Core is off; a full host may
    /// displace it.
    Offline,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OwnerRecord {
    /// `ratspeakd`, or the app embedding the host.
    pub app: String,
    pub version: String,
    pub pid: u32,
    pub phase: Phase,
    /// While adopting: `copy`, `update` or `check`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stage: Option<String>,
    /// While adopting: the database's size.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bytes: Option<u64>,
}

/// Why a host could not open the profile.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FailureRecord {
    /// `newer_schema`, `legacy_profile`, `no_space` or `adoption_failed`.
    pub reason: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub schema: Option<i64>,
    /// `no_space`: bytes still to free.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub short_by: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

fn read_json<T: serde::de::DeserializeOwned>(path: &Path) -> Option<T> {
    serde_json::from_slice(&std::fs::read(path).ok()?).ok()
}

fn write_json(path: &Path, value: &impl Serialize) -> io::Result<()> {
    let partial = path.with_extension("partial");
    std::fs::write(
        &partial,
        serde_json::to_vec(value).map_err(io::Error::other)?,
    )?;
    std::fs::rename(partial, path)
}

fn remove(path: &Path) -> io::Result<()> {
    match std::fs::remove_file(path) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}

pub fn read_owner(data_root: &Path) -> Option<OwnerRecord> {
    read_json(&data_root.join(OWNER_RECORD_FILE))
}

/// Written only by the process that holds the owner lock.
pub fn write_owner(data_root: &Path, record: &OwnerRecord) -> io::Result<()> {
    write_json(&data_root.join(OWNER_RECORD_FILE), record)
}

pub fn remove_owner(data_root: &Path) -> io::Result<()> {
    remove(&data_root.join(OWNER_RECORD_FILE))
}

pub fn read_failure(data_root: &Path) -> Option<FailureRecord> {
    read_json(&data_root.join(FAILURE_RECORD_FILE))
}

/// Written only by the process that holds the owner lock.
pub fn write_failure(data_root: &Path, record: &FailureRecord) -> io::Result<()> {
    write_json(&data_root.join(FAILURE_RECORD_FILE), record)
}

pub fn remove_failure(data_root: &Path) -> io::Result<()> {
    remove(&data_root.join(FAILURE_RECORD_FILE))
}

/// Whether a host stopped for `reason` leaves Ratspeak Core off: Turn off and
/// Ratspeak's Shut down.
pub fn stop_turns_off(reason: &str) -> bool {
    matches!(reason, "turn off" | "shut_down")
}

pub fn turned_off(data_root: &Path) -> bool {
    data_root.join(OFF_MARKER_FILE).exists()
}

pub fn mark_turned_off(data_root: &Path) -> io::Result<()> {
    std::fs::write(data_root.join(OFF_MARKER_FILE), b"")
}

/// Turn on's alone.
pub fn clear_turned_off(data_root: &Path) -> io::Result<()> {
    remove(&data_root.join(OFF_MARKER_FILE))
}

/// Who holds a profile's owner lock.
#[cfg(feature = "transport")]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Holder {
    Nobody,
    /// A Ratspeak 2 host, whose record names its process.
    Host(OwnerRecord),
    /// A process with no live record: Ratspeak 1.x running the network itself,
    /// or a host in the instant between its lock and its record.
    OldApp,
}

#[cfg(feature = "transport")]
pub fn holder(data_root: &Path) -> io::Result<Holder> {
    if !crate::host_running(data_root)? {
        return Ok(Holder::Nobody);
    }
    let written = std::fs::metadata(data_root.join(OWNER_RECORD_FILE))
        .and_then(|meta| meta.modified())
        .ok();
    Ok(match read_owner(data_root) {
        Some(record) if wrote_record(record.pid, written) => Holder::Host(record),
        _ => Holder::OldApp,
    })
}

/// How far a process's start and a file's time may disagree for one moment.
#[cfg(feature = "transport")]
const CLOCK_SLACK: std::time::Duration = std::time::Duration::from_secs(2);

/// Whether `pid` still names the process that wrote its record at `written`:
/// one of this user's, started no later. A host stopped mid-update (a restart,
/// a logout) leaves its record, and its pid soon names some other process.
#[cfg(feature = "transport")]
fn wrote_record(pid: u32, written: Option<std::time::SystemTime>) -> bool {
    #[cfg(unix)]
    let ours = libc::pid_t::try_from(pid)
        // SAFETY: signal 0 only checks that the process exists and may be signalled.
        .is_ok_and(|pid| unsafe { libc::kill(pid, 0) } == 0);
    #[cfg(not(unix))]
    let ours = process_alive(pid);
    ours && match (process_started(pid), written) {
        (Some(started), Some(written)) => started <= written + CLOCK_SLACK,
        _ => true,
    }
}

/// When a process started, where the system says.
#[cfg(all(feature = "transport", target_os = "macos"))]
pub fn process_started(pid: u32) -> Option<std::time::SystemTime> {
    let pid = libc::c_int::try_from(pid).ok()?;
    let mut info: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
    let size = libc::c_int::try_from(std::mem::size_of::<libc::proc_bsdinfo>()).ok()?;
    // SAFETY: `info` is a zeroed out-parameter of `size` bytes.
    let read =
        unsafe { libc::proc_pidinfo(pid, libc::PROC_PIDTBSDINFO, 0, (&raw mut info).cast(), size) };
    (read == size).then(|| {
        std::time::UNIX_EPOCH
            + std::time::Duration::new(info.pbi_start_tvsec, 0)
            + std::time::Duration::from_micros(info.pbi_start_tvusec)
    })
}

#[cfg(all(feature = "transport", any(target_os = "linux", target_os = "android")))]
pub fn process_started(pid: u32) -> Option<std::time::SystemTime> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    // Field 22, counted past the parenthesised name, which may hold spaces.
    let ticks: u64 = stat
        .rsplit_once(')')?
        .1
        .split_whitespace()
        .nth(19)?
        .parse()
        .ok()?;
    let boot: u64 = std::fs::read_to_string("/proc/stat")
        .ok()?
        .lines()
        .find_map(|line| line.strip_prefix("btime "))?
        .trim()
        .parse()
        .ok()?;
    // SAFETY: sysconf only reads a system constant.
    let hz = u64::try_from(unsafe { libc::sysconf(libc::_SC_CLK_TCK) }).ok()?;
    (hz > 0).then(|| {
        std::time::UNIX_EPOCH
            + std::time::Duration::from_secs(boot)
            + std::time::Duration::from_millis(ticks.saturating_mul(1000) / hz)
    })
}

#[cfg(all(feature = "transport", windows))]
pub fn process_started(pid: u32) -> Option<std::time::SystemTime> {
    use windows_sys::Win32::Foundation::{CloseHandle, FILETIME};
    use windows_sys::Win32::System::Threading::{
        GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
    };
    // 100 ns ticks from 1601 to 1970.
    const UNIX_EPOCH_TICKS: u64 = 116_444_736_000_000_000;
    let zero = FILETIME {
        dwLowDateTime: 0,
        dwHighDateTime: 0,
    };
    let mut times = [zero; 4];
    // SAFETY: a handle opened here is closed here; the out-parameters are ours.
    let ok = unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if handle.is_null() {
            return None;
        }
        let [created, exited, kernel, user] = &mut times;
        let ok = GetProcessTimes(handle, created, exited, kernel, user) != 0;
        CloseHandle(handle);
        ok
    };
    let created = (u64::from(times[0].dwHighDateTime) << 32) | u64::from(times[0].dwLowDateTime);
    let since_epoch = created.checked_sub(UNIX_EPOCH_TICKS).filter(|_| ok)?;
    Some(std::time::UNIX_EPOCH + std::time::Duration::from_nanos(since_epoch.saturating_mul(100)))
}

#[cfg(all(
    feature = "transport",
    not(any(
        target_os = "macos",
        target_os = "linux",
        target_os = "android",
        windows
    ))
))]
pub fn process_started(_pid: u32) -> Option<std::time::SystemTime> {
    None
}

/// Whether a process with this id runs now.
#[cfg(feature = "transport")]
pub fn process_alive(pid: u32) -> bool {
    #[cfg(unix)]
    {
        let Ok(pid) = libc::pid_t::try_from(pid) else {
            return false;
        };
        // SAFETY: signal 0 only checks that the process exists.
        let alive = unsafe { libc::kill(pid, 0) } == 0;
        alive || io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
    }
    #[cfg(windows)]
    {
        use windows_sys::Win32::Foundation::{CloseHandle, STILL_ACTIVE};
        use windows_sys::Win32::System::Threading::{
            GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
        };
        // SAFETY: a handle opened here is closed here.
        unsafe {
            let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
            if handle.is_null() {
                return false;
            }
            let mut code = 0u32;
            let ok = GetExitCodeProcess(handle, &mut code) != 0;
            CloseHandle(handle);
            ok && code == STILL_ACTIVE as u32
        }
    }
}

#[cfg(all(test, feature = "transport"))]
mod tests {
    use super::*;

    fn record(pid: u32) -> OwnerRecord {
        OwnerRecord {
            app: "ratspeakd".into(),
            version: "1.0.0".into(),
            pid,
            phase: Phase::Serving,
            stage: None,
            bytes: None,
        }
    }

    #[test]
    fn a_held_lock_without_a_live_record_is_an_old_app() {
        let root = tempfile::tempdir().unwrap();
        assert_eq!(holder(root.path()).unwrap(), Holder::Nobody);
        let lock = std::fs::File::create(root.path().join(crate::OWNER_LOCK_FILE)).unwrap();
        lock.try_lock().unwrap();
        assert_eq!(holder(root.path()).unwrap(), Holder::OldApp);

        let live = record(std::process::id());
        write_owner(root.path(), &live).unwrap();
        assert_eq!(holder(root.path()).unwrap(), Holder::Host(live.clone()));

        // A record from before its pid's process started is a stopped host's,
        // its pid since taken by another process.
        assert!(process_started(std::process::id()).is_some());
        let stale = std::time::SystemTime::now() - std::time::Duration::from_secs(24 * 60 * 60);
        std::fs::File::options()
            .write(true)
            .open(root.path().join(OWNER_RECORD_FILE))
            .unwrap()
            .set_modified(stale)
            .unwrap();
        assert_eq!(holder(root.path()).unwrap(), Holder::OldApp);
        write_owner(root.path(), &live).unwrap();
        assert_eq!(holder(root.path()).unwrap(), Holder::Host(live));

        // A record a crashed host left names a process that is gone.
        let mut gone = std::process::Command::new(if cfg!(windows) { "cmd" } else { "true" })
            .args(if cfg!(windows) {
                &["/C", "exit"][..]
            } else {
                &[][..]
            })
            .spawn()
            .unwrap();
        let dead = gone.id();
        gone.wait().unwrap();
        write_owner(root.path(), &record(dead)).unwrap();
        assert_eq!(holder(root.path()).unwrap(), Holder::OldApp);

        drop(lock);
        assert_eq!(
            holder(root.path()).unwrap(),
            Holder::Nobody,
            "a stale record is no holder"
        );
    }

    #[test]
    fn records_round_trip_and_go() {
        let root = tempfile::tempdir().unwrap();
        let failure = FailureRecord {
            reason: "no_space".into(),
            schema: Some(54),
            short_by: Some(120),
            detail: None,
        };
        write_failure(root.path(), &failure).unwrap();
        assert_eq!(read_failure(root.path()), Some(failure));
        remove_failure(root.path()).unwrap();
        remove_failure(root.path()).unwrap();
        assert_eq!(read_failure(root.path()), None);
    }

    #[test]
    fn turn_off_holds_until_it_is_cleared_and_only_its_reasons_mark_it() {
        let root = tempfile::tempdir().unwrap();
        assert!(!turned_off(root.path()));
        clear_turned_off(root.path()).unwrap();
        mark_turned_off(root.path()).unwrap();
        mark_turned_off(root.path()).unwrap();
        assert!(turned_off(root.path()));
        clear_turned_off(root.path()).unwrap();
        assert!(!turned_off(root.path()));
        assert!(stop_turns_off("turn off") && stop_turns_off("shut_down"));
        for reason in [YIELD_REASON, "test", "ratspeakctl", "restart", ""] {
            assert!(!stop_turns_off(reason), "{reason}");
        }
        let offline = OwnerRecord {
            phase: Phase::Offline,
            ..record(1)
        };
        let json = serde_json::to_string(&offline).unwrap();
        assert!(json.contains("\"phase\":\"offline\""), "{json}");
        assert_eq!(serde_json::from_str::<OwnerRecord>(&json).unwrap(), offline);
    }
}
