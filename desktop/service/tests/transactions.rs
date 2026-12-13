use async_trait::async_trait;
use e1_service::*;
use std::collections::BTreeMap;
use std::net::Ipv4Addr;
use std::sync::Mutex;

const FP: &str = "ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff";

#[derive(Default)]
struct State {
    nodes: BTreeMap<String, (NodeKind, Vec<u8>)>,
    writes: Vec<String>,
    fail_name: Option<String>,
    retired: bool,
    unhealthy: bool,
    reject_candidate_once: bool,
    host: Option<Ipv4Addr>,
    no_wifi: bool,
    direct_health: bool,
    health_hosts: Vec<Ipv4Addr>,
    wrong_layout: bool,
    race_config: Option<std::path::PathBuf>,
    fail_mkdir: bool,
    fail_swap_after: bool,
    fail_launch: bool,
    needs_launch: bool,
    fail_stop_dir: Option<String>,
}
struct Fake {
    state: Mutex<State>,
    identity: String,
}
impl Fake {
    fn new() -> Self {
        let mut state = State::default();
        state.nodes.insert(
            BOOT.into(),
            (NodeKind::File, SUPPORTED_BOOT.as_bytes().to_vec()),
        );
        Self {
            state: Mutex::new(state),
            identity: FP.into(),
        }
    }
    fn add(&self, path: &str, kind: NodeKind, bytes: &[u8]) {
        self.state
            .lock()
            .unwrap()
            .nodes
            .insert(path.into(), (kind, bytes.to_vec()));
    }
    fn writes(&self) -> usize {
        self.state.lock().unwrap().writes.len()
    }
}
#[async_trait]
impl Remote for Fake {
    fn fingerprint(&self) -> String {
        self.identity.clone()
    }
    async fn userdata_layout(&self) -> Result<bool> {
        Ok(!self.state.lock().unwrap().wrong_layout)
    }
    async fn kind(&self, p: &str) -> Result<NodeKind> {
        Ok(self
            .state
            .lock()
            .unwrap()
            .nodes
            .get(p)
            .map(|n| n.0)
            .unwrap_or(NodeKind::Absent))
    }
    async fn read(&self, p: &str) -> Result<Vec<u8>> {
        self.state
            .lock()
            .unwrap()
            .nodes
            .get(p)
            .map(|n| n.1.clone())
            .ok_or(Error::Remote)
    }
    async fn mkdir(&self, p: &str) -> Result<()> {
        let mut s = self.state.lock().unwrap();
        if s.nodes.contains_key(p) || s.fail_mkdir {
            return Err(Error::Remote);
        }
        s.nodes.insert(p.into(), (NodeKind::Directory, vec![]));
        s.writes.push(p.into());
        Ok(())
    }
    async fn put_new(&self, p: &str, bytes: &[u8], _mode: u32) -> Result<()> {
        let mut s = self.state.lock().unwrap();
        if s.nodes.contains_key(p)
            || s.fail_name
                .as_ref()
                .is_some_and(|n| p.ends_with(&format!("/{n}")))
        {
            return Err(Error::Remote);
        }
        s.nodes.insert(p.into(), (NodeKind::File, bytes.to_vec()));
        s.writes.push(p.into());
        Ok(())
    }
    async fn publish_hook(&self, source: &str) -> Result<()> {
        let mut s = self.state.lock().unwrap();
        if s.nodes.contains_key(HOOK) {
            return Err(Error::Remote);
        }
        let node = s.nodes.get(source).ok_or(Error::Remote)?.clone();
        s.nodes.insert(HOOK.into(), node);
        s.writes.push(HOOK.into());
        Ok(())
    }
    async fn swap_owned_hook(&self, source: &str, expected: &str) -> Result<()> {
        use sha2::Digest;
        let mut s = self.state.lock().unwrap();
        let old = s.nodes.get(HOOK).ok_or(Error::Remote)?;
        if old.0 != NodeKind::File || format!("{:x}", sha2::Sha256::digest(&old.1)) != expected {
            return Err(Error::Remote);
        }
        let new = s.nodes.get(source).ok_or(Error::Remote)?.clone();
        if new.0 != NodeKind::File {
            return Err(Error::Remote);
        }
        s.nodes.insert(HOOK.into(), new);
        s.writes.push("swap-hook".into());
        if s.fail_swap_after {
            return Err(Error::Remote);
        }
        Ok(())
    }
    async fn backup_component(&self, dir: &str, name: &str, expected: &str) -> Result<()> {
        let path = format!("{dir}/{name}");
        if self.sha256(&path).await? != expected {
            return Err(Error::Remote);
        }
        let tag = if name == "install.json" {
            "manifest"
        } else {
            "agent"
        };
        self.put_new(
            &format!("{dir}/.{tag}-prev"),
            &self.read(&path).await?,
            0o600,
        )
        .await
    }
    async fn swap_component(
        &self,
        dir: &str,
        name: &str,
        restore: bool,
        expected: &str,
        incoming: &str,
    ) -> Result<()> {
        let path = format!("{dir}/{name}");
        let tag = if name == "install.json" {
            "manifest"
        } else {
            "agent"
        };
        let source = format!("{dir}/.{tag}-{}", if restore { "prev" } else { "next" });
        if self.sha256(&path).await? != expected || self.sha256(&source).await? != incoming {
            return Err(Error::Remote);
        }
        let bytes = self.read(&source).await?;
        self.add(&path, NodeKind::File, &bytes);
        let mut state = self.state.lock().unwrap();
        state.writes.push(path);
        if state.fail_swap_after {
            return Err(Error::Remote);
        }
        Ok(())
    }
    async fn remove(&self, p: &str) -> Result<()> {
        let mut s = self.state.lock().unwrap();
        if s.fail_name
            .as_ref()
            .is_some_and(|n| p.ends_with(&format!("/{n}")))
        {
            return Err(Error::Remote);
        }
        s.nodes.remove(p);
        s.writes.push(p.into());
        Ok(())
    }
    async fn rmdir(&self, p: &str) -> Result<()> {
        let mut s = self.state.lock().unwrap();
        if s.nodes.keys().any(|n| n.starts_with(&format!("{p}/"))) {
            return Err(Error::Remote);
        }
        s.nodes.remove(p);
        s.writes.push(p.into());
        Ok(())
    }
    fn can_check_direct(&self) -> bool {
        self.state.lock().unwrap().direct_health
    }
    async fn current_host(&self) -> Result<Ipv4Addr> {
        if self.state.lock().unwrap().no_wifi {
            return Err(Error::Remote);
        }
        Ok(self
            .state
            .lock()
            .unwrap()
            .host
            .unwrap_or(Ipv4Addr::new(10, 33, 7, 19)))
    }
    async fn stop_owned(&self, p: &str) -> Result<()> {
        let mut s = self.state.lock().unwrap();
        s.nodes.remove(&format!("{p}/enabled"));
        s.writes.push(format!("stop:{p}"));
        if s.fail_stop_dir.as_deref() == Some(p) {
            return Err(Error::Remote);
        }
        Ok(())
    }
    async fn launch(&self, p: &str) -> Result<()> {
        let mut s = self.state.lock().unwrap();
        s.writes.push(format!("launch:{p}"));
        s.needs_launch = s.fail_launch;
        if s.fail_launch {
            return Err(Error::Remote);
        }
        Ok(())
    }
    async fn healthy(&self, c: &PairingConfig) -> Result<bool> {
        let mut s = self.state.lock().unwrap();
        s.health_hosts.extend(c.host());
        if let Some(path) = &s.race_config {
            std::fs::write(path, b"newer pairing was written by another client").unwrap();
        }
        if c.client().unwrap().is_secure() {
            assert_eq!(serde_json::to_value(c).unwrap()["protocolVersion"], 3);
        }
        if s.reject_candidate_once
            && s.nodes
                .get(&format!("{}/e1-wifi-agent", c.remote_dir()))
                .is_some_and(|v| v.1 == b"authenticated RFCOMM and wifi")
        {
            s.reject_candidate_once = false;
            return Ok(false);
        }
        Ok(!s.unhealthy && !s.needs_launch)
    }
    async fn retire_temporary(&self, _c: &PairingConfig) -> Result<()> {
        self.state.lock().unwrap().retired = true;
        Ok(())
    }
}
fn payload() -> Payloads {
    Payloads::new(
        b"owned agent".to_vec(),
        b"#!/bin/sh\n".to_vec(),
        "# owned\n@SERVICE_DIR@\n".into(),
    )
    .unwrap()
}
fn old_config(paths: &Paths) {
    std::fs::create_dir_all(paths.config.parent().unwrap()).unwrap();
    std::fs::write(&paths.config,serde_json::to_vec(&serde_json::json!({"host":"10.33.7.19","port":47437,"protocolVersion":2,"token":"ab".repeat(32),"remoteDir":"/userdata/.e1-local-agent-aaaaaaaaaaaaaaaa","fingerprint":FP})).unwrap()).unwrap();
}
fn journal(paths: &Paths) -> serde_json::Value {
    serde_json::from_slice(&std::fs::read(&paths.journal).unwrap()).unwrap()
}

#[tokio::test]
async fn unknown_hook_and_identity_conflict_never_write_device() {
    for kind in [NodeKind::File, NodeKind::Symlink, NodeKind::Directory] {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::in_directory(dir.path());
        let fake = Fake::new();
        fake.add(HOOK, kind, b"foreign");
        let i = Installer::new(&fake, paths, payload()).unwrap();
        assert!(i.install(FP).await.is_err());
        assert_eq!(fake.writes(), 0);
    }
    let dir = tempfile::tempdir().unwrap();
    let fake = Fake::new();
    let i = Installer::new(&fake, Paths::in_directory(dir.path()), payload()).unwrap();
    assert!(i.install(&"e".repeat(64)).await.is_err());
    assert_eq!(fake.writes(), 0);
}
#[tokio::test]
async fn staging_failure_rolls_back_and_preserves_working_temporary_pairing() {
    let dir = tempfile::tempdir().unwrap();
    let paths = Paths::in_directory(dir.path());
    old_config(&paths);
    let before = std::fs::read(&paths.config).unwrap();
    let fake = Fake::new();
    fake.state.lock().unwrap().fail_name = Some("supervisor.sh".into());
    let i = Installer::new(&fake, paths.clone(), payload()).unwrap();
    assert!(i.install(FP).await.is_err());
    assert!(!fake.state.lock().unwrap().retired);
    assert_eq!(std::fs::read(&paths.config).unwrap(), before);
    assert!(!paths.journal.exists());
    assert_eq!(fake.state.lock().unwrap().nodes.len(), 1);
}
#[tokio::test]
async fn late_failure_remains_disabled_and_can_resume_with_changed_ip() {
    let dir = tempfile::tempdir().unwrap();
    let paths = Paths::in_directory(dir.path());
    old_config(&paths);
    let fake = Fake::new();
    fake.state.lock().unwrap().unhealthy = true;
    let i = Installer::new(&fake, paths.clone(), payload()).unwrap();
    assert!(matches!(i.install(FP).await, Err(Error::RecoveryNeeded)));
    let record = journal(&paths);
    assert_eq!(record["phase"], "recovery-needed");
    let remote = record["config"]["remoteDir"].as_str().unwrap();
    assert_eq!(
        fake.kind(&format!("{remote}/enabled")).await.unwrap(),
        NodeKind::Absent
    );
    {
        let mut s = fake.state.lock().unwrap();
        s.unhealthy = false;
        s.host = Some(Ipv4Addr::new(192, 168, 8, 99));
    }
    i.resume(FP).await.unwrap();
    assert_eq!(journal(&paths)["phase"], "installed");
    assert_eq!(journal(&paths)["config"]["host"], "192.168.8.99");
    assert_eq!(
        fake.state.lock().unwrap().health_hosts.last(),
        Some(&Ipv4Addr::new(192, 168, 8, 99))
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            std::fs::metadata(&paths.journal)
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
    }
}
#[tokio::test]
async fn repeated_install_keeps_owned_payload_and_uninstall_preserves_foreign_files() {
    let dir = tempfile::tempdir().unwrap();
    let paths = Paths::in_directory(dir.path());
    let fake = Fake::new();
    let i = Installer::new(&fake, paths.clone(), payload()).unwrap();
    i.install(FP).await.unwrap();
    let first = journal(&paths);
    let remote = first["config"]["remoteDir"].as_str().unwrap();
    let puts = fake.writes();
    i.install(FP).await.unwrap();
    assert_eq!(journal(&paths)["config"]["remoteDir"], remote);
    assert!(fake.writes() <= puts + 1);
    fake.add(&format!("{remote}/foreign.txt"), NodeKind::File, b"keep");
    i.uninstall(FP).await.unwrap();
    assert_eq!(
        fake.read(&format!("{remote}/foreign.txt")).await.unwrap(),
        b"keep"
    );
    assert_eq!(fake.kind(HOOK).await.unwrap(), NodeKind::Absent);
    assert!(!paths.config.exists());
    assert!(!paths.journal.exists());
}
#[tokio::test]
async fn changed_owned_file_or_hook_prevents_destructive_uninstall() {
    let dir = tempfile::tempdir().unwrap();
    let paths = Paths::in_directory(dir.path());
    let fake = Fake::new();
    let i = Installer::new(&fake, paths.clone(), payload()).unwrap();
    i.install(FP).await.unwrap();
    fake.add(HOOK, NodeKind::File, b"foreign replacement");
    let before = fake.writes();
    assert!(i.uninstall(FP).await.is_err());
    assert_eq!(fake.writes(), before);
    assert!(paths.journal.exists());
}

#[tokio::test]
async fn failing_resume_marker_upload_is_disabled_and_recoverable() {
    let dir = tempfile::tempdir().unwrap();
    let paths = Paths::in_directory(dir.path());
    let fake = Fake::new();
    let i = Installer::new(&fake, paths.clone(), payload()).unwrap();
    i.install(FP).await.unwrap();
    let remote = journal(&paths)["config"]["remoteDir"]
        .as_str()
        .unwrap()
        .to_owned();
    fake.stop_owned(&remote).await.unwrap();
    fake.state.lock().unwrap().fail_name = Some("enabled".into());
    assert!(i.resume(FP).await.is_err());
    assert_eq!(journal(&paths)["phase"], "recovery-needed");
    assert_eq!(
        fake.kind(&format!("{remote}/enabled")).await.unwrap(),
        NodeKind::Absent
    );
}

#[tokio::test]
async fn unknown_runtime_type_refuses_uninstall_before_deleting_owned_files() {
    let dir = tempfile::tempdir().unwrap();
    let paths = Paths::in_directory(dir.path());
    let fake = Fake::new();
    let i = Installer::new(&fake, paths.clone(), payload()).unwrap();
    i.install(FP).await.unwrap();
    let remote = journal(&paths)["config"]["remoteDir"]
        .as_str()
        .unwrap()
        .to_owned();
    fake.add(
        &format!("{remote}/supervisor.pid"),
        NodeKind::Symlink,
        b"foreign",
    );
    let before = fake.writes();
    assert!(i.uninstall(FP).await.is_err());
    assert_eq!(fake.writes(), before);
    assert_eq!(fake.kind(HOOK).await.unwrap(), NodeKind::File);
}

#[tokio::test]
async fn python_optional_fields_and_unknown_annotations_roundtrip_without_secret_status() {
    let dir = tempfile::tempdir().unwrap();
    let paths = Paths::in_directory(dir.path());
    let fake = Fake::new();
    let i = Installer::new(&fake, paths.clone(), payload()).unwrap();
    i.install(FP).await.unwrap();
    let mut python = journal(&paths);
    python.as_object_mut().unwrap().remove("retiredTemporary");
    python["pythonAnnotation"] = "keep".into();
    python["config"]["deviceLabel"] = "E1".into();
    std::fs::write(&paths.journal, serde_json::to_vec(&python).unwrap()).unwrap();
    let before = fake.writes();
    let status = i.inspect(FP).await.unwrap();
    assert_eq!(fake.writes(), before);
    let visible = serde_json::to_value(status).unwrap();
    assert!(visible.get("token").is_none());
    assert!(visible.get("config").is_none());
    i.resume(FP).await.unwrap();
    assert_eq!(journal(&paths)["pythonAnnotation"], "keep");
    assert_eq!(journal(&paths)["config"]["deviceLabel"], "E1");
}

#[tokio::test]
async fn another_installer_lock_refuses_before_remote_mutation() {
    use fs2::FileExt;
    let dir = tempfile::tempdir().unwrap();
    let paths = Paths::in_directory(dir.path());
    let f = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(paths.journal.with_extension("lock"))
        .unwrap();
    f.lock_exclusive().unwrap();
    let fake = Fake::new();
    let i = Installer::new(&fake, paths, payload()).unwrap();
    assert!(matches!(i.install(FP).await, Err(Error::Busy)));
    assert_eq!(fake.writes(), 0);
    FileExt::unlock(&f).unwrap();
}

#[tokio::test]
async fn interrupted_uninstall_keeps_record_and_retries_only_remaining_owned_files() {
    let dir = tempfile::tempdir().unwrap();
    let paths = Paths::in_directory(dir.path());
    let fake = Fake::new();
    let i = Installer::new(&fake, paths.clone(), payload()).unwrap();
    i.install(FP).await.unwrap();
    fake.state.lock().unwrap().fail_name = Some("e1-wifi-agent".into());
    assert!(i.uninstall(FP).await.is_err());
    assert_eq!(journal(&paths)["phase"], "uninstalling");
    fake.state.lock().unwrap().fail_name = None;
    i.uninstall(FP).await.unwrap();
    assert!(!paths.journal.exists());
    assert!(!paths.config.exists());
    assert_eq!(fake.kind(HOOK).await.unwrap(), NodeKind::Absent);
}

#[tokio::test]
async fn data_alias_outside_userdata_refuses_before_any_remote_write() {
    let dir = tempfile::tempdir().unwrap();
    let paths = Paths::in_directory(dir.path());
    let fake = Fake::new();
    fake.state.lock().unwrap().wrong_layout = true;
    let i = Installer::new(&fake, paths, payload()).unwrap();
    assert!(i.install(FP).await.is_err());
    assert_eq!(fake.writes(), 0);
}

fn tls_payload() -> TlsPayloads {
    TlsPayloads::new(b"TLS-capable fixture helper".to_vec()).unwrap()
}
fn tls_record(paths: &Paths) -> serde_json::Value {
    serde_json::from_slice(
        &std::fs::read(paths.journal.with_file_name("persistent-tls-install.json")).unwrap(),
    )
    .unwrap()
}

#[tokio::test]
async fn fresh_tls_install_commits_secure_config_reuses_identity_and_excludes_legacy_api() {
    let dir = tempfile::tempdir().unwrap();
    let paths = Paths::in_directory(dir.path());
    let fake = Fake::new();
    let installer = TlsInstaller::new(&fake, paths.clone(), tls_payload()).unwrap();
    installer.install(FP).await.unwrap();
    let first = tls_record(&paths);
    let config: PairingConfig =
        serde_json::from_slice(&std::fs::read(&paths.config).unwrap()).unwrap();
    assert!(config.client().unwrap().is_secure());
    assert_eq!(first["config"]["protocolVersion"], 3);
    assert_eq!(
        first["config"]["tlsServerName"],
        format!("e1-{}.local", &FP[..32])
    );
    assert!(first.get("privateKey").is_none());
    let stage = dir.path().join(format!(
        ".e1-tls-stage-{}",
        first["config"]["remoteDir"]
            .as_str()
            .unwrap()
            .rsplit('-')
            .next()
            .unwrap()
    ));
    assert!(
        !stage.exists(),
        "successful install must remove staged host key"
    );
    installer.install(FP).await.unwrap();
    assert_eq!(
        tls_record(&paths)["config"]["tlsCaDer"],
        first["config"]["tlsCaDer"]
    );
    assert_eq!(tls_record(&paths)["hashes"], first["hashes"]);
    let old = Installer::new(&fake, paths, payload()).unwrap();
    let before = fake.writes();
    assert!(old.inspect(FP).await.is_err());
    assert!(old.inspect_recovery(FP).await.is_err());
    assert!(old.install(FP).await.is_err());
    assert!(old.resume(FP).await.is_err());
    assert!(old.disable(FP).await.is_err());
    assert!(old.uninstall(FP).await.is_err());
    assert_eq!(fake.writes(), before);
}

#[tokio::test]
async fn tls_partial_stage_failure_reuses_credentials_on_resume_and_has_explicit_cleanup() {
    let dir = tempfile::tempdir().unwrap();
    let paths = Paths::in_directory(dir.path());
    let fake = Fake::new();
    fake.state.lock().unwrap().fail_name = Some("supervisor.sh".into());
    let installer = TlsInstaller::new(&fake, paths.clone(), tls_payload()).unwrap();
    assert!(installer.install(FP).await.is_err());
    let first = tls_record(&paths);
    assert!(!paths.config.exists());
    assert_eq!(first["phase"], "recovery-needed");
    fake.state.lock().unwrap().fail_name = None;
    installer.resume(FP).await.unwrap();
    assert_eq!(tls_record(&paths)["hashes"], first["hashes"]);
    installer.rollback(FP).await.unwrap();
    assert!(!paths.config.exists());
    assert!(
        !paths
            .journal
            .with_file_name("persistent-tls-install.json")
            .exists()
    );
    assert_eq!(fake.kind(HOOK).await.unwrap(), NodeKind::Absent);
    assert_eq!(fake.state.lock().unwrap().nodes.len(), 1);
}

#[tokio::test]
async fn tls_late_health_failure_disables_and_changed_ip_resume_preserves_trust() {
    let dir = tempfile::tempdir().unwrap();
    let paths = Paths::in_directory(dir.path());
    let fake = Fake::new();
    fake.state.lock().unwrap().unhealthy = true;
    let installer = TlsInstaller::new(&fake, paths.clone(), tls_payload()).unwrap();
    assert!(matches!(
        installer.install(FP).await,
        Err(Error::RecoveryNeeded)
    ));
    let first = tls_record(&paths);
    let remote = first["config"]["remoteDir"].as_str().unwrap();
    assert!(!paths.config.exists());
    assert_eq!(
        fake.kind(&format!("{remote}/enabled")).await.unwrap(),
        NodeKind::Absent
    );
    {
        let mut s = fake.state.lock().unwrap();
        s.unhealthy = false;
        s.host = Some(Ipv4Addr::new(192, 168, 8, 99));
    }
    installer.resume(FP).await.unwrap();
    assert_eq!(tls_record(&paths)["config"]["host"], "192.168.8.99");
    assert_eq!(
        tls_record(&paths)["config"]["tlsCaDer"],
        first["config"]["tlsCaDer"]
    );
    installer.disable(FP).await.unwrap();
    assert_eq!(
        fake.kind(&format!("{remote}/enabled")).await.unwrap(),
        NodeKind::Absent
    );
}

#[tokio::test]
async fn tls_rejects_existing_v2_and_unknown_hook_or_identity_without_remote_writes() {
    for scenario in ["v2", "hook", "identity"] {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::in_directory(dir.path());
        let fake = Fake::new();
        if scenario == "v2" {
            let legacy = Installer::new(&fake, paths.clone(), payload()).unwrap();
            legacy.install(FP).await.unwrap();
        }
        if scenario == "hook" {
            fake.add(HOOK, NodeKind::File, b"unknown");
        }
        let before = fake.writes();
        let installer = TlsInstaller::new(&fake, paths, tls_payload()).unwrap();
        assert!(
            installer
                .install(if scenario == "identity" {
                    "eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee"
                } else {
                    FP
                })
                .await
                .is_err()
        );
        assert_eq!(fake.writes(), before);
    }
}

#[tokio::test]
async fn legacy_operations_reject_tls_sidecar_before_a_hook_is_published() {
    let dir = tempfile::tempdir().unwrap();
    let paths = Paths::in_directory(dir.path());
    let fake = Fake::new();
    std::fs::write(
        paths.journal.with_file_name("persistent-tls-install.json"),
        b"unrecognized pending state",
    )
    .unwrap();
    let old = Installer::new(&fake, paths, payload()).unwrap();
    assert!(old.install(FP).await.is_err());
    assert!(old.inspect(FP).await.is_err());
    assert_eq!(fake.writes(), 0);
}

#[tokio::test]
async fn tls_cleanup_retries_interrupted_removal_and_preserves_unknown_content() {
    let dir = tempfile::tempdir().unwrap();
    let paths = Paths::in_directory(dir.path());
    let fake = Fake::new();
    let installer = TlsInstaller::new(&fake, paths.clone(), tls_payload()).unwrap();
    installer.install(FP).await.unwrap();
    let record = tls_record(&paths);
    let remote = record["config"]["remoteDir"].as_str().unwrap();
    fake.add(&format!("{remote}/foreign.txt"), NodeKind::File, b"keep");
    fake.state.lock().unwrap().fail_name = Some("supervisor.sh".into());
    assert!(installer.rollback(FP).await.is_err());
    assert_eq!(tls_record(&paths)["phase"], "rolling-back");
    assert!(installer.resume(FP).await.is_err());
    fake.state.lock().unwrap().fail_name = None;
    assert!(installer.rollback(FP).await.unwrap().preserved_directory);
    assert_eq!(
        fake.read(&format!("{remote}/foreign.txt")).await.unwrap(),
        b"keep"
    );
    assert!(
        !paths
            .journal
            .with_file_name("persistent-tls-install.json")
            .exists()
    );
}

#[tokio::test]
async fn tls_modified_runtime_or_staged_key_blocks_cleanup_before_any_remote_write() {
    for staged in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::in_directory(dir.path());
        let fake = Fake::new();
        fake.state.lock().unwrap().unhealthy = true;
        let installer = TlsInstaller::new(&fake, paths.clone(), tls_payload()).unwrap();
        assert!(installer.install(FP).await.is_err());
        let record = tls_record(&paths);
        let remote = record["config"]["remoteDir"].as_str().unwrap();
        if staged {
            let stage = dir.path().join(format!(
                ".e1-tls-stage-{}",
                remote.rsplit('-').next().unwrap()
            ));
            std::fs::write(stage.join("server-key.der"), b"foreign key").unwrap();
        } else {
            fake.add(
                &format!("{remote}/agent.pid"),
                NodeKind::Symlink,
                b"foreign",
            );
        }
        let before = fake.writes();
        assert!(installer.rollback(FP).await.is_err());
        assert_eq!(fake.writes(), before);
    }
}

#[test]
fn pairing_schema_rejects_mixed_legacy_tls_and_null_field_presence() {
    let base = serde_json::json!({"host":"10.33.7.19","port":47437,"protocolVersion":2,"token":"ab".repeat(32),"remoteDir":"/userdata/.e1-local-agent-aaaaaaaaaaaaaaaa","fingerprint":FP});
    for field in ["tlsCaDer", "tlsServerName"] {
        for value in [
            serde_json::Value::Null,
            serde_json::Value::String("invalid".into()),
        ] {
            let mut config = base.clone();
            config[field] = value;
            if let Ok(config) = serde_json::from_value::<PairingConfig>(config) {
                assert!(config.client().is_err());
            }
        }
    }
}

#[tokio::test]
async fn tls_pairing_race_never_overwrites_new_config_or_claims_success() {
    let dir = tempfile::tempdir().unwrap();
    let paths = Paths::in_directory(dir.path());
    let fake = Fake::new();
    fake.state.lock().unwrap().race_config = Some(paths.config.clone());
    let installer = TlsInstaller::new(&fake, paths.clone(), tls_payload()).unwrap();
    assert!(matches!(
        installer.install(FP).await,
        Err(Error::RecoveryNeeded)
    ));
    assert_eq!(
        std::fs::read(&paths.config).unwrap(),
        b"newer pairing was written by another client"
    );
    let record = tls_record(&paths);
    assert_eq!(record["phase"], "recovery-needed");
    let remote = record["config"]["remoteDir"].as_str().unwrap();
    assert_eq!(
        fake.kind(&format!("{remote}/enabled")).await.unwrap(),
        NodeKind::Absent
    );
}

#[cfg(unix)]
#[tokio::test]
async fn tls_pending_key_is_private_hash_bound_and_not_in_sidecar() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let paths = Paths::in_directory(dir.path());
    let fake = Fake::new();
    fake.state.lock().unwrap().fail_name = Some("supervisor.sh".into());
    let installer = TlsInstaller::new(&fake, paths.clone(), tls_payload()).unwrap();
    assert!(installer.install(FP).await.is_err());
    let record = tls_record(&paths);
    let remote = record["config"]["remoteDir"].as_str().unwrap();
    let stage = dir.path().join(format!(
        ".e1-tls-stage-{}",
        remote.rsplit('-').next().unwrap()
    ));
    let key = std::fs::read(stage.join("server-key.der")).unwrap();
    assert_eq!(
        std::fs::metadata(&stage).unwrap().permissions().mode() & 0o777,
        0o700
    );
    assert_eq!(
        std::fs::metadata(stage.join("server-key.der"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o600
    );
    let sidecar =
        std::fs::read(paths.journal.with_file_name("persistent-tls-install.json")).unwrap();
    assert!(!sidecar.windows(key.len()).any(|bytes| bytes == key));
    fake.state.lock().unwrap().fail_name = None;
    installer.rollback(FP).await.unwrap();
    assert!(!stage.exists());
}

#[tokio::test]
async fn tls_unconfirmed_directory_never_authorizes_stopping_or_deleting_foreign_runtime() {
    let dir = tempfile::tempdir().unwrap();
    let paths = Paths::in_directory(dir.path());
    let fake = Fake::new();
    fake.state.lock().unwrap().fail_mkdir = true;
    let installer = TlsInstaller::new(&fake, paths.clone(), tls_payload()).unwrap();
    assert!(installer.install(FP).await.is_err());
    let record = tls_record(&paths);
    let remote = record["config"]["remoteDir"].as_str().unwrap();
    assert_eq!(record["createdDirectory"], false);
    fake.state.lock().unwrap().fail_mkdir = false;
    fake.add(remote, NodeKind::Directory, b"");
    fake.add(
        &format!("{remote}/enabled"),
        NodeKind::File,
        b"foreign marker",
    );
    let before = fake.writes();
    assert!(installer.resume(FP).await.is_err());
    assert_eq!(fake.writes(), before);
    assert!(installer.rollback(FP).await.unwrap().preserved_directory);
    assert_eq!(
        fake.read(&format!("{remote}/enabled")).await.unwrap(),
        b"foreign marker"
    );
}

#[tokio::test]
async fn tls_rolling_back_rejects_disable_without_state_or_remote_mutation() {
    let dir = tempfile::tempdir().unwrap();
    let paths = Paths::in_directory(dir.path());
    let fake = Fake::new();
    let installer = TlsInstaller::new(&fake, paths.clone(), tls_payload()).unwrap();
    installer.install(FP).await.unwrap();
    fake.state.lock().unwrap().fail_name = Some("boot-hook.staged".into());
    assert!(installer.rollback(FP).await.is_err());
    assert_eq!(tls_record(&paths)["phase"], "rolling-back");
    assert_eq!(fake.kind(HOOK).await.unwrap(), NodeKind::Absent);
    let sidecar = paths.journal.with_file_name("persistent-tls-install.json");
    let before = std::fs::read(&sidecar).unwrap();
    let writes = fake.writes();
    assert!(installer.disable(FP).await.is_err());
    assert_eq!(std::fs::read(&sidecar).unwrap(), before);
    assert_eq!(fake.writes(), writes);
    assert!(installer.resume(FP).await.is_err());
    assert!(installer.install(FP).await.is_err());
    assert_eq!(fake.writes(), writes);
    fake.state.lock().unwrap().fail_name = None;
    installer.rollback(FP).await.unwrap();
    assert!(!sidecar.exists());
}

#[tokio::test]
async fn upgrade_preserves_v2_material_reuses_tls_identity_and_explicitly_restores_old() {
    let dir = tempfile::tempdir().unwrap();
    let paths = Paths::in_directory(dir.path());
    let fake = Fake::new();
    let old = Installer::new(&fake, paths.clone(), payload()).unwrap();
    old.install(FP).await.unwrap();
    let old_journal = std::fs::read(&paths.journal).unwrap();
    let old_config = std::fs::read(&paths.config).unwrap();
    let old_hook = fake.read(HOOK).await.unwrap();
    let old_dir = journal(&paths)["config"]["remoteDir"]
        .as_str()
        .unwrap()
        .to_owned();
    let tls = TlsInstaller::new(&fake, paths.clone(), tls_payload()).unwrap();
    tls.upgrade_from_legacy(FP).await.unwrap();
    let first = tls_record(&paths);
    assert_eq!(std::fs::read(&paths.journal).unwrap(), old_journal);
    assert_eq!(
        fake.kind(&format!("{old_dir}/enabled")).await.unwrap(),
        NodeKind::Absent
    );
    assert_eq!(
        fake.kind(&format!("{old_dir}/e1-wifi-agent"))
            .await
            .unwrap(),
        NodeKind::File
    );
    let status = tls.recorded_status().unwrap().unwrap();
    assert_eq!(status.origin, TlsOrigin::LegacyMigration);
    assert!(status.rollback_legacy_available);
    tls.upgrade_from_legacy(FP).await.unwrap();
    assert_eq!(tls_record(&paths)["hashes"], first["hashes"]);
    assert!(tls.rollback(FP).await.is_err());
    tls.rollback_upgrade(FP).await.unwrap();
    assert_eq!(std::fs::read(&paths.journal).unwrap(), old_journal);
    assert_eq!(std::fs::read(&paths.config).unwrap(), old_config);
    assert_eq!(fake.read(HOOK).await.unwrap(), old_hook);
    assert_eq!(
        fake.kind(&format!("{old_dir}/enabled")).await.unwrap(),
        NodeKind::File
    );
    assert!(tls.recorded_status().unwrap().is_none());
    old.inspect(FP).await.unwrap();
}

#[tokio::test]
async fn upgrade_stage_failure_never_stops_old_and_can_clean_new_staging() {
    let dir = tempfile::tempdir().unwrap();
    let paths = Paths::in_directory(dir.path());
    let fake = Fake::new();
    let old = Installer::new(&fake, paths.clone(), payload()).unwrap();
    old.install(FP).await.unwrap();
    let old_dir = journal(&paths)["config"]["remoteDir"]
        .as_str()
        .unwrap()
        .to_owned();
    let hook = fake.read(HOOK).await.unwrap();
    let config = std::fs::read(&paths.config).unwrap();
    fake.state.lock().unwrap().fail_name = Some("supervisor.sh".into());
    let tls = TlsInstaller::new(&fake, paths.clone(), tls_payload()).unwrap();
    assert!(tls.upgrade_from_legacy(FP).await.is_err());
    assert_eq!(
        fake.kind(&format!("{old_dir}/enabled")).await.unwrap(),
        NodeKind::File
    );
    assert_eq!(fake.read(HOOK).await.unwrap(), hook);
    assert_eq!(std::fs::read(&paths.config).unwrap(), config);
    fake.state.lock().unwrap().fail_name = None;
    tls.rollback_upgrade(FP).await.unwrap();
    old.inspect(FP).await.unwrap();
}

#[tokio::test]
async fn upgrade_health_failure_keeps_both_disabled_and_rollback_respects_original_disabled_state()
{
    for originally_disabled in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::in_directory(dir.path());
        let fake = Fake::new();
        let old = Installer::new(&fake, paths.clone(), payload()).unwrap();
        old.install(FP).await.unwrap();
        if originally_disabled {
            old.disable(FP).await.unwrap();
        }
        let old_dir = journal(&paths)["config"]["remoteDir"]
            .as_str()
            .unwrap()
            .to_owned();
        let config = std::fs::read(&paths.config).unwrap();
        fake.state.lock().unwrap().unhealthy = true;
        let tls = TlsInstaller::new(&fake, paths.clone(), tls_payload()).unwrap();
        assert!(matches!(
            tls.upgrade_from_legacy(FP).await,
            Err(Error::RecoveryNeeded)
        ));
        let r = tls_record(&paths);
        let new_dir = r["config"]["remoteDir"].as_str().unwrap();
        assert_eq!(
            fake.kind(&format!("{old_dir}/enabled")).await.unwrap(),
            NodeKind::Absent
        );
        assert_eq!(
            fake.kind(&format!("{new_dir}/enabled")).await.unwrap(),
            NodeKind::Absent
        );
        assert_eq!(std::fs::read(&paths.config).unwrap(), config);
        fake.state.lock().unwrap().unhealthy = false;
        let writes = fake.writes();
        tls.rollback_upgrade(FP).await.unwrap();
        assert_eq!(
            fake.kind(&format!("{old_dir}/enabled")).await.unwrap(),
            if originally_disabled {
                NodeKind::Absent
            } else {
                NodeKind::File
            }
        );
        if originally_disabled {
            assert!(
                !fake.state.lock().unwrap().writes[writes..].contains(&format!("launch:{old_dir}"))
            );
        }
    }
}

#[tokio::test]
async fn upgrade_stop_or_atomic_swap_lost_ack_remains_disabled_and_resumes_same_identity() {
    for lost_swap_ack in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::in_directory(dir.path());
        let fake = Fake::new();
        Installer::new(&fake, paths.clone(), payload())
            .unwrap()
            .install(FP)
            .await
            .unwrap();
        let old_dir = journal(&paths)["config"]["remoteDir"]
            .as_str()
            .unwrap()
            .to_owned();
        let old_hook = fake.read(HOOK).await.unwrap();
        let old_config = std::fs::read(&paths.config).unwrap();
        {
            let mut s = fake.state.lock().unwrap();
            if lost_swap_ack {
                s.fail_swap_after = true;
            } else {
                s.fail_stop_dir = Some(old_dir.clone());
            }
        }
        let tls = TlsInstaller::new(&fake, paths.clone(), tls_payload()).unwrap();
        assert!(matches!(
            tls.upgrade_from_legacy(FP).await,
            Err(Error::RecoveryNeeded)
        ));
        let first = tls_record(&paths);
        assert_eq!(
            first["migration"]["step"],
            if lost_swap_ack {
                "swap-intent"
            } else {
                "stop-intent"
            }
        );
        let new_dir = first["config"]["remoteDir"].as_str().unwrap();
        assert_eq!(
            fake.kind(&format!("{new_dir}/enabled")).await.unwrap(),
            NodeKind::Absent
        );
        assert_eq!(std::fs::read(&paths.config).unwrap(), old_config);
        if lost_swap_ack {
            assert_ne!(fake.read(HOOK).await.unwrap(), old_hook);
        } else {
            assert_eq!(fake.read(HOOK).await.unwrap(), old_hook);
        }
        {
            let mut s = fake.state.lock().unwrap();
            s.fail_swap_after = false;
            s.fail_stop_dir = None;
        }
        tls.resume(FP).await.unwrap();
        assert_eq!(tls_record(&paths)["hashes"], first["hashes"]);
        assert_eq!(tls_record(&paths)["phase"], "installed");
    }
}

#[tokio::test]
async fn upgrade_third_party_hook_or_changed_snapshot_refuses_before_mutation() {
    for changed_snapshot in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::in_directory(dir.path());
        let fake = Fake::new();
        Installer::new(&fake, paths.clone(), payload())
            .unwrap()
            .install(FP)
            .await
            .unwrap();
        fake.state.lock().unwrap().unhealthy = true;
        let tls = TlsInstaller::new(&fake, paths.clone(), tls_payload()).unwrap();
        assert!(tls.upgrade_from_legacy(FP).await.is_err());
        if changed_snapshot {
            let mut bytes = std::fs::read(&paths.journal).unwrap();
            bytes.push(b' ');
            std::fs::write(&paths.journal, bytes).unwrap();
        } else {
            fake.add(HOOK, NodeKind::File, b"unrelated hook");
        }
        let before = fake.writes();
        assert!(tls.resume(FP).await.is_err());
        assert!(tls.rollback_upgrade(FP).await.is_err());
        assert_eq!(fake.writes(), before);
        if changed_snapshot {
            assert!(tls.recorded_status().is_err());
        }
    }
}

#[tokio::test]
async fn upgrade_interrupted_rollback_cannot_reenable_tls_and_cleanup_retries_preserve_unknown_files()
 {
    let dir = tempfile::tempdir().unwrap();
    let paths = Paths::in_directory(dir.path());
    let fake = Fake::new();
    Installer::new(&fake, paths.clone(), payload())
        .unwrap()
        .install(FP)
        .await
        .unwrap();
    let old_config = std::fs::read(&paths.config).unwrap();
    let tls = TlsInstaller::new(&fake, paths.clone(), tls_payload()).unwrap();
    tls.upgrade_from_legacy(FP).await.unwrap();
    let r = tls_record(&paths);
    let new_dir = r["config"]["remoteDir"].as_str().unwrap();
    fake.add(
        &format!("{new_dir}/foreign.txt"),
        NodeKind::File,
        b"preserve",
    );
    fake.state.lock().unwrap().fail_name = Some("supervisor.sh".into());
    assert!(tls.rollback_upgrade(FP).await.is_err());
    assert_eq!(tls_record(&paths)["phase"], "rolling-back");
    assert_eq!(std::fs::read(&paths.config).unwrap(), old_config);
    let writes = fake.writes();
    assert!(tls.disable(FP).await.is_err());
    assert!(tls.resume(FP).await.is_err());
    assert!(tls.upgrade_from_legacy(FP).await.is_err());
    assert_eq!(fake.writes(), writes);
    fake.state.lock().unwrap().fail_name = None;
    assert!(tls.rollback_upgrade(FP).await.unwrap().preserved_directory);
    assert_eq!(
        fake.read(&format!("{new_dir}/foreign.txt")).await.unwrap(),
        b"preserve"
    );
}

#[tokio::test]
async fn legacy_partial_recovery_inspection_allows_missing_owned_files_then_cleanup() {
    let dir = tempfile::tempdir().unwrap();
    let paths = Paths::in_directory(dir.path());
    let fake = Fake::new();
    let legacy = Installer::new(&fake, paths.clone(), payload()).unwrap();
    legacy.install(FP).await.unwrap();
    let mut r = journal(&paths);
    r["phase"] = "uninstalling".into();
    std::fs::write(&paths.journal, serde_json::to_vec(&r).unwrap()).unwrap();
    let remote = r["config"]["remoteDir"].as_str().unwrap();
    fake.state
        .lock()
        .unwrap()
        .nodes
        .remove(&format!("{remote}/supervisor.sh"));
    let before = fake.writes();
    assert_eq!(
        legacy.inspect_recovery(FP).await.unwrap().phase,
        "uninstalling"
    );
    assert_eq!(fake.writes(), before);
    legacy.uninstall(FP).await.unwrap();
    assert!(!paths.journal.exists());
}

#[tokio::test]
async fn legacy_partial_recovery_inspection_rejects_modified_or_unknown_files_without_writes() {
    for runtime_symlink in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::in_directory(dir.path());
        let fake = Fake::new();
        let legacy = Installer::new(&fake, paths.clone(), payload()).unwrap();
        legacy.install(FP).await.unwrap();
        let mut r = journal(&paths);
        r["phase"] = "uninstalling".into();
        std::fs::write(&paths.journal, serde_json::to_vec(&r).unwrap()).unwrap();
        let remote = r["config"]["remoteDir"].as_str().unwrap();
        if runtime_symlink {
            fake.add(
                &format!("{remote}/agent.pid"),
                NodeKind::Symlink,
                b"unknown",
            );
        } else {
            fake.add(&format!("{remote}/token"), NodeKind::File, b"modified");
        }
        let before = fake.writes();
        assert!(legacy.inspect_recovery(FP).await.is_err());
        assert_eq!(fake.writes(), before);
    }
}

#[tokio::test]
async fn migration_partial_backup_summary_inspect_and_explicit_rollback_form_a_valid_recovery_chain()
 {
    for already_restored in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::in_directory(dir.path());
        let fake = Fake::new();
        Installer::new(&fake, paths.clone(), payload())
            .unwrap()
            .install(FP)
            .await
            .unwrap();
        let tls = TlsInstaller::new(&fake, paths.clone(), tls_payload()).unwrap();
        if already_restored {
            tls.upgrade_from_legacy(FP).await.unwrap();
            fake.state.lock().unwrap().fail_name = Some("supervisor.sh".into());
            assert!(tls.rollback_upgrade(FP).await.is_err());
            assert_eq!(tls_record(&paths)["migration"]["step"], "old-restored");
        } else {
            fake.state.lock().unwrap().fail_name = Some("supervisor.sh".into());
            assert!(tls.upgrade_from_legacy(FP).await.is_err());
            assert_eq!(tls_record(&paths)["migration"]["step"], "prepared");
        }
        let r = tls_record(&paths);
        let suffix = r["config"]["remoteDir"]
            .as_str()
            .unwrap()
            .rsplit('-')
            .next()
            .unwrap();
        let backup = dir.path().join(format!(".e1-tls-rollback-{suffix}"));
        std::fs::remove_file(backup.join("legacy-hook.sh")).unwrap();
        // Simulate the real private-backup write/cleanup interruption. Existing
        // journal/config and live old hook still prove the original identity.
        let before = fake.writes();
        let summary = tls.recorded_status().unwrap().unwrap();
        assert_eq!(summary.origin, TlsOrigin::LegacyMigration);
        assert!(summary.rollback_legacy_available);
        assert!(summary.recovery_only);
        assert!(tls.resume(FP).await.is_err());
        assert!(tls.upgrade_from_legacy(FP).await.is_err());
        assert!(tls.disable(FP).await.is_err());
        tls.inspect(FP).await.unwrap();
        assert_eq!(fake.writes(), before);
        fake.state.lock().unwrap().fail_name = None;
        tls.rollback_upgrade(FP).await.unwrap();
        assert!(tls.recorded_status().unwrap().is_none());
    }
}

#[tokio::test]
async fn migration_partial_backup_recovery_still_rejects_changed_or_unknown_evidence_and_other_phases()
 {
    for change in ["backup", "live-config", "unknown", "cutover"] {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::in_directory(dir.path());
        let fake = Fake::new();
        Installer::new(&fake, paths.clone(), payload())
            .unwrap()
            .install(FP)
            .await
            .unwrap();
        if change == "cutover" {
            fake.state.lock().unwrap().unhealthy = true;
        } else {
            fake.state.lock().unwrap().fail_name = Some("supervisor.sh".into());
        }
        let tls = TlsInstaller::new(&fake, paths.clone(), tls_payload()).unwrap();
        assert!(tls.upgrade_from_legacy(FP).await.is_err());
        let r = tls_record(&paths);
        let suffix = r["config"]["remoteDir"]
            .as_str()
            .unwrap()
            .rsplit('-')
            .next()
            .unwrap();
        let backup = dir.path().join(format!(".e1-tls-rollback-{suffix}"));
        std::fs::remove_file(backup.join("legacy-hook.sh")).unwrap();
        match change {
            "backup" => {
                std::fs::write(backup.join("legacy-journal.json"), b"modified backup").unwrap()
            }
            "live-config" => {
                let mut bytes = std::fs::read(&paths.config).unwrap();
                bytes.push(b' ');
                std::fs::write(&paths.config, bytes).unwrap();
            }
            "unknown" => std::fs::write(backup.join("unrecognized.txt"), b"unknown file").unwrap(),
            _ => assert_eq!(r["migration"]["step"], "swap-intent"),
        }
        let before = fake.writes();
        assert!(tls.recorded_status().is_err());
        assert!(tls.inspect(FP).await.is_err());
        assert_eq!(fake.writes(), before);
    }
}

fn updated_tls() -> TlsPayloads {
    TlsPayloads::new(b"authenticated RFCOMM and wifi".to_vec()).unwrap()
}
#[tokio::test]
async fn update_preserves_active_pairing_key_and_legacy_migration_rollback() {
    for migrated in [false, true] {
        let temp = tempfile::tempdir().unwrap();
        let paths = Paths::in_directory(temp.path());
        let fake = Fake::new();
        let tls = TlsInstaller::new(&fake, paths.clone(), tls_payload()).unwrap();
        if migrated {
            Installer::new(&fake, paths.clone(), payload())
                .unwrap()
                .install(FP)
                .await
                .unwrap();
            tls.upgrade_from_legacy(FP).await.unwrap();
        } else {
            tls.install(FP).await.unwrap();
        }
        let before = std::fs::read(&paths.config).unwrap();
        let hook = fake.read(HOOK).await.unwrap();
        let first = tls_record(&paths);
        let d = first["config"]["remoteDir"].as_str().unwrap().to_owned();
        let key = fake.read(&format!("{d}/server-key.der")).await.unwrap();
        let upgrade = TlsInstaller::new(&fake, paths.clone(), updated_tls()).unwrap();
        assert!(upgrade.recorded_status().unwrap().unwrap().update_available);
        fake.state.lock().unwrap().host = Some("192.168.1.5".parse().unwrap());
        assert_eq!(upgrade.update_agent(FP).await.unwrap().phase, "installed");
        assert!(!upgrade.recorded_status().unwrap().unwrap().update_available);
        assert_eq!(std::fs::read(&paths.config).unwrap(), before);
        assert_eq!(fake.read(HOOK).await.unwrap(), hook);
        assert_eq!(
            fake.read(&format!("{d}/server-key.der")).await.unwrap(),
            key
        );
        assert_eq!(
            fake.read(&format!("{d}/e1-wifi-agent")).await.unwrap(),
            b"authenticated RFCOMM and wifi"
        );
        assert_eq!(upgrade.inspect(FP).await.unwrap().phase, "installed");
        assert!(tls_record(&paths).get("update").is_none());
        if migrated {
            upgrade.rollback_upgrade(FP).await.unwrap();
        } else {
            upgrade.rollback(FP).await.unwrap();
        }
    }
}

#[tokio::test]
async fn failed_update_restores_previous_verified_bytes_and_never_accepts_foreign_staging() {
    let temp = tempfile::tempdir().unwrap();
    let paths = Paths::in_directory(temp.path());
    let fake = Fake::new();
    let original = TlsInstaller::new(&fake, paths.clone(), tls_payload()).unwrap();
    original.install(FP).await.unwrap();
    let old = tls_record(&paths);
    let d = old["config"]["remoteDir"].as_str().unwrap();
    let upgrade = TlsInstaller::new(&fake, paths.clone(), updated_tls()).unwrap();
    let writes = fake.writes();
    assert!(upgrade.update_agent(&"cd".repeat(32)).await.is_err());
    assert_eq!(fake.writes(), writes);
    fake.state.lock().unwrap().reject_candidate_once = true;
    assert!(upgrade.update_agent(FP).await.is_err());
    assert!(!fake.state.lock().unwrap().reject_candidate_once);
    assert_eq!(
        fake.read(&format!("{d}/e1-wifi-agent")).await.unwrap(),
        b"TLS-capable fixture helper"
    );
    assert_eq!(
        fake.kind(&format!("{d}/enabled")).await.unwrap(),
        NodeKind::File
    );
    fake.state.lock().unwrap().unhealthy = false;
    if tls_record(&paths).get("update").is_some() {
        upgrade.recover_agent(FP).await.unwrap();
    }
    assert_eq!(tls_record(&paths), old);
    fake.add(&format!("{d}/.agent-next"), NodeKind::Symlink, b"foreign");
    let writes = fake.writes();
    assert!(upgrade.update_agent(FP).await.is_err());
    assert_eq!(fake.writes(), writes);
    assert_eq!(tls_record(&paths), old);
}

#[tokio::test]
async fn disconnect_after_atomic_exchange_resumes_only_known_agent_recovery() {
    let temp = tempfile::tempdir().unwrap();
    let paths = Paths::in_directory(temp.path());
    let fake = Fake::new();
    TlsInstaller::new(&fake, paths.clone(), tls_payload())
        .unwrap()
        .install(FP)
        .await
        .unwrap();
    let old = tls_record(&paths);
    let upgrade = TlsInstaller::new(&fake, paths.clone(), updated_tls()).unwrap();
    fake.state.lock().unwrap().fail_swap_after = true;
    assert!(upgrade.update_agent(FP).await.is_err());
    assert_eq!(upgrade.inspect(FP).await.unwrap().phase, "update-pending");
    let writes = fake.writes();
    assert!(upgrade.resume(FP).await.is_err());
    assert!(upgrade.disable(FP).await.is_err());
    assert!(upgrade.rollback(FP).await.is_err());
    assert_eq!(fake.writes(), writes);
    fake.state.lock().unwrap().fail_swap_after = false;
    upgrade.recover_agent(FP).await.unwrap();
    assert_eq!(tls_record(&paths), old);
    assert_eq!(upgrade.inspect(FP).await.unwrap().phase, "installed");
}

#[tokio::test]
async fn legacy_maintenance_never_needs_to_ship_or_install_a_v2_program() {
    let temp = tempfile::tempdir().unwrap();
    let paths = Paths::in_directory(temp.path());
    let fake = Fake::new();
    let maintenance = Installer::maintenance(&fake, paths.clone()).unwrap();
    assert!(maintenance.install(FP).await.is_err());
    assert_eq!(fake.writes(), 0);
    Installer::new(&fake, paths, payload())
        .unwrap()
        .install(FP)
        .await
        .unwrap();
    assert_eq!(maintenance.inspect(FP).await.unwrap().phase, "installed");
    maintenance.disable(FP).await.unwrap();
    maintenance.resume(FP).await.unwrap();
    maintenance.uninstall(FP).await.unwrap();
}

#[tokio::test]
async fn interrupted_launch_with_enabled_marker_can_be_explicitly_recovered() {
    let temp = tempfile::tempdir().unwrap();
    let paths = Paths::in_directory(temp.path());
    let fake = Fake::new();
    TlsInstaller::new(&fake, paths.clone(), tls_payload())
        .unwrap()
        .install(FP)
        .await
        .unwrap();
    let original = tls_record(&paths);
    let upgrade = TlsInstaller::new(&fake, paths.clone(), updated_tls()).unwrap();
    fake.state.lock().unwrap().fail_launch = true;
    assert!(matches!(
        upgrade.update_agent(FP).await,
        Err(Error::RecoveryNeeded)
    ));
    assert_eq!(upgrade.inspect(FP).await.unwrap().phase, "update-pending");
    fake.state.lock().unwrap().fail_launch = false;
    upgrade.recover_agent(FP).await.unwrap();
    assert_eq!(tls_record(&paths), original);
    assert!(!fake.state.lock().unwrap().needs_launch);
}

#[tokio::test]
async fn tls_maintenance_without_wlan_requires_a_verified_alternative() {
    let tmp = tempfile::tempdir().unwrap();
    let paths = Paths::in_directory(tmp.path());
    let fake = Fake::new();
    let tls = TlsInstaller::new(&fake, paths.clone(), tls_payload()).unwrap();
    tls.install(FP).await.unwrap();
    let before = std::fs::read(&paths.config).unwrap();
    let upgrade = TlsInstaller::new(&fake, paths.clone(), updated_tls()).unwrap();
    let count = fake.writes();
    fake.state.lock().unwrap().no_wifi = true;
    assert!(upgrade.update_agent(FP).await.is_err());
    assert_eq!(fake.writes(), count);
    {
        let mut s = fake.state.lock().unwrap();
        s.direct_health = true;
        s.unhealthy = true;
    }
    assert!(upgrade.update_agent(FP).await.is_err());
    assert_eq!(fake.writes(), count);
    fake.state.lock().unwrap().unhealthy = false;
    assert_eq!(upgrade.update_agent(FP).await.unwrap().phase, "installed");
    assert_eq!(std::fs::read(&paths.config).unwrap(), before);
    assert!(tls_record(&paths).get("update").is_none());
}

#[tokio::test]
async fn fresh_tls_pairing_can_start_direct_and_acquire_a_lan_hint_later() {
    let tmp = tempfile::tempdir().unwrap();
    let paths = Paths::in_directory(tmp.path());
    let fake = Fake::new();
    let tls = TlsInstaller::new(&fake, paths.clone(), tls_payload()).unwrap();
    fake.state.lock().unwrap().no_wifi = true;
    let count = fake.writes();
    assert!(tls.install(FP).await.is_err());
    assert_eq!(fake.writes(), count);
    assert!(!paths.config.exists());
    fake.state.lock().unwrap().direct_health = true;
    let status = tls.install(FP).await.unwrap();
    assert!(status.host.is_none());
    assert_eq!(status.phase, "installed");
    let original = tls_record(&paths);
    assert_eq!(original["config"]["host"], "bluetooth");
    assert!(tls.inspect(FP).await.unwrap().host.is_none());
    let current: PairingConfig =
        serde_json::from_slice(&std::fs::read(&paths.config).unwrap()).unwrap();
    assert!(
        matches!(current.client().unwrap().ping(), Err(e1_desktop_core::Error::Io(e)) if e.kind() == std::io::ErrorKind::NotConnected)
    );
    let mut invalid = original["config"].clone();
    for host in ["0.0.0.0", "1.1.1.1", "localhost", ""] {
        invalid["host"] = host.into();
        assert!(
            serde_json::from_value::<PairingConfig>(invalid.clone())
                .map_or(true, |c| c.client().is_err())
        );
    }
    fake.state.lock().unwrap().no_wifi = false;
    assert_eq!(
        tls.resume(FP).await.unwrap().host,
        Some(Ipv4Addr::new(10, 33, 7, 19))
    );
    let online = tls_record(&paths);
    assert_eq!(online["config"]["host"], "10.33.7.19");
    for field in ["token", "tlsCaDer", "tlsServerName", "fingerprint"] {
        assert_eq!(original["config"][field], online["config"][field]);
    }
}

#[tokio::test]
async fn fresh_direct_pairing_needs_successful_tls_health_before_commit() {
    let tmp = tempfile::tempdir().unwrap();
    let paths = Paths::in_directory(tmp.path());
    let fake = Fake::new();
    let tls = TlsInstaller::new(&fake, paths.clone(), tls_payload()).unwrap();
    {
        let mut s = fake.state.lock().unwrap();
        s.no_wifi = true;
        s.direct_health = true;
        s.unhealthy = true;
    }
    assert!(tls.install(FP).await.is_err());
    assert!(!paths.config.exists());
    assert_eq!(tls.inspect(FP).await.unwrap().phase, "recovery-needed");
    fake.state.lock().unwrap().unhealthy = false;
    assert_eq!(tls.resume(FP).await.unwrap().phase, "installed");
}
