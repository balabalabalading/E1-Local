use super::Config;

const RECORD_COLUMNS: &str = "id,userId,recordType,recordTypeName,titleName,summary,location,locationWifiList,createTime,filekey,recordId,aiTagData,splData,realTimeTransResult,tongchuanResult,memoResult,waveFormPath,waveFormDuration,playbackPath,playPosition,downloadUrl,downloadOffset,downloadState,downloadPercent,uploadState,transState,transSmoothFlag,transSpeakerCount,ignoreSilenceFlag,dataFrom,lastModifyTime,maxSpeakers,autoApplauseFlag,lastVersionSpeaker1,lastVersionSpeaker2,lastVersionSpeaker3,lastVersionSpeaker4,storageType,recommendSpeakerCount,transErrorInfo,supportedSpeaker,newState,extraIntParam1,extraIntParam2,extraIntParam3,extraIntParam4,extraIntParam5,extraStrParam1,extraStrParam2,extraStrParam3,extraStrParam4,extraStrParam5";
const RESULT_COLUMNS: &str = "userId,sessionId,outlineId,summary,speakerCount,smooth,startPosition,endPosition,isAiMark,soundType,text,speaker,stop,isFullText,version";
const AREA: &str = ".e1-local-trash";

use sha2::{Digest, Sha256};
use std::{
    ffi::CString,
    fs::{self, File, OpenOptions},
    io::{self, BufRead, BufReader, Read, Write},
    os::{
        fd::{AsRawFd, FromRawFd},
        unix::fs::{MetadataExt, OpenOptionsExt},
    },
    path::{Path, PathBuf},
    process::{Child, ChildStdin, ChildStdout, Command, Stdio},
};

const PENDING: &str = ".pending";
const MANIFEST: &str = "manifest";
const ROW_IMAGE: &str = "row.sql";
const VERSION_MISMATCH: &str = "recording version changed";
const RECOVERY_PENDING: &str = "recording trash recovery pending";
const UNKNOWN_SCHEMA: &str = "unknown recording index schema";
const MAX_METADATA: usize = 2 * 1024 * 1024;

#[derive(Clone, Copy, Debug)]
pub(super) enum TrashRejection {
    InvalidRequest,
    Busy,
    Changed,
    NotReady,
    LinkedTranscript,
    UnsupportedIndex,
    UnsupportedStorage,
    Unavailable,
}

impl TrashRejection {
    pub(super) fn response(self) -> &'static str {
        match self {
            Self::InvalidRequest => "TRASH_REJECTED INVALID_REQUEST",
            Self::Busy => "TRASH_REJECTED BUSY",
            Self::Changed => "TRASH_REJECTED VERSION_CHANGED",
            Self::NotReady => "TRASH_REJECTED NOT_READY",
            Self::LinkedTranscript => "TRASH_REJECTED LINKED_TRANSCRIPT",
            Self::UnsupportedIndex => "TRASH_REJECTED UNSUPPORTED_INDEX",
            Self::UnsupportedStorage => "TRASH_REJECTED UNSUPPORTED_STORAGE",
            Self::Unavailable => "TRASH_REJECTED UNAVAILABLE",
        }
    }

    fn preflight(error: &str) -> Self {
        match error {
            "invalid recording version" => Self::InvalidRequest,
            "another recording trash is running" | "recording audio is in use on E1" => Self::Busy,
            VERSION_MISMATCH | "recording not found" => Self::Changed,
            "recording is unfinished" => Self::NotReady,
            "recording has linked transcript data" => Self::LinkedTranscript,
            UNKNOWN_SCHEMA => Self::UnsupportedIndex,
            RECOVERY_PENDING
            | "unexpected recording audio path"
            | "wave file is not next to its recording"
            | "recording trash storage unavailable"
            | "recording directory unavailable"
            | "recording audio is on another volume"
            | "recording audio is shared or on another volume"
            | "recording audio is referenced by another index row" => Self::UnsupportedStorage,
            _ => Self::Unavailable,
        }
    }
}

pub(super) fn move_recording_with_outcome(
    config: &Config,
    id: i64,
    size: u64,
    digest: &str,
) -> Result<(), &'static str> {
    let mut may_have_changed = false;
    move_recording_inner(config, id, size, digest, &mut may_have_changed).map_err(|error| {
        if may_have_changed {
            "TRASH_UNCONFIRMED"
        } else {
            TrashRejection::preflight(&error).response()
        }
    })
}

#[cfg(test)]
fn move_recording(config: &Config, id: i64, size: u64, digest: &str) -> Result<(), String> {
    move_recording_inner(config, id, size, digest, &mut false)
}

fn move_recording_inner(
    config: &Config,
    id: i64,
    bytes: u64,
    digest: &str,
    may_have_changed: &mut bool,
) -> Result<(), String> {
    if id <= 0 || bytes == 0 || !is_digest(digest) {
        return Err("invalid recording version".into());
    }
    let area = Trash::open(&config.recording_root)?;
    // A previous transaction may affect this ID during recovery.
    *may_have_changed = true;
    let pending = area
        .storage
        .optional_dir(PENDING)
        .map_err(|_| RECOVERY_PENDING)?;
    area.recover(config)?;
    *may_have_changed = pending.is_some();
    let mut index = Index::open(config)?;
    let archive = format!("{id}-{digest}");
    if let Some(previous) = area
        .storage
        .optional_dir(&archive)
        .map_err(|_| RECOVERY_PENDING)?
    {
        check_owned_dir(&previous, area.dev)?;
        let plan = read_plan(&previous)?;
        if plan.id == id
            && plan.bytes == bytes
            && plan.digest == digest
            && index.paths(id)?.is_none()
        {
            verify_archive(&previous, &plan)?;
            return Ok(());
        }
        return Err(VERSION_MISMATCH.into());
    }

    let paths = index.paths(id)?.ok_or("recording not found")?;
    if !paths.completed_local {
        return Err("recording is unfinished".into());
    }
    if index.related_rows(id)? {
        return Err("recording has linked transcript data".into());
    }
    let paths = RecordingPaths::new(&paths.mp3, paths.wav.as_deref())?;
    let mut entries = vec![area.entry(&paths.mp3, AudioKind::Recording)?];
    if let Some(path) = paths.wav.as_ref() {
        entries.push(area.entry(path, AudioKind::Wave)?);
    }
    let mut file_ids = Vec::with_capacity(entries.len());
    for entry in &entries {
        let source = entry
            .dir
            .file(&entry.name)
            .map_err(|_| "recording file unavailable")?;
        let info = file_identity(&source).map_err(|_| "recording file metadata unavailable")?;
        if info.dev != area.dev || info.links != 1 || info.bytes == 0 {
            return Err("recording audio is shared or on another volume".into());
        }
        source
            .sync_all()
            .map_err(|_| "recording file is not durable")?;
        if entry.kind == AudioKind::Recording && checksum(&source)? != (bytes, digest.to_owned()) {
            return Err(VERSION_MISMATCH.into());
        }
        file_ids.push(info);
    }
    let row_image = index.row_image(id)?;
    ensure_unused(&mut index, &area, id, &file_ids)?;
    let plan = Plan {
        id,
        bytes,
        digest: digest.into(),
        row_digest: hash_bytes(row_image.as_bytes()),
        files: entries
            .iter()
            .zip(&file_ids)
            .map(|(entry, info)| ArchivedFile {
                path: entry.raw.clone(),
                dev: info.dev,
                inode: info.inode,
            })
            .collect(),
    };

    *may_have_changed = true;
    let transaction = (|| {
        area.stage(&plan, &row_image, &entries, &file_ids)?;
        ensure_unused(&mut index, &area, id, &file_ids)?;
        index.delete(id)?;
        index.commit()
    })();
    // Closing the CLI resolves the SQLite transaction before recovery.
    drop(index);
    if transaction.is_err() {
        let _ = area.recover(config);
        return transaction;
    }
    area.recover(config)
}

fn is_digest(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn hash_bytes(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}
fn checksum(mut file: &File) -> Result<(u64, String), String> {
    let before = file.metadata().map_err(|_| VERSION_MISMATCH)?;
    let mut hash = Sha256::new();
    let bytes = io::copy(&mut file, &mut hash).map_err(|_| VERSION_MISMATCH)?;
    let after = file.metadata().map_err(|_| VERSION_MISMATCH)?;
    if bytes != before.len()
        || bytes != after.len()
        || before.mtime() != after.mtime()
        || before.mtime_nsec() != after.mtime_nsec()
    {
        return Err(VERSION_MISMATCH.into());
    }
    Ok((bytes, format!("{:x}", hash.finalize())))
}

struct Index {
    child: Child,
    input: ChildStdin,
    output: BufReader<ChildStdout>,
}
struct RowPaths {
    mp3: String,
    wav: Option<String>,
    completed_local: bool,
}
impl Index {
    fn open(config: &Config) -> Result<Self, String> {
        let metadata =
            fs::symlink_metadata(&config.database).map_err(|_| "recording index unavailable")?;
        if !metadata.is_file()
            || metadata.nlink() != 1
            || config.database.canonicalize().ok().as_ref() != Some(&config.database)
        {
            return Err(UNKNOWN_SCHEMA.into());
        }
        let mut child = Command::new("/usr/bin/sqlite3")
            .args([
                "-batch",
                "-bail",
                "-init",
                "/dev/null",
                "-noheader",
                "-list",
            ])
            .arg(&config.database)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|_| "recording index unavailable")?;
        let input = child.stdin.take().ok_or("recording index unavailable")?;
        let output = BufReader::new(child.stdout.take().ok_or("recording index unavailable")?);
        let mut this = Self {
            child,
            input,
            output,
        };
        this.query(".timeout 1000\nPRAGMA synchronous=EXTRA;\nBEGIN IMMEDIATE;")?;
        this.check_schema()?;
        Ok(this)
    }

    fn query(&mut self, sql: &str) -> Result<String, String> {
        // SQL interpolates only positive Rust integers or compile-time column
        // names. Field values in responses are hex to protect this delimiter.
        const END: &[u8] = b"E1-LOCAL-TRASH-END\n";
        writeln!(self.input, "{sql}\n.print E1-LOCAL-TRASH-END")
            .and_then(|_| self.input.flush())
            .map_err(|_| "recording index transaction failed")?;
        let mut buffer = Vec::new();
        loop {
            let before = buffer.len();
            let limit = MAX_METADATA + END.len() - before;
            let count = self
                .output
                .by_ref()
                .take(limit as u64)
                .read_until(b'\n', &mut buffer)
                .map_err(|_| "recording index transaction failed")?;
            if count == 0 {
                return Err("recording index transaction failed".into());
            }
            if &buffer[before..] == END {
                buffer.truncate(before);
                return String::from_utf8(buffer).map_err(|_| UNKNOWN_SCHEMA.into());
            }
            if buffer.len() >= MAX_METADATA {
                return Err("recording index response is too large".into());
            }
        }
    }

    fn check_schema(&mut self) -> Result<(), String> {
        if self.query("PRAGMA journal_mode;")? != "delete\n"
            || self.query("SELECT group_concat(name, ',') FROM (SELECT name FROM pragma_table_info('record_table') ORDER BY cid);")?.strip_suffix('\n') != Some(RECORD_COLUMNS)
            || self.query("SELECT group_concat(name, ',') FROM (SELECT name FROM pragma_table_info('result_table') ORDER BY cid);")?.strip_suffix('\n') != Some(RESULT_COLUMNS)
            || self.query("SELECT count(*) FROM pragma_table_info('record_table') WHERE name='id' AND pk=1 AND upper(type)='INTEGER';")? != "1\n"
            || self.query("SELECT count(*) FROM sqlite_master WHERE type='table' AND upper(sql) LIKE 'CREATE TABLE %' AND name IN ('record_table','result_table');")? != "2\n"
            || self.query("SELECT count(*) FROM sqlite_master WHERE type='trigger' AND lower(tbl_name)='record_table';")? != "0\n"
            || self.query("SELECT count(*) FROM sqlite_master AS tbl, pragma_foreign_key_list(tbl.name) AS fk WHERE tbl.type='table' AND lower(fk.\"table\")='record_table';")? != "0\n"
        {
            return Err(UNKNOWN_SCHEMA.into());
        }
        Ok(())
    }

    fn paths(&mut self, id: i64) -> Result<Option<RowPaths>, String> {
        let result = self.query(&format!(
            "SELECT hex(playbackPath), hex(waveFormPath), CASE WHEN
               typeof(playbackPath)='text' AND (typeof(waveFormPath)='text' OR waveFormPath IS NULL)
               AND typeof(userId)='text' AND length(userId)>0
               AND typeof(createTime)='text' AND length(createTime)>0
               AND typeof(waveFormDuration)='integer' AND waveFormDuration>0
               AND typeof(newState)='integer' AND newState=1
               AND typeof(storageType)='integer' AND storageType=0 THEN 1 ELSE 0 END
             FROM record_table WHERE id={id};"
        ))?;
        if result.is_empty() {
            return Ok(None);
        }
        let row = result.strip_suffix('\n').ok_or(UNKNOWN_SCHEMA)?;
        let parts: Vec<_> = row.split('|').collect();
        let [mp3, wave, complete] = parts.as_slice() else {
            return Err(UNKNOWN_SCHEMA.into());
        };
        let wav = unhex(wave)?;
        Ok(Some(RowPaths {
            mp3: unhex(mp3)?,
            wav: (!wav.is_empty()).then_some(wav),
            completed_local: *complete == "1",
        }))
    }

    fn related_rows(&mut self, id: i64) -> Result<bool, String> {
        Ok(self.query(&format!(
            "SELECT count(*) FROM result_table WHERE sessionId={id};"
        ))? != "0\n")
    }

    fn row_image(&mut self, id: i64) -> Result<String, String> {
        // Retain binary data and UTF-8 containing NULs. This is recovery
        // material and the service never executes the generated SQL.
        let expressions = RECORD_COLUMNS.split(',').map(|column| format!(
            "CASE typeof(\"{column}\") WHEN 'text' THEN 'CAST(X''' || hex(\"{column}\") || ''' AS TEXT)' ELSE quote(\"{column}\") END"
        )).collect::<Vec<_>>().join(" || ',' || ");
        let row = self.query(&format!(
            "SELECT {expressions} FROM record_table WHERE id={id};"
        ))?;
        let values = row.strip_suffix('\n').ok_or(UNKNOWN_SCHEMA)?;
        if values.is_empty() || values.contains(['\r', '\n']) {
            return Err(UNKNOWN_SCHEMA.into());
        }
        Ok(format!(
            "INSERT INTO record_table({RECORD_COLUMNS}) VALUES({values});\n"
        ))
    }

    fn delete(&mut self, id: i64) -> Result<(), String> {
        let changes = self.query(&format!(
            "DELETE FROM record_table WHERE id={id}; SELECT changes();"
        ))?;
        if changes != "1\n" {
            return Err("recording index changed during trash".into());
        }
        Ok(())
    }

    fn commit(&mut self) -> Result<(), String> {
        self.query("COMMIT;")?;
        Ok(())
    }
}
impl Drop for Index {
    fn drop(&mut self) {
        // SQLite rolls back a hot journal on next open. A completed COMMIT has
        // already synced its data and journal.
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn unhex(value: &str) -> Result<String, String> {
    fn nibble(b: u8) -> Option<u8> {
        match b {
            b'0'..=b'9' => Some(b - b'0'),
            b'A'..=b'F' => Some(b - b'A' + 10),
            _ => None,
        }
    }
    if value.len() % 2 != 0 {
        return Err(UNKNOWN_SCHEMA.into());
    }
    let bytes: Option<Vec<u8>> = value
        .as_bytes()
        .chunks_exact(2)
        .map(|pair| Some(nibble(pair[0])? * 16 + nibble(pair[1])?))
        .collect();
    String::from_utf8(bytes.ok_or(UNKNOWN_SCHEMA)?).map_err(|_| UNKNOWN_SCHEMA.into())
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum AudioKind {
    Recording,
    Wave,
}
impl AudioKind {
    fn extension(self) -> &'static str {
        match self {
            Self::Recording => "mp3",
            Self::Wave => "wav",
        }
    }
    fn saved(self) -> &'static str {
        match self {
            Self::Recording => "record.mp3",
            Self::Wave => "wave.wav",
        }
    }
    fn moved(self) -> &'static str {
        match self {
            Self::Recording => ".moving-mp3",
            Self::Wave => ".moving-wav",
        }
    }
}
struct RecordingPaths {
    mp3: String,
    wav: Option<String>,
}
impl RecordingPaths {
    fn new(mp3: &str, wav: Option<&str>) -> Result<Self, String> {
        let primary = checked_parts(mp3, AudioKind::Recording)?;
        if let Some(path) = wav {
            let second = checked_parts(path, AudioKind::Wave)?;
            if primary[..2] != second[..2] {
                return Err("wave file is not next to its recording".into());
            }
        }
        Ok(Self {
            mp3: mp3.into(),
            wav: wav.map(str::to_owned),
        })
    }
}
fn checked_parts(raw: &str, kind: AudioKind) -> Result<[&str; 3], String> {
    const PATH_ERROR: &str = "unexpected recording audio path";
    let suffix = raw.strip_prefix("/sdcard/").ok_or(PATH_ERROR)?;
    let components: Vec<_> = suffix.split('/').collect();
    let [user, month, name] = components.as_slice() else {
        return Err(PATH_ERROR.into());
    };
    for component in [user, month, name] {
        if component.is_empty()
            || component.len() > 255
            || component.starts_with('.')
            || component
                .bytes()
                .any(|b| b.is_ascii_control() || b == b'\\')
        {
            return Err(PATH_ERROR.into());
        }
    }
    if Path::new(name).extension().and_then(|ext| ext.to_str()) != Some(kind.extension()) {
        return Err(PATH_ERROR.into());
    }
    Ok([user, month, name])
}

struct Dir(File);
impl Dir {
    fn open_root(root: &Path) -> io::Result<Self> {
        Ok(Self(
            OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
                .open(root)?,
        ))
    }
    fn open(&self, name: &str, flags: i32, mode: libc::mode_t) -> io::Result<File> {
        let name = c_name(name)?;
        // SAFETY: held dir descriptor and a checked, NUL-terminated component.
        let raw = unsafe {
            libc::openat(
                self.0.as_raw_fd(),
                name.as_ptr(),
                flags | libc::O_CLOEXEC | libc::O_NOFOLLOW,
                mode as libc::c_uint,
            )
        };
        if raw < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: openat returned a new file descriptor that this File owns.
        Ok(unsafe { File::from_raw_fd(raw) })
    }
    fn file(&self, name: &str) -> io::Result<File> {
        self.open(name, libc::O_RDONLY | libc::O_NONBLOCK, 0)
    }
    fn optional_file(&self, name: &str) -> io::Result<Option<File>> {
        optional(self.file(name))
    }
    fn dir(&self, name: &str) -> io::Result<Self> {
        Ok(Self(self.open(
            name,
            libc::O_RDONLY | libc::O_DIRECTORY,
            0,
        )?))
    }
    fn optional_dir(&self, name: &str) -> io::Result<Option<Self>> {
        optional(self.dir(name))
    }
    fn create_dir(&self, name: &str) -> io::Result<Self> {
        let c = c_name(name)?;
        // SAFETY: open directory descriptor and checked path component.
        io_ok(unsafe { libc::mkdirat(self.0.as_raw_fd(), c.as_ptr(), 0o700) })?;
        self.dir(name)
    }
    fn sync(&self) -> io::Result<()> {
        self.0.sync_all()
    }
    fn remove(&self, name: &str, flags: i32) -> io::Result<()> {
        let name = c_name(name)?;
        // SAFETY: unlinkat is confined to a checked component in the held directory.
        io_ok(unsafe { libc::unlinkat(self.0.as_raw_fd(), name.as_ptr(), flags) })
    }
    fn link(&self, from: &str, target: &Self, to: &str) -> io::Result<()> {
        let from = c_name(from)?;
        let to = c_name(to)?;
        // SAFETY: both directories and checked components live through the call.
        // No AT_SYMLINK_FOLLOW: a concurrent symlink can never link its target.
        io_ok(unsafe {
            libc::linkat(
                self.0.as_raw_fd(),
                from.as_ptr(),
                target.0.as_raw_fd(),
                to.as_ptr(),
                0,
            )
        })
    }
    fn rename(&self, from: &str, target: &Self, to: &str) -> io::Result<()> {
        let from = c_name(from)?;
        let to = c_name(to)?;
        // SAFETY: both directories and checked components live through the call.
        io_ok(unsafe {
            libc::renameat(
                self.0.as_raw_fd(),
                from.as_ptr(),
                target.0.as_raw_fd(),
                to.as_ptr(),
            )
        })
    }
    fn write_new(&self, name: &str, bytes: &[u8]) -> io::Result<()> {
        let mut file = self.open(name, libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL, 0o600)?;
        file.write_all(bytes)?;
        file.sync_all()
    }
}
fn c_name(name: &str) -> io::Result<CString> {
    if name.is_empty() || name.contains('/') || matches!(name, "." | "..") {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    CString::new(name).map_err(|_| io::ErrorKind::InvalidInput.into())
}
fn optional<T>(result: io::Result<T>) -> io::Result<Option<T>> {
    match result {
        Ok(value) => Ok(Some(value)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}
fn io_ok(status: i32) -> io::Result<()> {
    if status == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

#[derive(Clone, Copy)]
struct FileIdentity {
    dev: u64,
    inode: u64,
    bytes: u64,
    links: u64,
    mtime: (i64, i64),
}
impl FileIdentity {
    fn same_file(self, other: Self) -> bool {
        self.dev == other.dev
            && self.inode == other.inode
            && self.bytes == other.bytes
            && self.mtime == other.mtime
    }
}
fn file_identity(file: &File) -> io::Result<FileIdentity> {
    let meta = file.metadata()?;
    if !meta.is_file() {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok(FileIdentity {
        dev: meta.dev(),
        inode: meta.ino(),
        bytes: meta.len(),
        links: meta.nlink(),
        mtime: (meta.mtime(), meta.mtime_nsec()),
    })
}

struct Entry {
    dir: Dir,
    name: String,
    raw: String,
    kind: AudioKind,
}
struct Trash {
    root_path: PathBuf,
    root: Dir,
    storage: Dir,
    dev: u64,
    _lock: File,
}
impl Trash {
    fn open(root_path: &Path) -> Result<Self, String> {
        const ERROR: &str = "recording trash storage unavailable";
        if root_path.canonicalize().ok().as_deref() != Some(root_path) {
            return Err(ERROR.into());
        }
        let root = Dir::open_root(root_path).map_err(|_| ERROR)?;
        let dev = root.0.metadata().map_err(|_| ERROR)?.dev();
        let storage = match root.create_dir(AREA) {
            Ok(dir) => {
                root.sync().map_err(|_| ERROR)?;
                dir
            }
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                root.dir(AREA).map_err(|_| ERROR)?
            }
            Err(_) => return Err(ERROR.into()),
        };
        check_owned_dir(&storage, dev)?;
        let lock = storage
            .open(
                ".lock",
                libc::O_RDWR | libc::O_CREAT | libc::O_NONBLOCK,
                0o600,
            )
            .map_err(|_| ERROR)?;
        let meta = lock.metadata().map_err(|_| ERROR)?;
        if !meta.is_file()
            || meta.uid() != uid()
            || meta.mode() & 0o7777 != 0o600
            || meta.nlink() != 1
            || meta.dev() != dev
        {
            return Err(ERROR.into());
        }
        // SAFETY: the File owns a valid descriptor. Its lifetime holds our lock.
        io_ok(unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) })
            .map_err(|_| "another recording trash is running")?;
        Ok(Self {
            root_path: root_path.into(),
            root,
            storage,
            dev,
            _lock: lock,
        })
    }
    fn entry(&self, raw: &str, kind: AudioKind) -> Result<Entry, String> {
        let [user, month, name] = checked_parts(raw, kind)?;
        let dir = self
            .root
            .dir(user)
            .and_then(|dir| dir.dir(month))
            .map_err(|_| "recording directory unavailable")?;
        if dir
            .0
            .metadata()
            .map_err(|_| "recording directory unavailable")?
            .dev()
            != self.dev
        {
            return Err("recording audio is on another volume".into());
        }
        Ok(Entry {
            dir,
            name: name.into(),
            raw: raw.into(),
            kind,
        })
    }

    fn stage(
        &self,
        plan: &Plan,
        row_image: &str,
        entries: &[Entry],
        file_ids: &[FileIdentity],
    ) -> Result<(), String> {
        let pending = self
            .storage
            .create_dir(PENDING)
            .map_err(|_| RECOVERY_PENDING)?;
        self.storage.sync().map_err(|_| RECOVERY_PENDING)?;
        pending
            .write_new(ROW_IMAGE, row_image.as_bytes())
            .map_err(|_| RECOVERY_PENDING)?;
        pending
            .write_new("manifest.tmp", plan.encode().as_bytes())
            .map_err(|_| RECOVERY_PENDING)?;
        pending
            .rename("manifest.tmp", &pending, MANIFEST)
            .map_err(|_| RECOVERY_PENDING)?;
        pending.sync().map_err(|_| RECOVERY_PENDING)?;

        for (entry, expected) in entries.iter().zip(file_ids) {
            entry
                .dir
                .link(&entry.name, &pending, entry.kind.saved())
                .map_err(|_| RECOVERY_PENDING)?;
            let saved = pending
                .file(entry.kind.saved())
                .map_err(|_| RECOVERY_PENDING)?;
            let found = file_identity(&saved).map_err(|_| RECOVERY_PENDING)?;
            if !found.same_file(*expected) || found.links != 2 {
                return Err(RECOVERY_PENDING.into());
            }
            saved.sync_all().map_err(|_| RECOVERY_PENDING)?;
        }
        pending.sync().map_err(|_| RECOVERY_PENDING)?;
        Ok(())
    }

    fn recover(&self, config: &Config) -> Result<(), String> {
        let Some(pending) = self
            .storage
            .optional_dir(PENDING)
            .map_err(|_| RECOVERY_PENDING)?
        else {
            return Ok(());
        };
        check_owned_dir(&pending, self.dev)?;
        if pending
            .optional_file(MANIFEST)
            .map_err(|_| RECOVERY_PENDING)?
            .is_none()
        {
            // Backup links are only created once the manifest has been synced.
            // A crash before then leaves at most these two private metadata files.
            for name in [
                AudioKind::Recording.saved(),
                AudioKind::Wave.saved(),
                AudioKind::Recording.moved(),
                AudioKind::Wave.moved(),
            ] {
                if pending
                    .optional_file(name)
                    .map_err(|_| RECOVERY_PENDING)?
                    .is_some()
                {
                    return Err(RECOVERY_PENDING.into());
                }
            }
            return self.remove_pending(&pending);
        }
        let plan = read_plan(&pending)?;
        let mut index = Index::open(config)?;
        let exists = index.paths(plan.id)?.is_some();
        let mut entries = Vec::with_capacity(plan.files.len());
        for (i, info) in plan.files.iter().enumerate() {
            let kind = if i == 0 {
                AudioKind::Recording
            } else {
                AudioKind::Wave
            };
            entries.push(self.entry(&info.path, kind)?);
        }
        if exists {
            if index.row_image(plan.id)? != read_bounded(&pending, ROW_IMAGE, MAX_METADATA + 4096)?
            {
                return Err(RECOVERY_PENDING.into());
            }
            // An uncommitted transaction never moved original paths. Remove
            // any partial backup links only after proving their originals remain.
            for (entry, expected) in entries.iter().zip(&plan.files) {
                let original = entry.dir.file(&entry.name).map_err(|_| RECOVERY_PENDING)?;
                expected.confirm(&original)?;
                if pending
                    .optional_file(entry.kind.moved())
                    .map_err(|_| RECOVERY_PENDING)?
                    .is_some()
                {
                    return Err(RECOVERY_PENDING.into());
                }
                if let Some(copy) = pending
                    .optional_file(entry.kind.saved())
                    .map_err(|_| RECOVERY_PENDING)?
                {
                    expected.confirm(&copy)?;
                    pending
                        .remove(entry.kind.saved(), 0)
                        .map_err(|_| RECOVERY_PENDING)?;
                }
            }
            pending.sync().map_err(|_| RECOVERY_PENDING)?;
            self.remove_pending(&pending)
        } else {
            if index.related_rows(plan.id)? {
                return Err(RECOVERY_PENDING.into());
            }
            let ids = verify_archive(&pending, &plan)?;
            ensure_unused(&mut index, self, plan.id, &ids)?;
            for (entry, expected) in entries.iter().zip(&plan.files) {
                complete_move(&pending, entry, expected)?;
            }
            let destination = format!("{}-{}", plan.id, plan.digest);
            if self
                .storage
                .optional_dir(&destination)
                .map_err(|_| RECOVERY_PENDING)?
                .is_some()
            {
                return Err(RECOVERY_PENDING.into());
            }
            self.storage
                .rename(PENDING, &self.storage, &destination)
                .map_err(|_| RECOVERY_PENDING)?;
            self.storage.sync().map_err(|_| RECOVERY_PENDING.to_owned())
        }
    }

    fn remove_pending(&self, pending: &Dir) -> Result<(), String> {
        // Finish the journal before removing the image it references.
        optional(pending.remove(MANIFEST, 0)).map_err(|_| RECOVERY_PENDING)?;
        pending.sync().map_err(|_| RECOVERY_PENDING)?;
        for name in [ROW_IMAGE, "manifest.tmp"] {
            optional(pending.remove(name, 0)).map_err(|_| RECOVERY_PENDING)?;
        }
        pending.sync().map_err(|_| RECOVERY_PENDING)?;
        self.storage
            .remove(PENDING, libc::AT_REMOVEDIR)
            .map_err(|_| RECOVERY_PENDING)?;
        self.storage.sync().map_err(|_| RECOVERY_PENDING.to_owned())
    }
}
fn uid() -> u32 {
    // SAFETY: geteuid takes no arguments.
    unsafe { libc::geteuid() }
}
fn check_owned_dir(dir: &Dir, dev: u64) -> Result<(), String> {
    let meta = dir.0.metadata().map_err(|_| RECOVERY_PENDING)?;
    if meta.dev() != dev || meta.uid() != uid() || meta.mode() & 0o7777 != 0o700 {
        return Err(RECOVERY_PENDING.into());
    }
    Ok(())
}

struct ArchivedFile {
    path: String,
    dev: u64,
    inode: u64,
}
impl ArchivedFile {
    fn confirm(&self, file: &File) -> Result<FileIdentity, String> {
        let found = file_identity(file).map_err(|_| RECOVERY_PENDING)?;
        if (found.dev, found.inode) != (self.dev, self.inode) {
            return Err(RECOVERY_PENDING.into());
        }
        Ok(found)
    }
}
struct Plan {
    id: i64,
    bytes: u64,
    digest: String,
    row_digest: String,
    files: Vec<ArchivedFile>,
}
impl Plan {
    fn encode(&self) -> String {
        let mut body = format!(
            "E1TRASH1\t{}\t{}\t{}\t{}\n",
            self.id, self.bytes, self.digest, self.row_digest
        );
        for file in &self.files {
            body.push_str(&format!("{}\t{}\t{}\n", file.dev, file.inode, file.path));
        }
        body
    }
}
fn read_bounded(dir: &Dir, name: &str, limit: usize) -> Result<String, String> {
    let file = dir.file(name).map_err(|_| RECOVERY_PENDING)?;
    let meta = file.metadata().map_err(|_| RECOVERY_PENDING)?;
    if !meta.is_file() || meta.nlink() != 1 || meta.uid() != uid() || meta.mode() & 0o7777 != 0o600
    {
        return Err(RECOVERY_PENDING.into());
    }
    let mut contents = String::new();
    file.take(limit as u64 + 1)
        .read_to_string(&mut contents)
        .map_err(|_| RECOVERY_PENDING)?;
    if contents.len() > limit {
        return Err(RECOVERY_PENDING.into());
    }
    Ok(contents)
}
fn read_plan(dir: &Dir) -> Result<Plan, String> {
    let data = read_bounded(dir, MANIFEST, 4096)?;
    let mut lines = data.lines();
    let header: Vec<_> = lines.next().ok_or(RECOVERY_PENDING)?.split('\t').collect();
    let ["E1TRASH1", id, bytes, digest, row_digest] = header.as_slice() else {
        return Err(RECOVERY_PENDING.into());
    };
    let id = id.parse::<i64>().map_err(|_| RECOVERY_PENDING)?;
    let bytes = bytes.parse::<u64>().map_err(|_| RECOVERY_PENDING)?;
    if id <= 0 || bytes == 0 || !is_digest(digest) || !is_digest(row_digest) {
        return Err(RECOVERY_PENDING.into());
    }
    let files: Vec<_> = lines
        .map(|line| {
            let fields: Vec<_> = line.split('\t').collect();
            let [dev, inode, path] = fields.as_slice() else {
                return Err(RECOVERY_PENDING);
            };
            Ok(ArchivedFile {
                dev: dev.parse().map_err(|_| RECOVERY_PENDING)?,
                inode: inode.parse().map_err(|_| RECOVERY_PENDING)?,
                path: (*path).to_owned(),
            })
        })
        .collect::<Result<_, _>>()?;
    match files.as_slice() {
        [mp3] => RecordingPaths::new(&mp3.path, None)?,
        [mp3, wav] => RecordingPaths::new(&mp3.path, Some(&wav.path))?,
        _ => return Err(RECOVERY_PENDING.into()),
    };
    let image = read_bounded(dir, ROW_IMAGE, MAX_METADATA + 4096)?;
    if hash_bytes(image.as_bytes()) != *row_digest {
        return Err(RECOVERY_PENDING.into());
    }
    Ok(Plan {
        id,
        bytes,
        digest: (*digest).into(),
        row_digest: (*row_digest).into(),
        files,
    })
}

fn verify_archive(dir: &Dir, plan: &Plan) -> Result<Vec<FileIdentity>, String> {
    let mut ids = Vec::with_capacity(plan.files.len());
    for (expected, kind) in plan
        .files
        .iter()
        .zip([AudioKind::Recording, AudioKind::Wave])
    {
        let file = dir.file(kind.saved()).map_err(|_| RECOVERY_PENDING)?;
        let meta = expected.confirm(&file)?;
        if meta.links > 2 || meta.bytes == 0 {
            return Err(RECOVERY_PENDING.into());
        }
        if kind == AudioKind::Recording && checksum(&file)? != (plan.bytes, plan.digest.clone()) {
            return Err(VERSION_MISMATCH.into());
        }
        ids.push(meta);
    }
    Ok(ids)
}

fn complete_move(pending: &Dir, entry: &Entry, expected: &ArchivedFile) -> Result<(), String> {
    let moved = entry.kind.moved();
    let backup = entry.kind.saved();
    if let Some(file) = pending.optional_file(moved).map_err(|_| RECOVERY_PENDING)? {
        // A prior attempt may have renamed the original before unlinking
        // this duplicate. Don't discard any entry of uncertain identity.
        expected.confirm(&file)?;
        pending.remove(moved, 0).map_err(|_| RECOVERY_PENDING)?;
    }
    let original = entry
        .dir
        .optional_file(&entry.name)
        .map_err(|_| RECOVERY_PENDING)?;
    if let Some(original) = original {
        let found = expected.confirm(&original)?;
        if found.links != 2 {
            return Err(RECOVERY_PENDING.into());
        }
        // Move before checking identity again so a concurrently substituted
        // original is retained and can be put back without clobbering.
        entry
            .dir
            .rename(&entry.name, pending, moved)
            .map_err(|_| RECOVERY_PENDING)?;
        let same = pending
            .file(moved)
            .ok()
            .and_then(|file| expected.confirm(&file).ok())
            .is_some();
        if !same {
            if pending.link(moved, &entry.dir, &entry.name).is_ok() && entry.dir.sync().is_ok() {
                let _ = pending.remove(moved, 0);
                let _ = pending.sync();
            }
            return Err(RECOVERY_PENDING.into());
        }
        entry.dir.sync().map_err(|_| RECOVERY_PENDING)?;
        pending.sync().map_err(|_| RECOVERY_PENDING)?;
        pending.remove(moved, 0).map_err(|_| RECOVERY_PENDING)?;
    }
    let file = pending.file(backup).map_err(|_| RECOVERY_PENDING)?;
    if expected.confirm(&file)?.links != 1 {
        return Err(RECOVERY_PENDING.into());
    }
    pending.sync().map_err(|_| RECOVERY_PENDING.to_owned())
}
fn ensure_unused(
    index: &mut Index,
    area: &Trash,
    id: i64,
    files: &[FileIdentity],
) -> Result<(), String> {
    // Check both WAV and MP3 references. Comparing inodes also catches the
    // recorder's /sdcard alias, redundant slashes, and known symlink aliases.
    let result = index.query(&format!(
        "SELECT hex(playbackPath), hex(waveFormPath) FROM record_table WHERE id<>{id};"
    ))?;
    for row in result.lines() {
        let (playback, wave) = row.split_once('|').ok_or(UNKNOWN_SCHEMA)?;
        for raw in [playback, wave] {
            let path = unhex(raw)?;
            if path.is_empty() || path.as_bytes().contains(&0) {
                continue;
            }
            let absolute = if let Some(relative) = path.strip_prefix("/sdcard/") {
                area.root_path.join(relative.trim_start_matches('/'))
            } else if path.starts_with('/') {
                PathBuf::from(path)
            } else {
                area.root_path.join(path)
            };
            if matches_file(&absolute, files) {
                return Err("recording audio is referenced by another index row".into());
            }
        }
    }
    if recordings_in_use(files)? {
        return Err("recording audio is in use on E1".into());
    }
    Ok(())
}
fn matches_file(path: &Path, files: &[FileIdentity]) -> bool {
    fs::metadata(path).is_ok_and(|meta| {
        files
            .iter()
            .any(|file| (file.dev, file.inode) == (meta.dev(), meta.ino()))
    })
}

pub(super) fn capture_idle() -> bool {
    matches!(recordings_in_use(&[]), Ok(false))
}

#[cfg(target_os = "linux")]
fn recordings_in_use(files: &[FileIdentity]) -> Result<bool, String> {
    // Device service runs as root and inspects all E1 processes. Linux unit
    // tests also run unprivileged and only inspect their own fixture process.
    const ERROR: &str = "could not inspect E1 recording activity";
    if cfg!(test) {
        return process_uses_recording(Path::new("/proc/self"), files);
    }
    for proc in fs::read_dir("/proc").map_err(|_| ERROR)? {
        let proc = proc.map_err(|_| ERROR)?;
        if proc
            .file_name()
            .as_encoded_bytes()
            .iter()
            .copied()
            .all(|b| b.is_ascii_digit())
            && process_uses_recording(&proc.path(), files)?
        {
            return Ok(true);
        }
    }
    Ok(false)
}
#[cfg(target_os = "linux")]
fn process_uses_recording(proc: &Path, files: &[FileIdentity]) -> Result<bool, String> {
    const ERROR: &str = "could not inspect E1 recording activity";
    let Some(fds) = optional(fs::read_dir(proc.join("fd"))).map_err(|_| ERROR)? else {
        return Ok(false);
    };
    for fd in fds {
        let fd = fd.map_err(|_| ERROR)?.path();
        if matches_file(&fd, files) {
            return Ok(true);
        }
        let target = optional(fs::read_link(fd)).map_err(|_| ERROR)?;
        if let Some(path) = target {
            let name = path.to_string_lossy();
            if name.starts_with("/dev/snd/pcm") && name.ends_with('c') {
                let idle_filter = path == Path::new("/dev/snd/pcmC7D1c")
                    && fs::read_link(proc.join("exe")).ok().as_deref()
                        == Some(Path::new("/usr/bin/eq_drc_process"))
                    && fs::read_to_string("/proc/asound/card7/id")
                        .is_ok_and(|id| id.trim() == "Loopback");
                if !idle_filter {
                    return Ok(true);
                }
            }
        }
    }
    Ok(false)
}
#[cfg(all(not(target_os = "linux"), test))]
fn recordings_in_use(_: &[FileIdentity]) -> Result<bool, String> {
    Ok(false)
}
#[cfg(all(not(target_os = "linux"), not(test)))]
fn recordings_in_use(_: &[FileIdentity]) -> Result<bool, String> {
    Err("recording activity can only be verified on E1".into())
}

#[cfg(test)]
pub(super) fn fixture_schema() -> String {
    let columns = RECORD_COLUMNS
        .split(',')
        .map(|column| match column {
            "id" => "id INTEGER PRIMARY KEY AUTOINCREMENT",
            "waveFormDuration" => "waveFormDuration INTEGER",
            "newState" => "newState INTEGER",
            "storageType" => "storageType INTEGER",
            "userId" => "userId TEXT",
            "createTime" => "createTime TEXT",
            "waveFormPath" => "waveFormPath TEXT",
            "playbackPath" => "playbackPath TEXT",
            _ => column,
        })
        .collect::<Vec<_>>()
        .join(",");
    let results = RESULT_COLUMNS.replace("sessionId,", "sessionId INTEGER,");
    format!("CREATE TABLE record_table ({columns}); CREATE TABLE result_table ({results});")
}

#[cfg(test)]
mod tests;
