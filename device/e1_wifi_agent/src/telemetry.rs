use super::{Config, Lifecycle, State, trash};
use std::{
    fs,
    path::Path,
    sync::atomic::Ordering,
    time::{Instant, SystemTime, UNIX_EPOCH},
};

pub(super) fn capacity(blocks: u64, unit: u64) -> Option<u64> {
    blocks
        .checked_mul(unit)
        .filter(|n| unit > 0 && *n <= (1 << 50))
}

// Never report the system partition if the removable medium is missing.
pub(super) fn available_bytes(root: &Path) -> Option<u64> {
    if root != Path::new("/mnt/sdcard") || !fs::symlink_metadata(root).ok()?.is_dir() {
        return None;
    }
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::fs::MetadataExt;
        let mount = fs::metadata(root).ok()?.dev();
        if mount == fs::metadata(root.parent()?).ok()?.dev() {
            return None;
        }
        let mut stats = std::mem::MaybeUninit::<libc::statvfs>::uninit();
        // SAFETY: statvfs writes the entire buffer on success.
        if unsafe { libc::statvfs(c"/mnt/sdcard".as_ptr(), stats.as_mut_ptr()) } != 0 {
            return None;
        }
        let info = unsafe { stats.assume_init() };
        if fs::metadata(root).ok()?.dev() != mount {
            return None;
        }
        capacity(info.f_bavail as u64, info.f_frsize as u64)
    }
    #[cfg(not(target_os = "linux"))]
    None
}

fn supported(config: &Config) -> bool {
    cfg!(target_os = "linux")
        && config.lifecycle == Lifecycle::Persistent
        && config.recording_root == Path::new("/mnt/sdcard")
        && config.database == Path::new("/userdata/databases/E1-DATA.db")
}

fn epoch() -> Option<u64> {
    Some(SystemTime::now().duration_since(UNIX_EPOCH).ok()?.as_secs())
}

pub(super) fn append(status: &mut String, config: &Config, state: &State) {
    if let Some(bytes) = available_bytes(&config.recording_root) {
        status.push_str(&format!("\"availableBytes\":{bytes},"));
    }
    if supported(config) {
        if let Some(now) = epoch() {
            status.push_str(&format!("\"clockUnixSeconds\":{now},"));
            if let Ok(guard) = state.correction.try_lock() {
                if let Some(previous) = guard.as_ref().filter(|c| c.valid(now)) {
                    status.push_str(&format!("\"clockUndo\":{},", previous.after));
                }
            }
        }
    }
}

pub(super) struct Correction {
    before: u64,
    after: u64,
    at: Instant,
}

impl Correction {
    fn valid(&self, now: u64) -> bool {
        let elapsed = self.at.elapsed().as_secs();
        elapsed < 1800 && (self.after + elapsed).abs_diff(now) <= 3
    }
}

const EPOCHS: std::ops::Range<u64> = 1_577_836_800..4_102_444_800;

fn apply(
    last: &mut Option<Correction>,
    undo: bool,
    observed: u64,
    requested: u64,
    now: u64,
    set: impl FnOnce(u64) -> bool,
) -> Result<u64, &'static str> {
    if observed.abs_diff(now) > 5 {
        return Err("STALE");
    }
    let target = if undo {
        let old = last
            .as_ref()
            .filter(|c| c.after == requested && c.valid(now))
            .ok_or("STALE")?;
        old.before + old.at.elapsed().as_secs()
    } else {
        if last.as_ref().is_some_and(|c| c.valid(now)) {
            return Err("BUSY");
        }
        requested
    };
    if !EPOCHS.contains(&target) || !(5..=86400).contains(&target.abs_diff(now)) {
        return Err("RANGE");
    }
    if !set(target) {
        return Err("UNAVAILABLE");
    }
    *last = (!undo).then(|| Correction {
        before: now,
        after: target,
        at: Instant::now(),
    });
    Ok(requested)
}

pub(super) fn change<'a>(
    config: &Config,
    state: &State,
    verb: &str,
    mut args: impl Iterator<Item = &'a str>,
) -> Result<u64, &'static str> {
    let mut number = || {
        args.next()
            .and_then(|s| s.parse::<u64>().ok())
            .filter(|t| EPOCHS.contains(t))
            .ok_or("INVALID")
    };
    let observed = number()?;
    let requested = number()?;
    if args.next().is_some() {
        return Err("INVALID");
    }
    if !state.running.load(Ordering::Acquire) || state.mic_running.load(Ordering::Acquire) {
        return Err("BUSY");
    }
    if !supported(config) {
        return Err("UNAVAILABLE");
    }
    if !trash::capture_idle() {
        return Err("BUSY");
    }
    // Do not block a new MIC while enumerating processes. Recheck the gate
    // and microphone only for the short final clock transaction.
    let mut last = state.correction.try_lock().map_err(|_| "BUSY")?;
    let _lease = state.recording_io.try_lock().map_err(|_| "BUSY")?;
    if !state.running.load(Ordering::Acquire) || state.mic_running.load(Ordering::Acquire) {
        return Err("BUSY");
    }
    apply(
        &mut last,
        verb == "CLOCK_UNDO",
        observed,
        requested,
        epoch().ok_or("UNAVAILABLE")?,
        set_time,
    )
}

#[cfg(all(target_os = "linux", not(test)))]
fn set_time(value: u64) -> bool {
    let Ok(tv_sec) = value.try_into() else {
        return false;
    };
    let time = libc::timespec { tv_sec, tv_nsec: 0 };
    // SAFETY: integer seconds are bounded above, and time lives through the call.
    unsafe { libc::clock_settime(libc::CLOCK_REALTIME, &time) == 0 }
}

#[cfg(any(not(target_os = "linux"), test))]
fn set_time(_: u64) -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn changes_are_bounded_fresh_reversible_and_single_use() {
        let mut last = None;
        let a = 1_780_000_000;
        for (read, target) in [(a - 6, a + 200), (a, a + 3), (a, a + 86401), (a, a - 86401)] {
            assert!(apply(&mut last, false, read, target, a, |_| panic!()).is_err());
        }
        assert!(apply(&mut last, false, a, a + 60, a, |_| false).is_err());
        assert!(last.is_none());
        assert_eq!(
            apply(&mut last, false, a, a + 60, a, |t| t == a + 60),
            Ok(a + 60)
        );
        assert!(apply(&mut last, false, a + 60, a, a + 60, |_| panic!()).is_err());
        assert!(apply(&mut last, true, a + 60, a + 59, a + 60, |_| panic!()).is_err());
        assert!(apply(&mut last, true, a + 60, a + 60, a + 60, |t| t == a).is_ok());
        assert!(apply(&mut last, true, a, a + 60, a, |_| panic!()).is_err());
    }
}
