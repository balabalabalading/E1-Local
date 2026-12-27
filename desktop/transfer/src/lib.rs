//! Verified, resumable local recording imports for E1 desktop applications.
//!
//! No credential storage, discovery, microphone commands or persistent imported
//! flags live here. The caller supplies an authenticated client and current
//! destination. Only STAT and version-bound GET_RANGE requests may be retried.
use e1_desktop_core::{Client, Recording, RecordingStat};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

pub type Result<T> = std::result::Result<T, Error>;

/// A saved destination on a detached disk must not materialize on the boot
/// drive. A stale folder under /Volumes is not evidence of a mounted volume.
pub fn volume_missing(directory: &Path) -> bool {
    #[cfg(target_os = "macos")]
    {
        use std::os::unix::fs::MetadataExt;
        if directory.starts_with("/Volumes") {
            let (Ok(root), Ok(dest)) = (fs::metadata("/Volumes"), fs::metadata(directory)) else {
                return true;
            };
            return !dest.is_dir() || dest.dev() == root.dev();
        }
    }
    #[cfg(not(target_os = "macos"))]
    let _ = directory;
    false
}

const OWNER: &str = "e1-recording-partial-v1";

/// A directory resolved by GetFinalPathNameByHandleW(VOLUME_NAME_GUID).
/// The desktop host holds the directory handles throughout this operation.
#[cfg(any(windows, test))]
pub fn is_volume_path(path: &Path) -> bool {
    let Some((id, rest)) = path
        .to_str()
        .and_then(|s| s.strip_prefix(r"\\?\Volume{"))
        .and_then(|s| s.split_once(r"}\"))
    else {
        return false;
    };
    id.len() == 36
        && id.bytes().enumerate().all(|(index, byte)| match index {
            8 | 13 | 18 | 23 => byte == b'-',
            _ => byte.is_ascii_hexdigit(),
        })
        && !rest.contains([':', '/', '\0'])
        && (rest.is_empty()
            || rest
                .split('\\')
                .all(|part| !matches!(part, "" | "." | "..")))
}

fn archive_directory(path: &Path) -> io::Result<PathBuf> {
    // A second canonicalize() can turn a stable GUID path back into a
    // mutable DOS drive letter. Never recreate a missing selected directory.
    #[cfg(windows)]
    if is_volume_path(path) {
        if !path.is_dir() {
            return Err(io::ErrorKind::NotFound.into());
        }
        return Ok(path.to_owned());
    }
    #[cfg(target_os = "macos")]
    let create = !path.starts_with("/Volumes");
    #[cfg(not(target_os = "macos"))]
    let create = true;
    if create {
        fs::create_dir_all(path)?;
    }
    path.canonicalize()
}

#[test]
fn windows_archive_keeps_the_selected_volume_even_if_the_drive_letter_is_reused() {
    let root = r"\\?\Volume{6189e322-7192-42b6-bb85-fbd2e726af15}\";
    for suffix in ["", "archive", r"录音\12 月"] {
        assert!(is_volume_path(Path::new(&format!("{root}{suffix}"))));
    }
    for path in [
        r"E:\archive",
        r"\\?\E:\archive",
        r"\\server\archive",
        r"\\?\Volume{wrong}\archive",
        &format!("{root}..\\archive"),
        &format!("{root}archive:other"),
        &format!("{root}archive/elsewhere"),
    ] {
        assert!(!is_volume_path(Path::new(path)));
    }
}

#[test]
#[cfg(windows)]
fn windows_import_paths_and_publication_stay_on_the_original_volume() {
    use std::os::windows::{ffi::OsStringExt, fs::OpenOptionsExt, io::AsRawHandle};
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_FLAG_BACKUP_SEMANTICS, FILE_LIST_DIRECTORY, GetFinalPathNameByHandleW,
        VOLUME_NAME_GUID,
    };
    let temp = tempfile::tempdir().unwrap();
    let lease = OpenOptions::new()
        .access_mode(FILE_LIST_DIRECTORY)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .open(temp.path())
        .unwrap();
    let mut data = vec![0u16; 32768];
    // SAFETY: the handle and UTF-16 buffer are live throughout this call.
    let count = unsafe {
        GetFinalPathNameByHandleW(
            lease.as_raw_handle(),
            data.as_mut_ptr(),
            data.len() as u32,
            VOLUME_NAME_GUID,
        )
    } as usize;
    assert!(count > 0 && count < data.len());
    let stable = PathBuf::from(std::ffi::OsString::from_wide(&data[..count]));
    assert!(stable.is_absolute() && is_volume_path(&stable));
    assert_eq!(archive_directory(&stable).unwrap(), stable);
    let missing = stable.join("removed");
    assert!(archive_directory(&missing).is_err() && !missing.exists());
    let partial = stable.join("模拟.partial");
    fs::write(&partial, b"verified").unwrap();
    publish_checked(&partial, &stable.join("模拟.mp3")).unwrap();
    assert_eq!(fs::read(temp.path().join("模拟.mp3")).unwrap(), b"verified");
}

#[test]
fn publication_never_replaces_a_racing_destination() {
    let root = tempfile::tempdir().unwrap();
    let source = root
        .path()
        .canonicalize()
        .unwrap()
        .join("recording.partial");
    let target = source.with_file_name("recording.mp3");
    fs::write(&source, b"checked").unwrap();
    fs::write(&target, b"existing").unwrap();
    assert!(publish_checked(&source, &target).is_err());
    assert_eq!(fs::read(&target).unwrap(), b"existing");
    assert_eq!(fs::read(&source).unwrap(), b"checked");
    let available = source.with_file_name("verified.mp3");
    publish_checked(&source, &available).unwrap();
    assert_eq!(fs::read(available).unwrap(), b"checked");
    assert!(!source.exists());
}
static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

#[derive(Debug)]
pub enum Error {
    Io(io::Error),
    Core(e1_desktop_core::Error),
    InvalidInput(&'static str),
    PartialConflict(&'static str),
    Busy,
    Cancelled,
    ChecksumMismatch,
    RetryExhausted {
        attempts: u8,
        source: e1_desktop_core::Error,
    },
    AtomicPublish(io::Error),
}
impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(e) => write!(f, "Local recording file: {e}"),
            Self::Core(e) => e.fmt(f),
            Self::InvalidInput(e) => write!(f, "Invalid import request: {e}"),
            Self::PartialConflict(e) => write!(f, "Partial file preserved: {e}"),
            Self::Busy => f.write_str("Another import is using this destination; retry later"),
            Self::Cancelled => f.write_str("Import cancelled; any owned partial file is retained"),
            Self::ChecksumMismatch => {
                f.write_str("Complete recording SHA-256 mismatch; archive was not published")
            }
            Self::RetryExhausted { attempts, source } => write!(
                f,
                "Import interrupted after {attempts} attempts; owned partial retained: {source}"
            ),
            Self::AtomicPublish(e) => write!(
                f,
                "Destination could not atomically publish without replacing files; partial retained: {e}"
            ),
        }
    }
}
impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(e) | Self::AtomicPublish(e) => Some(e),
            Self::Core(e) | Self::RetryExhausted { source: e, .. } => Some(e),
            _ => None,
        }
    }
}
impl From<io::Error> for Error {
    fn from(e: io::Error) -> Self {
        Self::Io(e)
    }
}
impl From<e1_desktop_core::Error> for Error {
    fn from(e: e1_desktop_core::Error) -> Self {
        Self::Core(e)
    }
}

#[derive(Clone, Copy, Debug)]
pub struct TransferOptions {
    pub max_attempts: u8,
    pub retry_delay: Duration,
    /// Per-interruption time allowed for authenticated endpoint recovery.
    /// Zero performs one immediate resolution probe without polling.
    pub reconnect_timeout: Duration,
}
impl Default for TransferOptions {
    fn default() -> Self {
        Self {
            max_attempts: 3,
            retry_delay: Duration::from_secs(1),
            reconnect_timeout: Duration::from_secs(60),
        }
    }
}
#[derive(Clone, Copy, Debug)]
pub struct TransferRequest<'a> {
    pub fingerprint: &'a str,
    pub recording: &'a Recording,
    pub directory: &'a Path,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum ProgressStage {
    Preparing,
    Transferring,
    Retrying,
    Verifying,
    Complete,
}
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Progress {
    pub stage: ProgressStage,
    pub copied: u64,
    pub total: u64,
    pub attempt: u8,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Disposition {
    Imported,
    AlreadyPresent,
}
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportOutcome {
    pub path: PathBuf,
    pub bytes: u64,
    pub sha256: String,
    pub disposition: Disposition,
}

/// Import using the same explicit endpoint on each bounded retry.
pub fn import_recording(
    client: &Client,
    request: TransferRequest<'_>,
    options: TransferOptions,
    cancelled: &AtomicBool,
    progress: impl FnMut(Progress),
) -> Result<ImportOutcome> {
    import_recording_with_resolver(client, request, options, cancelled, progress, |previous| {
        Ok(previous.clone())
    })
}

/// The resolver runs only before a retry. It must return a client for the same
/// pairing identity, verified using that pairing's key. It may perform signed
/// discovery; this engine neither reads nor changes saved endpoints.
pub fn import_recording_with_resolver(
    initial_client: &Client,
    request: TransferRequest<'_>,
    options: TransferOptions,
    cancelled: &AtomicBool,
    mut progress: impl FnMut(Progress),
    mut resolve: impl FnMut(&Client) -> e1_desktop_core::Result<Client>,
) -> Result<ImportOutcome> {
    check_cancel(cancelled)?;
    validate_request(&request, options)?;
    if volume_missing(request.directory) {
        return Err(Error::Io(io::ErrorKind::NotFound.into()));
    }
    let directory = archive_directory(request.directory)?;
    let _lock = ArchiveLock::acquire(&directory)?;
    let identity = format!("{:x}", Sha256::digest(request.fingerprint.as_bytes()));
    let partial = directory.join(format!(
        ".e1-wifi-{identity}-{}.partial",
        request.recording.id
    ));
    let metadata = partial.with_extension("partial.json");
    let mut client = initial_client.clone();
    let mut last_error = None;
    let mut known_total = 0;
    for attempt in 1..=options.max_attempts {
        check_cancel(cancelled)?;
        if attempt > 1 {
            client = reconnect(
                &client,
                RecoveryState {
                    partial: &partial,
                    total: known_total,
                    attempt,
                },
                options,
                cancelled,
                &mut progress,
                &mut resolve,
            )?;
        }
        progress(Progress {
            stage: ProgressStage::Preparing,
            copied: regular_size(&partial).unwrap_or(0),
            total: known_total,
            attempt,
        });
        let expected = match client.stat(request.recording.id) {
            Ok(stat) => stat,
            Err(e) if retryable(&e) => {
                last_error = Some(e);
                continue;
            }
            Err(e) => return Err(e.into()),
        };
        known_total = expected.size;
        check_cancel(cancelled)?;
        let (target, already_present) =
            archive_target(&directory, request.recording, &expected, cancelled)?;
        if already_present {
            progress(Progress {
                stage: ProgressStage::Complete,
                copied: expected.size,
                total: expected.size,
                attempt,
            });
            return Ok(outcome(target, expected, Disposition::AlreadyPresent));
        }
        let mut copied = prepare_partial(&partial, &metadata, &request, &expected)?;
        progress(Progress {
            stage: ProgressStage::Transferring,
            copied,
            total: expected.size,
            attempt,
        });
        if copied < expected.size {
            let mut stream = match client.open_range(request.recording.id, &expected, copied) {
                Ok(stream) => stream,
                Err(e) if retryable(&e) || version_changed(&e) => {
                    last_error = Some(e);
                    continue;
                }
                Err(e) => return Err(e.into()),
            };
            let mut output = OpenOptions::new().append(true).open(&partial)?;
            let mut buffer = [0u8; 64 * 1024];
            let mut interruption = None;
            while copied < expected.size {
                if cancelled.load(Ordering::Relaxed) {
                    output.sync_all()?;
                    return Err(Error::Cancelled);
                }
                let amount = match stream.read(&mut buffer) {
                    Ok(n) => n,
                    Err(e) => {
                        interruption = Some(e1_desktop_core::Error::Io(e));
                        break;
                    }
                };
                if amount == 0 {
                    interruption = Some(e1_desktop_core::Error::Io(io::Error::new(
                        io::ErrorKind::UnexpectedEof,
                        "recording stream interrupted",
                    )));
                    break;
                }
                output.write_all(&buffer[..amount])?;
                copied += amount as u64;
                progress(Progress {
                    stage: ProgressStage::Transferring,
                    copied,
                    total: expected.size,
                    attempt,
                });
            }
            output.sync_all()?;
            drop(output);
            if let Some(e) = interruption {
                last_error = Some(e);
                continue;
            }
        }
        check_cancel(cancelled)?;
        progress(Progress {
            stage: ProgressStage::Verifying,
            copied,
            total: expected.size,
            attempt,
        });
        if hash_file(&partial, cancelled)? != expected {
            fs::remove_file(&partial)?;
            fs::remove_file(&metadata)?;
            return Err(Error::ChecksumMismatch);
        }
        check_cancel(cancelled)?;
        publish_checked(&partial, &target)?;
        fs::remove_file(&metadata)?;
        sync_directory(&directory)?;
        progress(Progress {
            stage: ProgressStage::Complete,
            copied: expected.size,
            total: expected.size,
            attempt,
        });
        return Ok(outcome(target, expected, Disposition::Imported));
    }
    Err(Error::RetryExhausted {
        attempts: options.max_attempts,
        source: last_error.expect("every incomplete attempt records a connection error"),
    })
}

// Both paths are in the same directory. exFAT has no hard links. On Windows
// do a same-volume move with neither REPLACE_EXISTING nor COPY_ALLOWED.
#[cfg(windows)]
fn publish_checked(partial: &Path, target: &Path) -> Result<()> {
    use std::os::windows::ffi::OsStrExt;
    let wide = |p: &Path| p.as_os_str().encode_wide().chain([0]).collect::<Vec<_>>();
    let (from, to) = (wide(partial), wide(target));
    // SAFETY: canonical directory and validated filenames, both terminated.
    if unsafe {
        windows_sys::Win32::Storage::FileSystem::MoveFileExW(from.as_ptr(), to.as_ptr(), 0)
    } == 0
    {
        return Err(Error::AtomicPublish(io::Error::last_os_error()));
    }
    Ok(())
}
#[cfg(not(windows))]
fn publish_checked(partial: &Path, target: &Path) -> Result<()> {
    fs::hard_link(partial, target).map_err(Error::AtomicPublish)?;
    sync_directory(
        partial
            .parent()
            .ok_or(Error::InvalidInput("missing archive folder"))?,
    )?;
    fs::remove_file(partial)?;
    Ok(())
}

// Resolution probes do not consume transfer attempts: a recovering Wi-Fi
// interface may need several probes before a verified endpoint is available.
struct RecoveryState<'a> {
    partial: &'a Path,
    total: u64,
    attempt: u8,
}
fn reconnect(
    previous: &Client,
    state: RecoveryState<'_>,
    options: TransferOptions,
    cancelled: &AtomicBool,
    progress: &mut impl FnMut(Progress),
    resolve: &mut impl FnMut(&Client) -> e1_desktop_core::Result<Client>,
) -> Result<Client> {
    let deadline = Instant::now() + options.reconnect_timeout;
    let mut first = true;
    let mut last_error = e1_desktop_core::Error::Io(io::ErrorKind::TimedOut.into());
    loop {
        check_cancel(cancelled)?;
        progress(Progress {
            stage: ProgressStage::Retrying,
            copied: regular_size(state.partial).unwrap_or(0),
            total: state.total,
            attempt: state.attempt,
        });
        check_cancel(cancelled)?;
        let remaining = deadline.saturating_duration_since(Instant::now());
        if !first && remaining.is_zero() {
            break;
        }
        if !options.reconnect_timeout.is_zero() {
            let delay = options
                .retry_delay
                .clamp(Duration::from_millis(25), Duration::from_secs(10));
            wait_cancelled(delay.min(remaining), cancelled)?;
            if Instant::now() >= deadline {
                break;
            }
        }
        let result = resolve(previous);
        check_cancel(cancelled)?;
        let next = match result {
            Ok(client) => Some(client),
            Err(error) if retryable(&error) => {
                last_error = error;
                None
            }
            Err(error) => return Err(error.into()),
        };
        // A late successful probe must not start a business request after the
        // recovery deadline. The resolver itself must also be time-bounded.
        if !options.reconnect_timeout.is_zero() && Instant::now() >= deadline {
            break;
        }
        if let Some(client) = next {
            return Ok(client);
        }
        if options.reconnect_timeout.is_zero() {
            break;
        }
        first = false;
    }
    Err(Error::RetryExhausted {
        attempts: state.attempt - 1,
        source: last_error,
    })
}

fn outcome(path: PathBuf, stat: RecordingStat, disposition: Disposition) -> ImportOutcome {
    ImportOutcome {
        path,
        bytes: stat.size,
        sha256: stat.sha256,
        disposition,
    }
}
fn check_cancel(cancelled: &AtomicBool) -> Result<()> {
    if cancelled.load(Ordering::Relaxed) {
        Err(Error::Cancelled)
    } else {
        Ok(())
    }
}
fn wait_cancelled(duration: Duration, cancelled: &AtomicBool) -> Result<()> {
    let deadline = Instant::now() + duration;
    while Instant::now() < deadline {
        check_cancel(cancelled)?;
        std::thread::sleep(
            deadline
                .saturating_duration_since(Instant::now())
                .min(Duration::from_millis(25)),
        );
    }
    check_cancel(cancelled)
}
fn retryable(error: &e1_desktop_core::Error) -> bool {
    matches!(error, e1_desktop_core::Error::Io(_))
}
fn version_changed(error: &e1_desktop_core::Error) -> bool {
    matches!(error,e1_desktop_core::Error::Remote(message) if message=="recording version changed")
}
fn validate_request(request: &TransferRequest<'_>, options: TransferOptions) -> Result<()> {
    if options.reconnect_timeout > Duration::from_secs(120) {
        return Err(Error::InvalidInput(
            "reconnect timeout must be at most 120 seconds",
        ));
    }
    if !(1..=5).contains(&options.max_attempts) {
        return Err(Error::InvalidInput("attempt count must be 1..5"));
    }
    if request.fingerprint.is_empty() || request.fingerprint.len() > 256 {
        return Err(Error::InvalidInput("paired device identity is required"));
    }
    let recording = request.recording;
    if recording.id == 0
        || recording.id > i64::MAX as u64
        || !recording.completed
        || !recording.local
        || !recording.selectable
    {
        return Err(Error::InvalidInput(
            "only selectable, completed local recordings can be imported",
        ));
    }
    let name = &recording.filename;
    let base = name.split('.').next().unwrap_or("").to_ascii_uppercase();
    if name.is_empty()
        || name == "."
        || name == ".."
        || name.ends_with(['.', ' '])
        || name
            .chars()
            .any(|c| c.is_control() || "<>:\"/\\|?*".contains(c))
        || ["CON", "PRN", "AUX", "NUL"].contains(&base.as_str())
        || (base.len() == 4
            && (base.starts_with("COM") || base.starts_with("LPT"))
            && matches!(base.as_bytes()[3], b'1'..=b'9'))
    {
        return Err(Error::InvalidInput(
            "recording filename is not portable or contains a path",
        ));
    }
    Ok(())
}

struct ArchiveLock {
    file: File,
}
impl ArchiveLock {
    fn acquire(directory: &Path) -> Result<Self> {
        let path = directory.join(".e1-import.lock");
        if let Ok(metadata) = fs::symlink_metadata(&path) {
            if !metadata.is_file() || metadata.file_type().is_symlink() {
                return Err(Error::PartialConflict(
                    "archive lock path is not a regular file",
                ));
            }
        }
        let mut options = OpenOptions::new();
        options.read(true).write(true).create(true);
        private_mode(&mut options);
        let file = options.open(path)?;
        fs2::FileExt::try_lock_exclusive(&file).map_err(|e| {
            if e.kind() == io::ErrorKind::WouldBlock
                || e.raw_os_error() == fs2::lock_contended_error().raw_os_error()
            {
                Error::Busy
            } else {
                Error::Io(e)
            }
        })?;
        Ok(Self { file })
    }
}
impl Drop for ArchiveLock {
    fn drop(&mut self) {
        let _ = fs2::FileExt::unlock(&self.file);
    }
}
fn private_mode(options: &mut OpenOptions) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    #[cfg(not(unix))]
    {
        let _ = options;
    }
}
fn regular_size(path: &Path) -> Option<u64> {
    fs::symlink_metadata(path)
        .ok()
        .filter(|m| m.is_file() && !m.file_type().is_symlink())
        .map(|m| m.len())
}
fn hash_file(path: &Path, cancelled: &AtomicBool) -> Result<RecordingStat> {
    let mut file = File::open(path)?;
    let mut buffer = [0; 64 * 1024];
    let mut hash = Sha256::new();
    let mut size = 0;
    loop {
        check_cancel(cancelled)?;
        let n = file.read(&mut buffer)?;
        if n == 0 {
            break;
        }
        hash.update(&buffer[..n]);
        size += n as u64;
    }
    Ok(RecordingStat {
        size,
        sha256: format!("{:x}", hash.finalize()),
    })
}
fn archive_target(
    directory: &Path,
    recording: &Recording,
    expected: &RecordingStat,
    cancelled: &AtomicBool,
) -> Result<(PathBuf, bool)> {
    let name = Path::new(&recording.filename);
    let stem = name
        .file_stem()
        .and_then(|v| v.to_str())
        .ok_or(Error::InvalidInput("filename is invalid"))?;
    let ext = name
        .extension()
        .and_then(|v| v.to_str())
        .map(|v| format!(".{v}"))
        .unwrap_or_default();
    for index in 0..1000 {
        check_cancel(cancelled)?;
        let name = match index {
            0 => recording.filename.clone(),
            1 => format!("{stem}__id{}{ext}", recording.id),
            2 => format!("{stem}__id{}_{}{ext}", recording.id, &expected.sha256[..8]),
            n => format!(
                "{stem}__id{}_{}_{n}{ext}",
                recording.id,
                &expected.sha256[..8]
            ),
        };
        let path = directory.join(name);
        match fs::symlink_metadata(&path) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok((path, false)),
            Err(e) => return Err(e.into()),
            Ok(metadata)
                if metadata.is_file()
                    && !metadata.file_type().is_symlink()
                    && metadata.len() == expected.size
                    && hash_file(&path, cancelled)? == *expected =>
            {
                return Ok((path, true));
            }
            _ => {}
        }
    }
    Err(Error::InvalidInput("too many occupied archive filenames"))
}
#[derive(Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct PartialMetadata {
    owner: String,
    fingerprint: String,
    record_id: u64,
    size: u64,
    sha256: String,
}
fn prepare_partial(
    partial: &Path,
    metadata: &Path,
    request: &TransferRequest<'_>,
    expected: &RecordingStat,
) -> Result<u64> {
    let exists = |p: &Path| -> Result<bool> {
        match fs::symlink_metadata(p) {
            Ok(m) if m.is_file() && !m.file_type().is_symlink() => Ok(true),
            Ok(_) => Err(Error::PartialConflict(
                "partial or metadata path is not a regular file",
            )),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(e.into()),
        }
    };
    let partial_exists = exists(partial)?;
    let previous = if exists(metadata)? {
        if fs::metadata(metadata)?.len() > 4096 {
            return Err(Error::PartialConflict("partial metadata is oversized"));
        }
        let previous: PartialMetadata = serde_json::from_slice(&fs::read(metadata)?)
            .map_err(|_| Error::PartialConflict("partial metadata is invalid"))?;
        if previous.owner != OWNER
            || previous.fingerprint != request.fingerprint
            || previous.record_id != request.recording.id
        {
            return Err(Error::PartialConflict(
                "partial belongs to a different device or recording",
            ));
        }
        Some(previous)
    } else {
        if partial_exists {
            return Err(Error::PartialConflict(
                "unregistered partial file will not be overwritten",
            ));
        }
        None
    };
    let current = PartialMetadata {
        owner: OWNER.into(),
        fingerprint: request.fingerprint.into(),
        record_id: request.recording.id,
        size: expected.size,
        sha256: expected.sha256.clone(),
    };
    if partial_exists
        && (previous.as_ref() != Some(&current)
            || regular_size(partial).unwrap_or(u64::MAX) > expected.size)
    {
        fs::remove_file(partial)?;
    }
    write_metadata(metadata, &current)?;
    if !partial.try_exists()? {
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        private_mode(&mut options);
        options.open(partial)?.sync_all()?;
    }
    regular_size(partial).ok_or(Error::PartialConflict("partial path changed type"))
}
fn write_metadata(path: &Path, value: &PartialMetadata) -> Result<()> {
    let temporary = path.with_extension(format!(
        "tmp-{}-{}",
        std::process::id(),
        TEMP_COUNTER.fetch_add(1, Ordering::Relaxed)
    ));
    let mut created = false;
    let result = (|| {
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        private_mode(&mut options);
        let mut file = options.open(&temporary)?;
        created = true;
        serde_json::to_writer(&mut file, value).map_err(io::Error::other)?;
        file.sync_all()?;
        drop(file);
        fs::rename(&temporary, path)?;
        Ok(())
    })();
    // Only remove the unique temporary path after this task created it.
    if result.is_err() && created {
        let _ = fs::remove_file(&temporary);
    }
    result
}
fn sync_directory(directory: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        File::open(directory)?.sync_all()?;
    }
    #[cfg(not(unix))]
    {
        let _ = directory;
    }
    Ok(())
}
