use super::{
    default_pairing_path, failure_status, load_pairing, resolution::EndpointResolver, Pairing,
};
use e1_desktop_core::{
    Client, Error, Recording, RecordingStat, TrashRejection, MAX_RECORDING_BYTES,
};
use std::io::ErrorKind;
use std::path::Path;
use std::time::{Duration, Instant};

mod backup;
pub(crate) use backup::LocalBackup;

const CANCELLED: &str = "已取消移除。Mac 副本已保留。";
const BACKUP_CHANGED: &str = "Mac 副本或保存位置已变化，未向 E1 发出移除请求。";
const UNCERTAIN: &str =
    "无法确认 E1 上的移除结果。Mac 副本已保留，请刷新录音库核对，不要直接重试。";
const CONNECTION_TIMEOUT_SECS: u64 = 5;
const READ_RETRY_DELAY: Duration = Duration::from_millis(150);
// Leave one second for backoff and scheduling after a connection timeout.
const READ_RETRY_WINDOW: Duration = Duration::from_secs(CONNECTION_TIMEOUT_SECS + 1);

#[derive(Debug)]
pub(crate) struct TrashFailure {
    pub(crate) message: String,
    pub(crate) requires_refresh: bool,
}

impl TrashFailure {
    fn unconfirmed() -> Self {
        Self {
            message: UNCERTAIN.into(),
            requires_refresh: true,
        }
    }
}

impl From<&str> for TrashFailure {
    fn from(message: &str) -> Self {
        message.to_owned().into()
    }
}

impl From<String> for TrashFailure {
    fn from(message: String) -> Self {
        Self {
            message,
            requires_refresh: false,
        }
    }
}

fn read_retry_fits(elapsed: Duration) -> bool {
    elapsed < READ_RETRY_WINDOW.saturating_sub(READ_RETRY_DELAY)
}

fn read_only<T>(
    cancelled: &dyn Fn() -> bool,
    mut read: impl FnMut() -> e1_desktop_core::Result<T>,
) -> e1_desktop_core::Result<T> {
    let check_cancelled = || {
        if cancelled() {
            Err(Error::Io(ErrorKind::Interrupted.into()))
        } else {
            Ok(())
        }
    };
    check_cancelled()?;
    let started = Instant::now();
    let result = read();
    check_cancelled()?;
    // Each read authenticates a fresh connection to the same paired recorder.
    // Retry only an early transport failure so a full STAT timeout never repeats.
    if let Err(Error::Io(error)) = &result {
        let transient = matches!(
            error.kind(),
            ErrorKind::UnexpectedEof
                | ErrorKind::ConnectionAborted
                | ErrorKind::ConnectionReset
                | ErrorKind::ConnectionRefused
                | ErrorKind::NotConnected
                | ErrorKind::BrokenPipe
                | ErrorKind::HostUnreachable
                | ErrorKind::NetworkUnreachable
                | ErrorKind::TimedOut
                | ErrorKind::WouldBlock
        );
        if transient && read_retry_fits(started.elapsed()) {
            let resume = Instant::now() + READ_RETRY_DELAY;
            while Instant::now() < resume {
                check_cancelled()?;
                std::thread::sleep(
                    resume
                        .saturating_duration_since(Instant::now())
                        .min(Duration::from_millis(25)),
                );
            }
            check_cancelled()?;
            if started.elapsed() < READ_RETRY_WINDOW {
                let retried = read();
                check_cancelled()?;
                return retried;
            }
        }
    }
    result
}

fn classify_preflight_error(error: Error, step: &str) -> TrashFailure {
    let reason = match error {
        Error::Io(error) if error.kind() == ErrorKind::Interrupted => return CANCELLED.into(),
        Error::Io(error) if error.kind() == ErrorKind::PermissionDenied => "连接权限不足",
        Error::Io(_) => "连接中断或超时",
        Error::Authentication => "无法验证设备身份",
        Error::Remote(_) => "设备拒绝读取，请刷新录音库",
        _ => "设备响应异常，请刷新录音库",
    };
    format!("{step}{reason}。未向 E1 发出移除请求，Mac 副本已保留。").into()
}

fn classify_command_error(error: Error) -> TrashFailure {
    match error {
        Error::InvalidInput(_) => "录音副本或保存位置已变化，本次未向 E1 发出移除请求。".into(),
        Error::Remote(response) => {
            let Some(reason) = TrashRejection::from_response(&response) else {
                return TrashFailure::unconfirmed();
            };
            let reason = match reason {
                TrashRejection::InvalidRequest => "E1 未接受本次移除请求，请刷新清单",
                TrashRejection::Busy => "E1 正在使用录音或麦克风，请结束后再试",
                TrashRejection::VersionChanged => "E1 上的录音或版本已变化，请刷新清单",
                TrashRejection::NotReady => "此录音未结束或不符合设备端移除条件",
                TrashRejection::LinkedTranscript => "此录音关联转录内容，E1 保留了录音和转录",
                TrashRejection::UnsupportedIndex => "当前 E1 固件的录音索引格式暂不支持移除",
                TrashRejection::UnsupportedStorage => "此录音的文件布局或设备隔离区暂不支持移除",
                TrashRejection::Unavailable => "E1 无法安全读取此录音，已拒绝移除",
            };
            format!("{reason}。Mac 副本已保留。").into()
        }
        _ => TrashFailure::unconfirmed(),
    }
}

fn load_setup_pairing(path: &Path, expected_setup: &str) -> Result<Pairing, String> {
    let pairing = load_pairing(path).map_err(|error| failure_status(error).message.to_owned())?;
    if pairing.setup_id() != expected_setup {
        return Err("配对已更改。请刷新录音库后重新确认，Mac 副本已保留。".into());
    }
    if pairing.tls.is_none() {
        return Err("此操作需要已验证的加密配对。Mac 副本已保留。".into());
    }
    Ok(pairing)
}

pub(crate) fn move_to_trash(
    setup: &str,
    expected: &Recording,
    digest: &str,
    backup: &LocalBackup,
    archive: &Path,
    cancelled: &dyn Fn() -> bool,
) -> Result<(), TrashFailure> {
    if cancelled() {
        return Err(CANCELLED.into());
    }
    if backup.path(archive).is_none() {
        return Err(BACKUP_CHANGED.into());
    }
    let path =
        default_pairing_path().ok_or_else(|| "找不到本机配对目录。Mac 副本已保留。".to_owned())?;
    let pairing = load_setup_pairing(&path, setup)?;
    let resolver = EndpointResolver::new(pairing, Duration::from_secs(CONNECTION_TIMEOUT_SECS));
    let client = resolver
        .resolve(resolver.cached(), cancelled)
        .map_err(|_| {
            if cancelled() {
                CANCELLED.to_owned()
            } else {
                "无法验证到 E1 的加密连接。Mac 副本已保留。".to_owned()
            }
        })?
        .with_file_preparation_timeout(super::IMPORT_FILE_PREPARATION_TIMEOUT)
        .map_err(|_| "无法检查录音版本。Mac 副本已保留。".to_owned())?;
    trash_on_client(&client, expected, digest, backup, archive, cancelled)
}

fn trash_on_client(
    client: &Client,
    expected: &Recording,
    digest: &str,
    backup: &LocalBackup,
    archive: &Path,
    cancelled: &dyn Fn() -> bool,
) -> Result<(), TrashFailure> {
    if cancelled() {
        return Err(CANCELLED.into());
    }
    if !client.is_secure() {
        return Err("此操作需要已验证的加密配对。Mac 副本已保留。".into());
    }
    if !(1..=i64::MAX as u64).contains(&expected.id)
        || !expected.completed
        || !expected.local
        || !expected.selectable
        || !(1..=MAX_RECORDING_BYTES).contains(&expected.size_bytes)
        || digest.len() != 64
        || !digest
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
    {
        return Err("录音或已校验副本的信息无效。Mac 副本已保留。".into());
    }

    let list = read_only(cancelled, || client.list_recordings())
        .map_err(|error| classify_preflight_error(error, "读取录音清单时"))?;
    if !list.trash_supported {
        return Err("E1 的设备服务尚未支持此操作。Mac 副本已保留。".into());
    }
    let mut matches = list.items.iter().filter(|item| item.id == expected.id);
    if matches.next() != Some(expected) || matches.next().is_some() {
        return Err("录音清单已更改。请刷新清单后重新确认，Mac 副本已保留。".into());
    }

    let version = RecordingStat {
        size: expected.size_bytes,
        sha256: digest.to_owned(),
    };
    let actual = read_only(cancelled, || client.stat(expected.id))
        .map_err(|error| classify_preflight_error(error, "核对 E1 源文件时"))?;
    if actual != version {
        return Err("E1 源文件与 Mac 副本版本不一致。Mac 副本已保留。".into());
    }
    if cancelled() {
        return Err(CANCELLED.into());
    }

    // The remote STAT may outlast the mounted volume or the selected copy.
    // Hash the local file now, keep the descriptor alive, and check its
    // namespace again after the mutation connection has authenticated.
    let verified = backup.verify(archive, &version, cancelled).map_err(|_| {
        if cancelled() {
            CANCELLED
        } else {
            BACKUP_CHANGED
        }
    })?;
    // Authentication can fail before any mutation bytes are sent.
    let mut may_have_sent = false;
    client
        .trash_recording_checked(expected.id, &version, || {
            if cancelled() {
                return Err(Error::InvalidInput("trash cancelled"));
            }
            if !verified.still_current() {
                return Err(Error::InvalidInput("local trash backup changed"));
            }
            may_have_sent = true;
            Ok(())
        })
        .map_err(|error| match error {
            Error::InvalidInput("trash cancelled") => CANCELLED.into(),
            Error::InvalidInput("local trash backup changed") => BACKUP_CHANGED.into(),
            _ if !may_have_sent => "加密连接未建立，未向 E1 发出移除请求。".into(),
            other => classify_command_error(other),
        })?;
    // Never replay a sent mutation and keep the Mac copy if its outcome is
    // uncertain.
    let updated = read_only(cancelled, || client.list_recordings())
        .map_err(|_| TrashFailure::unconfirmed())?;
    if updated.items.iter().any(|item| item.id == expected.id) {
        return Err(TrashFailure::unconfirmed());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{ErrorKind, Read, Write};
    use std::net::{TcpListener, TcpStream};
    use std::os::unix::fs::MetadataExt;
    use std::sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    };
    use std::thread;
    use std::time::{Instant, SystemTime};

    const DIGEST: &str = "a186000422feab857329c684e9fe91412b1a5db084100b37a98cfc95b62aa867";

    fn fixture_backup() -> (tempfile::TempDir, LocalBackup) {
        let folder = tempfile::tempdir().unwrap();
        let directory = folder.path().metadata().unwrap();
        let filename = "mac-copy.mp3";
        let path = folder.path().join(filename);
        std::fs::write(&path, b"test-data").unwrap();
        let file = path.metadata().unwrap();
        let backup = LocalBackup {
            directory: folder.path().to_path_buf(),
            filename: filename.into(),
            device: directory.dev(),
            directory_inode: directory.ino(),
            file_inode: file.ino(),
            volume_id: None,
        };
        (folder, backup)
    }

    fn trash_fixture_on(
        client: &Client,
        expected: &Recording,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<(), TrashFailure> {
        let (folder, backup) = fixture_backup();
        trash_on_client(client, expected, DIGEST, &backup, folder.path(), cancelled)
    }

    fn recording() -> Recording {
        Recording {
            id: 56,
            filename: "fixture-private-name.mp3".into(),
            created: "2026-01-01".into(),
            duration_seconds: 6,
            completed: true,
            local: true,
            selectable: true,
            size_bytes: 9,
        }
    }

    fn recordings_response(supported: bool, items: Vec<Recording>) -> Option<String> {
        let body = serde_json::json!({
            "count": items.len(),
            "completed": items.len(),
            "local": items.len(),
            "trashSupported": supported,
            "items": items
        })
        .to_string();
        Some(format!("OK {}\n{body}", body.len()))
    }

    fn stat_response(sha256: &str) -> Option<String> {
        Some(format!("OK 9 {sha256}\n"))
    }

    fn trash_response() -> Option<String> {
        Some(format!("OK TRASHED 56 9 {DIGEST}\n"))
    }

    fn accept_with_timeout(listener: &TcpListener) -> TcpStream {
        let expires = Instant::now() + Duration::from_secs(2);
        loop {
            match listener.accept() {
                Ok((socket, _)) => return socket,
                Err(error) if error.kind() == ErrorKind::WouldBlock && Instant::now() < expires => {
                    thread::sleep(Duration::from_millis(1))
                }
                Err(error) => panic!("TLS fixture did not receive request: {error}"),
            }
        }
    }

    fn with_peer(
        responses: Vec<(&'static str, Option<String>)>,
        action: impl FnOnce(&Client) -> Result<(), TrashFailure>,
    ) -> Result<(), TrashFailure> {
        with_peer_observer(responses, |_| {}, action)
    }

    fn with_peer_observer(
        responses: Vec<(&'static str, Option<String>)>,
        observe: impl Fn(&str) + Send + 'static,
        action: impl FnOnce(&Client) -> Result<(), TrashFailure>,
    ) -> Result<(), TrashFailure> {
        let keys = e1_pairing::issue(&"ab".repeat(32), SystemTime::now()).unwrap();
        let identity =
            e1_tls::ServerIdentity::new(vec![keys.leaf_der.clone()], keys.server_pkcs8().to_vec())
                .unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let client = Client::new_secure(
            listener.local_addr().unwrap(),
            &"11".repeat(32),
            Duration::from_secs(2),
            &keys.ca_der,
            &keys.server_name,
        )
        .unwrap();
        let incoming = listener.try_clone().unwrap();
        let peer = thread::spawn(move || {
            for (wanted, reply) in responses {
                let socket = accept_with_timeout(&incoming);
                if wanted == "DISCONNECT_BEFORE_TLS" {
                    drop(socket);
                    continue;
                }
                let mut stream = identity.accept(socket, Duration::from_secs(1)).unwrap();
                if wanted == "AUTHENTICATE_WITHOUT_COMMAND" {
                    crate::connection::tests::authenticate_fixture(&mut stream, || observe(wanted));
                    match stream.read(&mut [0]) {
                        Ok(0) => {}
                        Err(error)
                            if matches!(
                                error.kind(),
                                ErrorKind::UnexpectedEof | ErrorKind::ConnectionReset
                            ) => {}
                        result => panic!("client attempted an E1 mutation: {result:?}"),
                    }
                    continue;
                }
                let actual = crate::connection::tests::authenticated_command(&mut stream);
                if wanted == "TRASH" {
                    assert_eq!(actual, format!("TRASH 56 9 {DIGEST}"));
                } else {
                    assert_eq!(actual, wanted);
                }
                observe(&actual);
                if let Some(reply) = reply {
                    stream.write_all(reply.as_bytes()).unwrap();
                    stream.flush().unwrap();
                }
            }
        });
        let result = action(&client);
        peer.join().unwrap();
        assert_eq!(listener.accept().unwrap_err().kind(), ErrorKind::WouldBlock);
        result
    }

    #[test]
    fn trash_preflight_requires_capability_and_one_exact_recording() {
        let expected = recording();
        let mut newer = expected.clone();
        newer.filename = "different-private-name.mp3".into();
        for (supported, items) in [
            (false, vec![expected.clone()]),
            (true, vec![]),
            (true, vec![newer]),
            (true, vec![expected.clone(), expected.clone()]),
        ] {
            let failure = with_peer(
                vec![("LIST", recordings_response(supported, items))],
                |client| trash_fixture_on(client, &expected, &|| false),
            )
            .unwrap_err();
            assert!(failure.message.contains("Mac"));
            assert!(!failure.message.contains("private-name"));
        }
    }

    #[test]
    fn trash_rejects_a_changed_source_hash_before_mutating() {
        let expected = recording();
        let failure = with_peer(
            vec![
                ("LIST", recordings_response(true, vec![expected.clone()])),
                ("STAT 56", stat_response(&"bc".repeat(32))),
            ],
            |client| trash_fixture_on(client, &expected, &|| false),
        )
        .unwrap_err();
        assert!(failure.message.contains("源文件"));
        assert!(!failure.message.contains(&"bc".repeat(32)));
    }

    #[test]
    fn trash_does_not_mutate_if_the_mac_backup_changes_during_remote_stat() {
        let (folder, backup) = fixture_backup();
        let changed = folder.path().join(&backup.filename);
        let expected = recording();
        let failure = with_peer_observer(
            vec![
                ("LIST", recordings_response(true, vec![expected.clone()])),
                ("STAT 56", stat_response(DIGEST)),
            ],
            move |command| {
                if command == "STAT 56" {
                    std::fs::write(&changed, b"bad-bytes").unwrap();
                }
            },
            |client| trash_on_client(client, &expected, DIGEST, &backup, folder.path(), &|| false),
        )
        .unwrap_err();
        assert!(failure.message.contains("保存位置"));
        assert!(!failure.requires_refresh);
    }

    #[test]
    fn trash_rechecks_backup_after_authenticating_the_mutation_connection() {
        let (folder, backup) = fixture_backup();
        let existing = folder.path().join(&backup.filename);
        let renamed = folder.path().join("original.mp3");
        let expected = recording();
        let failure = with_peer_observer(
            vec![
                ("LIST", recordings_response(true, vec![expected.clone()])),
                ("STAT 56", stat_response(DIGEST)),
                ("AUTHENTICATE_WITHOUT_COMMAND", None),
            ],
            move |command| {
                if command == "AUTHENTICATE_WITHOUT_COMMAND" {
                    std::fs::rename(&existing, &renamed).unwrap();
                    std::fs::write(&existing, b"test-data").unwrap();
                }
            },
            |client| trash_on_client(client, &expected, DIGEST, &backup, folder.path(), &|| false),
        )
        .unwrap_err();
        assert_eq!(failure.message, BACKUP_CHANGED);
        assert!(!failure.requires_refresh);
    }

    #[test]
    fn backup_requires_the_configured_archive_and_rejects_links() {
        let (folder, mut backup) = fixture_backup();
        let alternate = tempfile::tempdir().unwrap();
        let version = RecordingStat {
            size: 9,
            sha256: DIGEST.into(),
        };
        assert!(backup
            .verify(alternate.path(), &version, &|| false)
            .is_err());

        let original = folder.path().join(&backup.filename);
        let elsewhere = alternate.path().join(&backup.filename);
        backup.filename = "../mac-copy.mp3".into();
        assert!(backup.verify(folder.path(), &version, &|| false).is_err());
        backup.filename = "mac-copy.mp3".into();
        std::fs::rename(&original, &elsewhere).unwrap();
        std::os::unix::fs::symlink(&elsewhere, &original).unwrap();
        assert!(backup.verify(folder.path(), &version, &|| false).is_err());
    }

    #[test]
    fn trash_checks_updated_list_after_the_only_mutation_request() {
        let expected = recording();
        with_peer(
            vec![
                ("LIST", recordings_response(true, vec![expected.clone()])),
                ("STAT 56", stat_response(DIGEST)),
                ("TRASH", trash_response()),
                ("LIST", recordings_response(true, vec![])),
            ],
            |client| trash_fixture_on(client, &expected, &|| false),
        )
        .unwrap();
    }

    #[test]
    fn read_only_steps_reauthenticate_once_after_a_disconnect() {
        let expected = recording();
        with_peer(
            vec![
                ("LIST", Some("OK 200\n{}".into())),
                ("LIST", recordings_response(true, vec![expected.clone()])),
                ("STAT 56", None),
                ("STAT 56", stat_response(DIGEST)),
                ("TRASH", trash_response()),
                ("LIST", None),
                ("LIST", recordings_response(true, vec![])),
            ],
            |client| trash_fixture_on(client, &expected, &|| false),
        )
        .unwrap();
    }

    #[test]
    fn repeated_stat_disconnect_keeps_backup_and_never_sends_trash() {
        let expected = recording();
        let failure = with_peer(
            vec![
                ("LIST", recordings_response(true, vec![expected.clone()])),
                ("STAT 56", None),
                ("STAT 56", None),
            ],
            |client| trash_fixture_on(client, &expected, &|| false),
        )
        .unwrap_err();
        assert!(!failure.requires_refresh);
        assert!(failure.message.contains("未向 E1 发出移除请求"));
        assert!(failure.message.contains("Mac 副本已保留"));
    }

    #[test]
    fn repeated_verification_disconnect_keeps_backup_without_replaying_trash() {
        let expected = recording();
        let failure = with_peer(
            vec![
                ("LIST", recordings_response(true, vec![expected.clone()])),
                ("STAT 56", stat_response(DIGEST)),
                ("TRASH", trash_response()),
                ("LIST", None),
                ("LIST", None),
            ],
            |client| trash_fixture_on(client, &expected, &|| false),
        )
        .unwrap_err();
        assert!(failure.requires_refresh);
        assert!(failure.message.contains("Mac 副本已保留"));
    }

    #[test]
    fn read_only_does_not_retry_rejections_or_untrusted_responses() {
        for error in [
            Error::Authentication,
            Error::Protocol("bad response"),
            Error::Remote("fixture-private-path".into()),
            Error::Io(ErrorKind::PermissionDenied.into()),
            Error::Io(ErrorKind::Interrupted.into()),
            Error::Io(ErrorKind::InvalidData.into()),
        ] {
            let mut failure = Some(error);
            let result = read_only(&|| false, || Err::<(), _>(failure.take().unwrap()));
            let failure = classify_preflight_error(result.unwrap_err(), "核对 E1 源文件时");
            assert!(!failure.requires_refresh);
            assert!(failure.message.contains("Mac 副本已保留"));
            assert!(!failure.message.contains("fixture-private-path"));
        }
    }

    #[test]
    fn retry_budget_leaves_time_after_the_connection_timeout() {
        assert!(read_retry_fits(Duration::from_millis(4_970)));
        assert!(read_retry_fits(Duration::from_secs(5)));
        assert!(read_retry_fits(Duration::from_millis(5_849)));
        assert!(!read_retry_fits(Duration::from_millis(5_850)));
        assert!(!read_retry_fits(Duration::from_secs(6)));
        assert!(!read_retry_fits(
            super::super::IMPORT_FILE_PREPARATION_TIMEOUT
        ));
    }

    #[test]
    fn cancellation_after_trash_requires_refresh_to_protect_the_backup() {
        let expected = recording();
        let cancelled = Arc::new(AtomicBool::new(false));
        let stop_after_trash = cancelled.clone();
        let failure = with_peer_observer(
            vec![
                ("LIST", recordings_response(true, vec![expected.clone()])),
                ("STAT 56", stat_response(DIGEST)),
                ("TRASH", trash_response()),
            ],
            move |command| {
                if command.starts_with("TRASH ") {
                    stop_after_trash.store(true, Ordering::Release);
                }
            },
            |client| trash_fixture_on(client, &expected, &|| cancelled.load(Ordering::Acquire)),
        )
        .unwrap_err();
        assert!(failure.requires_refresh);
        assert_eq!(failure.message, UNCERTAIN);
    }

    #[test]
    fn trusted_refusals_explain_the_cause_without_requiring_reconnect() {
        let expected = recording();
        for (response, reason) in [
            ("TRASH_REJECTED LINKED_TRANSCRIPT", "关联转录"),
            ("TRASH_REJECTED UNSUPPORTED_INDEX", "固件的录音索引"),
            ("TRASH_REJECTED UNSUPPORTED_STORAGE", "文件布局"),
            ("TRASH_REJECTED BUSY", "正在使用"),
        ] {
            let failure = with_peer(
                vec![
                    ("LIST", recordings_response(true, vec![expected.clone()])),
                    ("STAT 56", stat_response(DIGEST)),
                    ("TRASH", Some(format!("ERR {response}\n"))),
                ],
                |client| trash_fixture_on(client, &expected, &|| false),
            )
            .unwrap_err();
            assert!(!failure.requires_refresh);
            assert!(failure.message.contains(reason));
            assert!(failure.message.contains("Mac 副本已保留"));
        }
    }

    #[test]
    fn lost_authentication_before_trash_does_not_claim_a_possible_mutation() {
        let expected = recording();
        let failure = with_peer(
            vec![
                ("LIST", recordings_response(true, vec![expected.clone()])),
                ("STAT 56", stat_response(DIGEST)),
                ("DISCONNECT_BEFORE_TLS", None),
            ],
            |client| trash_fixture_on(client, &expected, &|| false),
        )
        .unwrap_err();
        assert!(!failure.requires_refresh);
        assert!(failure.message.contains("未向 E1 发出移除请求"));
    }

    #[test]
    fn uncertain_outcomes_keep_the_mac_copy_and_do_not_retry() {
        let expected = recording();
        for replies in [
            vec![("TRASH", None)],
            vec![("TRASH", Some("ERR TRASH_UNCONFIRMED\n".into()))],
            vec![(
                "TRASH",
                Some("ERR TRASH_REJECTED LINKED_TRANSCRIPT fixture-private-path\n".into()),
            )],
            vec![
                ("TRASH", trash_response()),
                ("LIST", recordings_response(true, vec![expected.clone()])),
            ],
            vec![
                ("TRASH", trash_response()),
                ("LIST", Some("ERR fixture-private-path\n".into())),
            ],
        ] {
            let mut preflight = vec![
                ("LIST", recordings_response(true, vec![expected.clone()])),
                ("STAT 56", stat_response(DIGEST)),
            ];
            preflight.extend(replies);
            let failure = with_peer(preflight, |client| {
                trash_fixture_on(client, &expected, &|| false)
            })
            .unwrap_err();
            assert!(failure.message.contains("Mac 副本已保留"));
            assert!(failure.requires_refresh);
            assert!(failure.message.contains("不要直接重试"));
            assert!(!failure.message.contains("fixture-private-path"));
        }
    }

    #[test]
    fn trash_can_cancel_before_any_contact() {
        let failure = with_peer(vec![], |client| {
            trash_fixture_on(client, &recording(), &|| true)
        })
        .unwrap_err();
        assert!(failure.message.contains("取消"));
    }

    #[test]
    fn trash_can_cancel_after_version_check_without_sending_a_mutation() {
        for response in [stat_response(DIGEST), None] {
            let expected = recording();
            let cancelled = Arc::new(AtomicBool::new(false));
            let stop_after_stat = cancelled.clone();
            let failure = with_peer_observer(
                vec![
                    ("LIST", recordings_response(true, vec![expected.clone()])),
                    ("STAT 56", response),
                ],
                move |command| {
                    if command == "STAT 56" {
                        stop_after_stat.store(true, Ordering::Release);
                    }
                },
                |client| trash_fixture_on(client, &expected, &|| cancelled.load(Ordering::Acquire)),
            )
            .unwrap_err();
            assert_eq!(failure.message, CANCELLED);
            assert!(!failure.requires_refresh);
        }
    }

    #[test]
    fn trash_locks_setup_and_never_uses_a_legacy_pairing() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("fixture-legacy.json");
        let legacy = serde_json::json!({
            "host": "10.0.0.4",
            "port": 47437,
            "protocolVersion": 2,
            "token": "11".repeat(32),
            "fingerprint": "ab".repeat(32),
        });
        std::fs::write(&path, legacy.to_string()).unwrap();
        let original = super::super::load_pairing(&path).ok().unwrap();
        let result = load_setup_pairing(&path, &original.setup_id())
            .err()
            .unwrap();
        assert!(result.contains("加密"));

        let keys = e1_pairing::issue(&"ab".repeat(32), SystemTime::now()).unwrap();
        let mut secure = legacy;
        secure["protocolVersion"] = 3.into();
        secure["tlsCaDer"] = e1_pairing::encode_ca(&keys.ca_der).into();
        secure["tlsServerName"] = keys.server_name.into();
        std::fs::write(&path, secure.to_string()).unwrap();
        let result = load_setup_pairing(&path, "other").err().unwrap();
        assert!(result.contains("配对已更改"));
        assert!(load_setup_pairing(&path, &original.setup_id()).is_ok());
    }
}
