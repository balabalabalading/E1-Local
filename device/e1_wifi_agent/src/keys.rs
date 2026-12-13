//! Explicit remote-control mode. The input grab lives only as long as the
//! authenticated, heartbeat-driven connection; closing it restores OEM keys.
use std::io::{Read, Write};
use std::sync::atomic::{AtomicBool, Ordering};

static ACTIVE: AtomicBool = AtomicBool::new(false);
struct Lease;
impl Drop for Lease {
    fn drop(&mut self) {
        ACTIVE.store(false, Ordering::Release);
    }
}

pub fn serve<T: Read + Write>(stream: &mut T, running: &AtomicBool) -> Result<(), String> {
    if ACTIVE.swap(true, Ordering::AcqRel) {
        return Err("remote keys already active".into());
    }
    let _lease = Lease;
    let mut input = Input::open()?;
    pump(stream, running, || input.next())
}

fn pump<T: Read + Write>(
    stream: &mut T,
    running: &AtomicBool,
    mut next_event: impl FnMut() -> Result<Option<(u16, i32)>, String>,
) -> Result<(), String> {
    stream
        .write_all(b"OK KEYS/1\n")
        .map_err(|_| "key connection failed")?;
    stream.flush().map_err(|_| "key connection failed")?;
    loop {
        // The caller applies a short socket timeout. Silence, EOF or malformed
        // input releases the grab instead of leaving the device keys captured.
        let mut next = [0; 5];
        stream
            .read_exact(&mut next)
            .map_err(|_| "key heartbeat ended")?;
        if &next != b"NEXT\n" || !running.load(Ordering::Acquire) {
            return Ok(());
        }
        let deadline = std::time::Instant::now() + std::time::Duration::from_millis(400);
        let event = loop {
            if let Some(event) = next_event()? {
                break Some(event);
            }
            if std::time::Instant::now() >= deadline || !running.load(Ordering::Acquire) {
                break None;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        };
        match event {
            Some((code, value)) => writeln!(stream, "KEY {code} {value}"),
            None => writeln!(stream, "IDLE"),
        }
        .map_err(|_| "key connection failed")?;
        stream.flush().map_err(|_| "key connection failed")?;
    }
}

#[cfg(target_os = "linux")]
struct Input(std::fs::File);
#[cfg(target_os = "linux")]
impl Input {
    fn open() -> Result<Self, String> {
        use std::os::{fd::AsRawFd, unix::fs::OpenOptionsExt};
        let event = (0..32)
            .find(|number| {
                std::fs::read_to_string(format!("/sys/class/input/event{number}/device/name"))
                    .is_ok_and(|name| name.trim() == "adc-keys")
            })
            .ok_or("E1 adc keys unavailable")?;
        let file = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(0x800)
            .open(format!("/dev/input/event{event}"))
            .map_err(|_| "cannot open E1 keys")?;
        unsafe extern "C" {
            fn ioctl(fd: i32, request: std::ffi::c_ulong, ...) -> i32;
        }
        // Linux EVIOCGRAB, _IOW('E', 0x90, int). Never grab touch or power keys.
        if unsafe { ioctl(file.as_raw_fd(), 0x40044590, 1i32) } != 0 {
            return Err("cannot exclusively capture E1 keys".into());
        }
        // Do not take away the factory stop button while OEM capture is open.
        let loopback = std::fs::read_to_string("/proc/asound/card7/id").unwrap_or_default();
        let processes = std::fs::read_dir("/proc").map_err(|_| "cannot inspect E1 capture")?;
        for process in processes.flatten() {
            let Ok(descriptors) = std::fs::read_dir(process.path().join("fd")) else {
                continue;
            };
            let executable = std::fs::read_link(process.path().join("exe")).unwrap_or_default();
            for descriptor in descriptors.flatten() {
                if std::fs::read_link(descriptor.path())
                    .is_ok_and(|path| capture_blocks_keys(&path, &executable, &loopback))
                {
                    return Err("stop device recording before enabling remote keys".into());
                }
            }
        }
        Ok(Self(file))
    }
    fn next(&mut self) -> Result<Option<(u16, i32)>, String> {
        let mut bytes = [0; 24]; // E1 is AArch64 Linux: timeval is 16 bytes.
        match self.0.read(&mut bytes) {
            Ok(24) => parse_event(&bytes),
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => Ok(None),
            _ => Err("E1 input stream ended".into()),
        }
    }
}

#[cfg(not(target_os = "linux"))]
struct Input;
#[cfg(not(target_os = "linux"))]
impl Input {
    fn open() -> Result<Self, String> {
        Err("E1 keys require Linux".into())
    }
    fn next(&mut self) -> Result<Option<(u16, i32)>, String> {
        Ok(None)
    }
}

// E1's always-running EQ daemon consumes the loopback, even with recording
// stopped. Exempt only the verified executable/device/card combination; all
// other capture consumers must still release their handles before remote mode.
#[cfg(any(target_os = "linux", test))]
fn capture_blocks_keys(
    path: &std::path::Path,
    executable: &std::path::Path,
    card_id: &str,
) -> bool {
    let name = path.to_string_lossy();
    if !name.starts_with("/dev/snd/pcm") || !name.ends_with('c') {
        return false;
    }
    !(path == std::path::Path::new("/dev/snd/pcmC7D1c")
        && executable == std::path::Path::new("/usr/bin/eq_drc_process")
        && card_id.trim() == "Loopback")
}

#[cfg(any(target_os = "linux", test))]
fn parse_event(bytes: &[u8; 24]) -> Result<Option<(u16, i32)>, String> {
    let kind = u16::from_le_bytes([bytes[16], bytes[17]]);
    let code = u16::from_le_bytes([bytes[18], bytes[19]]);
    let value = i32::from_le_bytes(bytes[20..24].try_into().unwrap());
    if kind == 0 && code == 3 {
        return Err("E1 input events lost".into());
    }
    if kind == 1 && (2..=6).contains(&code) && (0..=2).contains(&value) {
        Ok(Some((code, value)))
    } else {
        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    struct Duplex {
        input: std::io::Cursor<Vec<u8>>,
        output: Vec<u8>,
    }
    impl Read for Duplex {
        fn read(&mut self, b: &mut [u8]) -> std::io::Result<usize> {
            self.input.read(b)
        }
    }
    impl Write for Duplex {
        fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
            self.output.extend_from_slice(b);
            Ok(b.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    #[test]
    fn key_stream_requires_heartbeat_and_stops_on_eof_or_service_stop() {
        let mut io = Duplex {
            input: std::io::Cursor::new(b"NEXT\nNEXT\n".to_vec()),
            output: vec![],
        };
        let mut calls = 0;
        assert!(
            pump(&mut io, &AtomicBool::new(true), || {
                calls += 1;
                Ok(Some((4, if calls == 1 { 1 } else { 0 })))
            })
            .is_err()
        );
        assert_eq!(calls, 2);
        assert_eq!(io.output, b"OK KEYS/1\nKEY 4 1\nKEY 4 0\n");
        for (command, running) in [(b"STOP\n", true), (b"NEXT\n", false)] {
            let mut io = Duplex {
                input: std::io::Cursor::new(command.to_vec()),
                output: vec![],
            };
            pump(&mut io, &AtomicBool::new(running), || {
                panic!("must not read a key")
            })
            .unwrap();
            assert_eq!(io.output, b"OK KEYS/1\n");
        }
    }
    #[test]
    fn observed_key_four_and_release_decode_without_repeat_toggle() {
        let mut event = [0; 24];
        event[16] = 1;
        event[18] = 4;
        event[20] = 1;
        assert_eq!(parse_event(&event).unwrap(), Some((4, 1)));
        event[20] = 0;
        assert_eq!(parse_event(&event).unwrap(), Some((4, 0)));
        event[20] = 2;
        assert_eq!(parse_event(&event).unwrap(), Some((4, 2)));
        event[18] = 116;
        assert_eq!(parse_event(&event).unwrap(), None);
    }
    #[test]
    fn only_verified_idle_eq_loopback_is_exempt_from_capture_guard() {
        use std::path::Path;
        let eq = Path::new("/usr/bin/eq_drc_process");
        let loopback = Path::new("/dev/snd/pcmC7D1c");
        assert!(!capture_blocks_keys(loopback, eq, "Loopback\n"));
        assert!(capture_blocks_keys(
            loopback,
            Path::new("/usr/bin/recorder"),
            "Loopback"
        ));
        assert!(capture_blocks_keys(loopback, eq, ""));
        assert!(capture_blocks_keys(
            Path::new("/dev/snd/pcmC2D0c"),
            eq,
            "Loopback"
        ));
        assert!(capture_blocks_keys(
            Path::new("/dev/snd/pcmC7D0c"),
            eq,
            "Loopback"
        ));
        assert!(!capture_blocks_keys(
            Path::new("/dev/snd/pcmC7D1p"),
            eq,
            "Loopback"
        ));
    }
    #[test]
    fn lost_events_fail_closed() {
        let mut event = [0; 24];
        event[18] = 3;
        assert!(parse_event(&event).is_err());
    }
}
