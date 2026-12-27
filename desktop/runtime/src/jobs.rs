use crate::operation::{OperationGate, OperationLease};
use e1_desktop_core::Client;
use e1_transfer::{
    import_recording_with_resolver, Error, Progress, ProgressStage, TransferOptions,
    TransferRequest,
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CompletedFile {
    pub id: u64,
    pub path: PathBuf,
    pub imported: bool,
    pub sha256: String,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct JobSnapshot {
    pub preview: bool,
    pub files: Vec<CompletedFile>,
    pub run_id: u64,
    pub active: bool,
    pub choosing_directory: bool,
    pub state: &'static str,
    pub message: String,
    pub directory: String,
    pub current_filename: String,
    pub stage: ProgressStage,
    pub copied: u64,
    pub total: u64,
    pub attempt: u8,
    pub completed_count: usize,
    pub total_count: usize,
    pub can_retry: bool,
    pub device_busy: bool,
    pub device_operation: Option<&'static str>,
}

#[derive(Clone)]
pub struct BatchRun {
    id: u64,
    directory: PathBuf,
    ids: Vec<u64>,
    expected: Option<Vec<e1_desktop_core::Recording>>,
    cancelled: Arc<AtomicBool>,
    _operation: OperationLease,
}

struct Inner {
    snapshot: JobSnapshot,
    directory: PathBuf,
    remaining: Vec<u64>,
    cancelled: Arc<AtomicBool>,
    generation: u64,
    choice_operation: Option<OperationLease>,
}

#[derive(Clone)]
pub struct JobManager {
    inner: Arc<Mutex<Inner>>,
    preferences: Option<PathBuf>,
    gate: Arc<OperationGate>,
}

#[derive(Serialize, Deserialize)]
struct ArchivePreferences {
    directory: PathBuf,
}

fn idle(directory: &Path) -> JobSnapshot {
    JobSnapshot {
        run_id: 0,
        preview: false,
        files: Vec::new(),
        active: false,
        choosing_directory: false,
        state: "idle",
        message: "选择录音并导入到当前目录。".into(),
        directory: directory.to_string_lossy().into_owned(),
        current_filename: String::new(),
        stage: ProgressStage::Preparing,
        copied: 0,
        total: 0,
        attempt: 0,
        completed_count: 0,
        total_count: 0,
        can_retry: false,
        device_busy: false,
        device_operation: None,
    }
}

impl JobManager {
    pub fn new(default_directory: PathBuf, preferences: Option<PathBuf>) -> Self {
        let directory = preferences
            .as_ref()
            .and_then(|path| fs::read(path).ok())
            .filter(|bytes| bytes.len() <= 64 * 1024)
            .and_then(|bytes| serde_json::from_slice::<ArchivePreferences>(&bytes).ok())
            .map(|settings| settings.directory)
            .filter(|path| {
                path.is_absolute() && (path.is_dir() || e1_transfer::volume_missing(path))
            })
            .unwrap_or(default_directory);
        Self {
            inner: Arc::new(Mutex::new(Inner {
                snapshot: idle(&directory),
                directory,
                remaining: Vec::new(),
                cancelled: Arc::new(AtomicBool::new(false)),
                generation: 0,
                choice_operation: None,
            })),
            preferences,
            gate: Arc::new(OperationGate::default()),
        }
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|error| error.into_inner())
    }

    pub fn from_default() -> Self {
        let music = dirs::audio_dir()
            .or_else(|| dirs::home_dir().map(|path| path.join("Music")))
            .unwrap_or_else(std::env::temp_dir);
        let name = if cfg!(target_os = "windows") {
            "E1"
        } else {
            "SogouE1"
        };
        let preferences =
            dirs::data_local_dir().map(|path| path.join("SogouE1/desktop-settings.json"));
        Self::new(music.join(name), preferences)
    }

    pub fn snapshot(&self) -> JobSnapshot {
        let inner = self.lock();
        let mut snapshot = inner.snapshot.clone();
        snapshot.run_id = inner.generation;
        drop(inner);
        snapshot.device_operation = self.gate.active_kind();
        snapshot.device_busy = snapshot.device_operation.is_some();
        snapshot
    }

    pub fn busy(&self) -> bool {
        self.gate.busy()
    }

    pub fn gate(&self) -> Arc<OperationGate> {
        self.gate.clone()
    }
    pub fn operation(&self, kind: &'static str) -> Result<OperationLease, String> {
        self.gate.acquire(kind)
    }

    fn reserve(&self, inner: &mut Inner, ids: Vec<u64>) -> Result<BatchRun, String> {
        if inner.snapshot.active || inner.snapshot.choosing_directory {
            return Err("已有导入任务或目录选择操作，请稍后再试。".into());
        }
        let ids: Vec<_> = ids
            .into_iter()
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        if ids.is_empty()
            || ids.len() > 1000
            || ids.iter().any(|id| *id == 0 || *id > i64::MAX as u64)
        {
            return Err("请选择有效的录音编号，每批最多 1000 条。".into());
        }
        let operation = self.operation("import")?;
        inner.generation += 1;
        inner.cancelled = Arc::new(AtomicBool::new(false));
        inner.remaining = ids.clone();
        inner.snapshot = idle(&inner.directory);
        inner.snapshot.run_id = inner.generation;
        inner.snapshot.active = true;
        inner.snapshot.state = "running";
        inner.snapshot.total_count = ids.len();
        inner.snapshot.message = "正在重新读取设备清单并检查所选录音。".into();
        Ok(BatchRun {
            id: inner.generation,
            directory: inner.directory.clone(),
            ids,
            expected: None,
            cancelled: inner.cancelled.clone(),
            _operation: operation,
        })
    }

    pub fn begin(&self, ids: Vec<u64>) -> Result<BatchRun, String> {
        let mut inner = self.lock();
        Self::check_volume(&inner.directory)?;
        self.reserve(&mut inner, ids)
    }

    /// The Windows host holds an open handle to this exact directory while
    /// the batch runs. Never infer another destination from a saved path.
    #[cfg(any(windows, test))]
    pub(crate) fn begin_selected(
        &self,
        directory: PathBuf,
        selected: Vec<e1_desktop_core::Recording>,
    ) -> Result<BatchRun, String> {
        if !directory.is_absolute() || !directory.is_dir() {
            return Err("同步目录不可用，请接回原磁盘或重新选择。".into());
        }
        let mut inner = self.lock();
        let mut run = self.reserve(&mut inner, selected.iter().map(|r| r.id).collect())?;
        run.expected = Some(selected);
        inner.snapshot.directory = directory.to_string_lossy().into_owned();
        inner.directory = directory.clone();
        run.directory = directory;
        Ok(run)
    }

    fn check_volume(directory: &Path) -> Result<(), String> {
        if e1_transfer::volume_missing(directory) {
            return Err("同步磁盘或文件夹不可用。请接回原磁盘或在设置中重新选择目录。".into());
        }
        Ok(())
    }

    #[cfg(target_os = "macos")]
    pub(crate) fn preview(&self, id: u64) -> Result<BatchRun, String> {
        use std::os::unix::fs::DirBuilderExt;
        let directory = dirs::cache_dir()
            .ok_or("无法打开缓存目录。")?
            .join("dev.e1local.companion/Preview");
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&directory)
            .map_err(|_| "无法创建试听缓存。")?;
        let mut inner = self.lock();
        let mut run = self.reserve(&mut inner, vec![id])?;
        run.directory = directory;
        inner.snapshot.preview = true;
        Ok(run)
    }

    pub fn retry(&self) -> Result<BatchRun, String> {
        let mut inner = self.lock();
        if !inner.snapshot.can_retry {
            return Err("当前没有可重试的未完成录音。".into());
        }
        Self::check_volume(&inner.directory)?;
        let ids = inner.remaining.clone();
        self.reserve(&mut inner, ids)
    }

    pub fn cancel(&self) -> JobSnapshot {
        self.cancel_run(None)
    }

    pub(crate) fn cancel_run(&self, run_id: Option<u64>) -> JobSnapshot {
        let mut inner = self.lock();
        if inner.snapshot.active && run_id.is_none_or(|id| id == inner.generation) {
            inner.cancelled.store(true, Ordering::Relaxed);
            inner.snapshot.state = "cancelling";
            inner.snapshot.message =
                "正在取消；当前网络读取可能需要数秒结束，部分文件将保留。".into();
        }
        inner.snapshot.clone()
    }

    pub fn begin_choosing(&self) -> Result<(), String> {
        let mut inner = self.lock();
        if inner.snapshot.active || inner.snapshot.choosing_directory {
            return Err("任务进行中，请完成或取消后再选择目录。".into());
        }
        let operation = self.operation("directory")?;
        inner.snapshot.choosing_directory = true;
        inner.choice_operation = Some(operation);
        Ok(())
    }

    pub fn finish_choosing(&self, directory: Option<PathBuf>) -> Result<JobSnapshot, String> {
        let mut inner = self.lock();
        inner.snapshot.choosing_directory = false;
        let _operation = inner.choice_operation.take();
        if let Some(path) = directory {
            self.change_directory(&mut inner, path)?;
        }
        Ok(inner.snapshot.clone())
    }

    pub fn set_directory(&self, directory: PathBuf) -> Result<JobSnapshot, String> {
        let _operation = self.operation("directory")?;
        let mut inner = self.lock();
        if inner.snapshot.active || inner.snapshot.choosing_directory {
            return Err("任务进行中，不能更改归档目录。".into());
        }
        self.change_directory(&mut inner, directory)?;
        Ok(inner.snapshot.clone())
    }

    fn change_directory(&self, inner: &mut Inner, directory: PathBuf) -> Result<(), String> {
        Self::check_volume(&directory)?;
        if !directory.is_absolute() || !directory.is_dir() {
            return Err("所选目录不可用，请重新选择。".into());
        }
        if let Some(path) = &self.preferences {
            save_preferences(path, &directory)?;
        }
        inner.directory = directory;
        inner.generation += 1;
        inner.remaining.clear();
        inner.snapshot = idle(&inner.directory);
        inner.snapshot.run_id = inner.generation;
        Ok(())
    }

    fn file_started(&self, run: &BatchRun, name: &str) {
        let mut inner = self.lock();
        if inner.generation != run.id {
            return;
        }
        inner.snapshot.current_filename = name.to_owned();
        if !run.cancelled.load(Ordering::Relaxed) {
            inner.snapshot.message = "正在导入并校验当前录音。".into();
        }
        inner.snapshot.stage = ProgressStage::Preparing;
        inner.snapshot.copied = 0;
        inner.snapshot.total = 0;
    }

    fn progress(&self, run: &BatchRun, progress: Progress) {
        let mut inner = self.lock();
        if inner.generation != run.id {
            return;
        }
        inner.snapshot.stage = progress.stage;
        inner.snapshot.copied = progress.copied;
        inner.snapshot.total = progress.total;
        inner.snapshot.attempt = progress.attempt;
        if !run.cancelled.load(Ordering::Relaxed) {
            inner.snapshot.message = match progress.stage {
                ProgressStage::Retrying => {
                    "连接中断，正在自动等待已配对 E1 恢复连接；已保留部分文件，可取消。"
                }
                ProgressStage::Preparing => "正在验证连接并准备文件信息；已有部分文件将保留。",
                ProgressStage::Transferring => "正在导入并校验当前录音。",
                ProgressStage::Verifying => "正在校验完整录音。",
                ProgressStage::Complete => "当前录音已校验。",
            }
            .into();
        }
    }

    fn file_completed(&self, run: &BatchRun, id: u64, outcome: e1_transfer::ImportOutcome) {
        let mut inner = self.lock();
        if inner.generation != run.id {
            return;
        }
        inner.remaining.retain(|current| *current != id);
        inner.snapshot.completed_count += 1;
        inner.snapshot.files.push(CompletedFile {
            id,
            path: outcome.path,
            imported: matches!(outcome.disposition, e1_transfer::Disposition::Imported),
            sha256: outcome.sha256,
        });
    }

    pub fn fail(&self, id: u64, message: &str, cancelled: bool) {
        let mut inner = self.lock();
        if inner.generation != id {
            return;
        }
        inner.snapshot.active = false;
        inner.snapshot.state = if cancelled { "cancelled" } else { "failed" };
        inner.snapshot.message = message.to_owned();
        inner.snapshot.can_retry = !inner.snapshot.preview && !inner.remaining.is_empty();
    }

    fn complete(&self, run: &BatchRun) {
        let mut inner = self.lock();
        if inner.generation != run.id {
            return;
        }
        inner.snapshot.active = false;
        inner.snapshot.state = "complete";
        inner.snapshot.can_retry = false;
        inner.snapshot.message = format!(
            "本批 {} 条录音已完成校验并保存在当前目录。",
            inner.snapshot.completed_count
        );
    }
}

fn save_preferences(path: &Path, directory: &Path) -> Result<(), String> {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let result = (|| -> std::io::Result<()> {
        fs::create_dir_all(path.parent().ok_or(std::io::ErrorKind::InvalidInput)?)?;
        let temporary = path.with_extension(format!(
            "{}.{}.tmp",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let write_result = (|| -> std::io::Result<()> {
            let mut file = options.open(&temporary)?;
            file.write_all(&serde_json::to_vec(&ArchivePreferences {
                directory: directory.to_path_buf(),
            })?)?;
            file.sync_all()?;
            drop(file);
            fs::rename(&temporary, path)
        })();
        if write_result.is_err() {
            let _ = fs::remove_file(&temporary);
        }
        write_result
    })();
    result.map_err(|_| "无法保存归档目录设置，请检查本机设置目录的访问权限。".to_owned())
}

fn transfer_failure(error: Error) -> (&'static str, bool) {
    match error {
        Error::Cancelled => ("已取消；可恢复的部分文件已保留，可重试未完成录音。", true),
        Error::RetryExhausted { .. } => (
            "连接中断，已保留部分文件。请恢复连接后重试未完成录音。",
            false,
        ),
        Error::ChecksumMismatch => ("完整文件校验失败，未产生成品。请重试。", false),
        Error::Busy => ("另一个进程正在使用此归档目录，请稍后重试。", false),
        Error::PartialConflict(_) => (
            "目录中的部分文件与此任务不一致，已保留。请选择其他目录或检查这些文件后重试。",
            false,
        ),
        Error::AtomicPublish(_) => (
            "当前目录不能安全提交文件，部分文件已保留。请检查目录或改用本地文件系统。",
            false,
        ),
        Error::Io(_) => ("无法读写归档目录，请检查空间与访问权限后重试。", false),
        Error::Core(_) => (
            "设备读取失败，请检查连接、设备身份和服务版本后重试。",
            false,
        ),
        Error::InvalidInput(_) => ("设备录音不符合安全导入要求，请刷新清单后重试。", false),
    }
}

#[cfg(test)]
fn run_batch(
    manager: &JobManager,
    run: &BatchRun,
    client: &Client,
    fingerprint: &str,
    options: TransferOptions,
) {
    run_batch_with_resolver(
        manager,
        run,
        client,
        fingerprint,
        options,
        |_| {},
        |previous| Ok(previous.clone()),
    );
}

fn run_batch_with_resolver(
    manager: &JobManager,
    run: &BatchRun,
    client: &Client,
    fingerprint: &str,
    options: TransferOptions,
    on_list: impl FnOnce(&e1_desktop_core::RecordingList),
    mut resolve: impl FnMut(&Client) -> e1_desktop_core::Result<Client>,
) {
    if run.cancelled.load(Ordering::Relaxed) {
        manager.fail(run.id, "已取消，未完成录音可重试。", true);
        return;
    }
    let list = match client.list_recordings() {
        Ok(list) => list,
        Err(_) => {
            if run.cancelled.load(Ordering::Relaxed) {
                manager.fail(run.id, "已取消，未完成录音可重试。", true);
            } else {
                manager.fail(run.id, "无法重新读取设备清单，请恢复连接后重试。", false);
            }
            return;
        }
    };
    on_list(&list);
    let mut recordings = Vec::new();
    for id in &run.ids {
        match list
            .items
            .iter()
            .find(|item| item.id == *id && item.completed && item.local && item.selectable)
        {
            Some(item) if run.expected.as_ref().is_none_or(|rows| rows.contains(item)) => {
                recordings.push(item)
            }
            _ => {
                manager.fail(
                    run.id,
                    "所选录音已变化或不符合导入条件，请刷新清单后重新选择。",
                    false,
                );
                return;
            }
        }
    }
    for recording in recordings {
        manager.file_started(run, &recording.filename);
        match import_recording_with_resolver(
            client,
            TransferRequest {
                fingerprint,
                recording,
                directory: &run.directory,
            },
            options,
            &run.cancelled,
            |progress| manager.progress(run, progress),
            &mut resolve,
        ) {
            Ok(outcome) => manager.file_completed(run, recording.id, outcome),
            Err(error) => {
                let (message, cancelled) = if run.cancelled.load(Ordering::Relaxed) {
                    ("已取消；可恢复的部分文件已保留，可重试未完成录音。", true)
                } else {
                    transfer_failure(error)
                };
                manager.fail(run.id, message, cancelled);
                return;
            }
        }
    }
    manager.complete(run);
}

pub fn run_saved_batch(manager: JobManager, run: BatchRun) {
    let pairing = crate::connection::default_pairing_path()
        .ok_or_else(|| "当前平台没有可用配对目录。".to_owned())
        .and_then(|path| crate::connection::import_context(&path));
    run_bound_batch(manager, run, pairing)
}

pub(crate) fn run_bound_batch(
    manager: JobManager,
    run: BatchRun,
    pairing: Result<crate::connection::ImportContext, String>,
) {
    match pairing {
        Ok(context) => match context.initial(&|| run.cancelled.load(Ordering::Relaxed)) {
            Ok(client) => run_batch_with_resolver(
                &manager,
                &run,
                &client,
                &context.fingerprint,
                TransferOptions::default(),
                |list| context.record_list(&client, list),
                |previous| context.reconnect(previous, &|| run.cancelled.load(Ordering::Relaxed)),
            ),
            Err(error) => manager.fail(
                run.id,
                &crate::connection::resolution_message(error),
                run.cancelled.load(Ordering::Relaxed),
            ),
        },
        Err(message) => manager.fail(run.id, &message, false),
    }
}

pub fn spawn(manager: JobManager, run: BatchRun) {
    let fallback = manager.clone();
    let id = run.id;
    crate::background(
        move || run_saved_batch(manager, run),
        move || {
            fallback.fail(id, "导入任务意外结束，未完成录音可重试。", false);
        },
    );
}

#[cfg(test)]
mod tests;
