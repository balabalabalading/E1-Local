//! Explicit fresh TLS transactions; legacy migration is deliberately separate.
use super::*;
mod migration;
mod update;
use migration::Migration;

const TLS_OWNER: &str = "sogou-e1-local-persistent-tls-v1";
const TLS_FILES: [&str; 6] = [
    "boot-hook.staged",
    "e1-wifi-agent",
    "server-cert.der",
    "server-key.der",
    "supervisor.sh",
    "token",
];
const SUPERVISOR: &[u8] = include_bytes!("../../../device/service/supervisor-tls.sh");
const HOOK_TEMPLATE: &str = include_str!("../../../device/service/boot-hook.sh.in");

pub(super) fn journal_path(paths: &Paths) -> PathBuf {
    paths.journal.with_file_name("persistent-tls-install.json")
}
pub(super) fn reject_legacy(paths: &Paths) -> Result<()> {
    match fs::symlink_metadata(journal_path(paths)) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e.into()),
        Ok(_) => Err(Error::Conflict(
            "TLS installation state exists; use the explicit TLS installer",
        )),
    }
}

/// Intentionally incompatible with legacy Payloads. The installed helper must
/// pass authenticated TLS PING and LIST before any v3 config can be committed.
pub struct TlsPayloads {
    agent: Vec<u8>,
}
impl TlsPayloads {
    pub fn new(agent: Vec<u8>) -> Result<Self> {
        if agent.is_empty() {
            return Err(Error::Invalid("A TLS-capable helper is required"));
        }
        Ok(Self { agent })
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum TlsOrigin {
    #[default]
    Fresh,
    LegacyMigration,
}
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TlsRecordedStatus {
    pub update_available: bool,
    pub origin: TlsOrigin,
    pub installation: InstallationStatus,
    pub rollback_legacy_available: bool,
    pub recovery_only: bool,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct TlsRecord {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    update: Option<update::Change>,
    owner: String,
    #[serde(default)]
    origin: TlsOrigin,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    migration: Option<Migration>,
    phase: String,
    config: PairingConfig,
    hashes: BTreeMap<String, String>,
    manifest_hash: String,
    #[serde(default)]
    created_directory: bool,
    #[serde(default)]
    created_parent: bool,
    #[serde(default)]
    staged_complete: bool,
}
impl TlsRecord {
    fn validate(&self) -> Result<()> {
        self.config.validate()?;
        if self.owner != TLS_OWNER
            || self.config.protocol_version != 3
            || !self.config.is_persistent()
            || ![
                "planned",
                "staged",
                "hook-installed",
                "installed",
                "disabled",
                "recovery-needed",
                "rolling-back",
            ]
            .contains(&self.phase.as_str())
            || (self.staged_complete && !self.created_directory)
            || (self.phase == "installed" && !self.staged_complete)
            || self.hashes.keys().map(String::as_str).collect::<Vec<_>>() != TLS_FILES
            || !self.hashes.values().all(|h| hex(h, 64))
            || !hex(&self.manifest_hash, 64)
        {
            return Err(Error::InvalidRecord);
        }
        if let Some(change) = &self.update {
            change.validate(self)?;
        }
        if (self.origin == TlsOrigin::LegacyMigration) != self.migration.is_some() {
            return Err(Error::InvalidRecord);
        }
        if let Some(m) = &self.migration {
            m.validate()?;
        }
        Ok(())
    }
    fn status(&self) -> InstallationStatus {
        InstallationStatus {
            phase: if self.update.is_some() {
                "update-pending".into()
            } else {
                self.phase.clone()
            },
            host: self.config.host,
            remote_dir: Some(self.config.remote_dir.clone()),
            preserved_directory: false,
        }
    }
    fn manifest(&self) -> Result<Vec<u8>> {
        self.manifest_for(&self.hashes)
    }
    fn manifest_for(&self, hashes: &BTreeMap<String, String>) -> Result<Vec<u8>> {
        let mut bytes=serde_json::to_vec(&serde_json::json!({"owner":TLS_OWNER,"fingerprint":self.config.fingerprint,"remoteDir":self.config.remote_dir,"hashes":hashes})).map_err(|_| Error::InvalidRecord)?;
        bytes.push(b'\n');
        Ok(bytes)
    }
}

/// Fresh install and explicit legacy-migration transactions. `install` retains
/// its fresh-only guard; `upgrade_from_legacy` is the separate migration entry.
pub struct TlsInstaller<'a, R: Remote> {
    remote: &'a R,
    paths: Paths,
    payloads: TlsPayloads,
}
impl<'a, R: Remote> TlsInstaller<'a, R> {
    pub fn new(remote: &'a R, paths: Paths, payloads: TlsPayloads) -> Result<Self> {
        paths.validate()?;
        if journal_path(&paths) == paths.config || journal_path(&paths) == paths.journal {
            return Err(Error::Invalid(
                "TLS sidecar must be distinct from legacy journal and pairing paths",
            ));
        }
        Ok(Self {
            remote,
            paths,
            payloads,
        })
    }
    fn record(&self) -> Result<Option<TlsRecord>> {
        let r = self.read_record()?;
        if r.as_ref().is_some_and(|r| r.update.is_some()) {
            return Err(Error::RecoveryNeeded);
        }
        Ok(r)
    }
    fn read_record(&self) -> Result<Option<TlsRecord>> {
        let r: Option<TlsRecord> = read_json(&journal_path(&self.paths), 256 * 1024)?;
        if let Some(r) = &r {
            r.validate()?;
        }
        Ok(r)
    }
    fn save(&self, r: &TlsRecord) -> Result<()> {
        r.validate()?;
        write_private(&journal_path(&self.paths), r)
    }
    fn current(&self) -> Result<Option<PairingConfig>> {
        let _guard = lock(&self.paths.config.with_extension("json.lock"))?;
        let c: Option<PairingConfig> = read_json(&self.paths.config, 64 * 1024)?;
        if let Some(c) = &c {
            c.validate()?;
        }
        Ok(c)
    }
    fn stage_dir(&self, r: &TlsRecord) -> Result<PathBuf> {
        r.validate()?;
        let suffix = r
            .config
            .remote_dir
            .strip_prefix("/userdata/.e1-local-agent-")
            .ok_or(Error::InvalidRecord)?;
        Ok(self
            .paths
            .journal
            .parent()
            .ok_or(Error::InvalidRecord)?
            .join(format!(".e1-tls-stage-{suffix}")))
    }
    fn local_credentials(&self, r: &TlsRecord) -> Result<BTreeMap<String, Vec<u8>>> {
        let directory = self.stage_dir(r)?;
        private_stage(&directory, false)?;
        let mut result = BTreeMap::new();
        for name in ["server-cert.der", "server-key.der"] {
            let p = directory.join(name);
            if !plain_local(&p)? {
                return Err(Error::InvalidRecord);
            }
            let bytes = fs::read(p)?;
            if bytes.len() > 64 * 1024 || digest(&bytes) != r.hashes[name] {
                return Err(Error::InvalidRecord);
            }
            result.insert(name.into(), bytes);
        }
        Ok(result)
    }
    fn clean_stage(&self, r: &TlsRecord) -> Result<()> {
        let d = self.stage_dir(r)?;
        if !stage_exists(&d)? {
            return Ok(());
        }
        private_stage(&d, false)?;
        // Validate everything before deleting even one credential. Unknown
        // content is never recursively removed or silently discarded.
        for entry in fs::read_dir(&d)? {
            let entry = entry?;
            let name = entry.file_name();
            let name = name.to_str().ok_or(Error::InvalidRecord)?;
            if !["server-cert.der", "server-key.der"].contains(&name)
                || !plain_local(&entry.path())?
                || digest(&fs::read(entry.path())?) != r.hashes[name]
            {
                return Err(Error::InvalidRecord);
            }
        }
        for name in ["server-cert.der", "server-key.der"] {
            remove_local(&d.join(name))?;
        }
        fs::remove_dir(d)?;
        Ok(())
    }
    async fn preflight(&self, expected: &str, r: Option<&TlsRecord>) -> Result<()> {
        if let Some(r) = r.filter(|r| r.origin == TlsOrigin::LegacyMigration) {
            return self.migration_preflight(expected, r).await;
        }
        if !hex(expected, 64)
            || self.remote.fingerprint() != expected
            || r.is_some_and(|r| r.config.fingerprint != expected)
        {
            return Err(Error::Identity);
        }
        match fs::symlink_metadata(&self.paths.journal) {
            Ok(_) => {
                return Err(Error::Conflict(
                    "Legacy persistent installation exists; explicit TLS migration is required",
                ));
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
        let current = self.current()?;
        if current
            .as_ref()
            .is_some_and(|c| r.is_none_or(|r| !c.same_pairing(&r.config)))
        {
            return Err(Error::Conflict(
                "An existing or newer pairing requires explicit migration",
            ));
        }
        if !self.remote.userdata_layout().await?
            || self.remote.kind(BOOT).await? != NodeKind::File
            || canonical(&self.remote.read(BOOT).await?)? != canonical(SUPPORTED_BOOT.as_bytes())?
        {
            return Err(Error::Conflict(
                "Unsupported factory userdata startup layout",
            ));
        }
        if self.remote.kind(OEM_HOOK).await? != NodeKind::Absent {
            return Err(Error::Conflict("OEM startup hook is occupied"));
        }
        match self.remote.kind(HOOK).await? {
            NodeKind::Absent => {}
            NodeKind::File if r.is_some_and(|r| r.hashes.contains_key("boot-hook.staged")) => {
                if self.remote.sha256(HOOK).await?
                    != r.ok_or(Error::InvalidRecord)?.hashes["boot-hook.staged"]
                {
                    return Err(Error::Conflict(
                        "Startup hook is not owned by this TLS installation",
                    ));
                }
            }
            _ => {
                return Err(Error::Conflict(
                    "Startup hook is occupied or has unknown type",
                ));
            }
        }
        if ![NodeKind::Absent, NodeKind::Directory].contains(&self.remote.kind(HOOK_PARENT).await?)
        {
            return Err(Error::Conflict("Startup parent is not a regular directory"));
        }
        Ok(())
    }
    async fn validate_remote(&self, r: &TlsRecord, complete: bool) -> Result<()> {
        let d = &r.config.remote_dir;
        match self.remote.kind(d).await? {
            NodeKind::Absent if !complete => {}
            NodeKind::Directory => {}
            _ => return Err(Error::Conflict("TLS installation directory changed")),
        }
        for (name, hash) in r.hashes.iter().chain(std::iter::once((
            &"install.json".to_owned(),
            &r.manifest_hash,
        ))) {
            let path = format!("{d}/{name}");
            match self.remote.kind(&path).await? {
                NodeKind::Absent if !complete => {}
                NodeKind::File if self.remote.sha256(&path).await? == *hash => {}
                _ => {
                    return Err(Error::Conflict(
                        "TLS installation file changed; recovery retained",
                    ));
                }
            }
        }
        for name in RUNTIME {
            if ![NodeKind::Absent, NodeKind::File]
                .contains(&self.remote.kind(&format!("{d}/{name}")).await?)
            {
                return Err(Error::Conflict("TLS runtime path has unknown type"));
            }
        }
        Ok(())
    }
    pub async fn inspect(&self, expected: &str) -> Result<InstallationStatus> {
        let _guard = lock(&self.paths.journal.with_extension("lock"))?;
        let r = self.read_record()?;
        self.preflight(expected, r.as_ref()).await?;
        if let Some(r) = r.as_ref().filter(|r| r.update.is_some()) {
            self.validate_update(expected, r).await?;
            return Ok(r.status());
        }
        if let Some(r) = r {
            let partial_cleanup =
                r.origin == TlsOrigin::LegacyMigration && r.phase == "rolling-back";
            self.validate_remote(&r, r.staged_complete && !partial_cleanup)
                .await?;
            Ok(r.status())
        } else {
            Ok(InstallationStatus {
                phase: "not-installed".into(),
                host: None,
                remote_dir: None,
                preserved_directory: false,
            })
        }
    }
    pub async fn install(&self, expected: &str) -> Result<InstallationStatus> {
        let _guard = lock(&self.paths.journal.with_extension("lock"))?;
        if let Some(r) = self.record()? {
            if r.origin == TlsOrigin::LegacyMigration {
                return Err(Error::Conflict(
                    "Use explicit upgrade or resume for TLS migration",
                ));
            }
            return self.resume_locked(expected, r).await;
        }
        self.preflight(expected, None).await?;
        let host = self.remote.tls_host(None).await?;
        let directory = format!("/userdata/.e1-local-agent-{}", random_hex(8)?);
        if self.remote.kind(&directory).await? != NodeKind::Absent {
            return Err(Error::Conflict("TLS staging directory already exists"));
        }
        let material = e1_pairing::issue(expected, SystemTime::now()).map_err(|_| {
            Error::Invalid("Cannot issue TLS pairing identity; check the system clock")
        })?;
        let key = material.server_pkcs8().to_vec();
        let config = PairingConfig {
            host,
            port: 47437,
            token: random_hex(32)?,
            remote_dir: directory,
            fingerprint: expected.into(),
            protocol_version: 3,
            tls_ca_der: Some(e1_pairing::encode_ca(&material.ca_der)),
            tls_server_name: Some(material.server_name),
            lifecycle: "persistent".into(),
            started_at: None,
            extra: BTreeMap::new(),
        };
        let mut r = TlsRecord {
            update: None,
            owner: TLS_OWNER.into(),
            origin: TlsOrigin::Fresh,
            migration: None,
            phase: "planned".into(),
            config,
            hashes: BTreeMap::new(),
            manifest_hash: String::new(),
            created_directory: false,
            created_parent: false,
            staged_complete: false,
        };
        let mut files = self.static_files(&r);
        files.insert("server-cert.der".into(), material.leaf_der);
        files.insert("server-key.der".into(), key);
        r.hashes = files.iter().map(|(n, b)| (n.clone(), digest(b))).collect();
        r.manifest_hash = digest(&r.manifest()?);
        // Persist only public identity and credential hashes, never private key body.
        self.save(&r)?;
        let result = (|| -> Result<()> {
            let d = self.stage_dir(&r)?;
            private_stage(&d, true)?;
            for name in ["server-cert.der", "server-key.der"] {
                write_stage_new(&d.join(name), &files[name])?;
            }
            Ok(())
        })();
        if result.is_err() {
            r.phase = "recovery-needed".into();
            self.save(&r)?;
            return Err(Error::RecoveryNeeded);
        }
        self.resume_locked(expected, r).await
    }
    fn static_files(&self, r: &TlsRecord) -> BTreeMap<String, Vec<u8>> {
        BTreeMap::from([
            ("e1-wifi-agent".into(), self.payloads.agent.clone()),
            ("supervisor.sh".into(), SUPERVISOR.to_vec()),
            ("token".into(), format!("{}\n", r.config.token).into_bytes()),
            (
                "boot-hook.staged".into(),
                HOOK_TEMPLATE
                    .replace("@SERVICE_DIR@", &r.config.remote_dir)
                    .into_bytes(),
            ),
        ])
    }
    pub async fn resume(&self, expected: &str) -> Result<InstallationStatus> {
        let _guard = lock(&self.paths.journal.with_extension("lock"))?;
        self.resume_locked(
            expected,
            self.record()?
                .ok_or(Error::Conflict("No TLS recovery record"))?,
        )
        .await
    }
    async fn resume_locked(&self, expected: &str, mut r: TlsRecord) -> Result<InstallationStatus> {
        if r.origin == TlsOrigin::LegacyMigration {
            return self.resume_migration_locked(expected, r).await;
        }
        if r.phase == "rolling-back" {
            return Err(Error::Conflict(
                "TLS cleanup is incomplete; continue rollback",
            ));
        }
        self.preflight(expected, Some(&r)).await?;
        self.validate_remote(&r, r.staged_complete).await?;
        let current = self.current()?;
        let host = self.remote.tls_host(r.config.host).await?;
        r.config.host = host;
        self.save(&r)?;
        let result = self.activate(&mut r, &current).await;
        match result {
            Ok(s) => Ok(s),
            Err(_) => {
                r.phase = "recovery-needed".into();
                let saved = self.save(&r);
                let stopped = if r.created_directory
                    && self.remote.kind(&r.config.remote_dir).await? == NodeKind::Directory
                {
                    self.remote.stop_owned(&r.config.remote_dir).await
                } else {
                    Ok(())
                };
                if saved.is_err() || stopped.is_err() {
                    Err(Error::RollbackIncomplete)
                } else {
                    Err(Error::RecoveryNeeded)
                }
            }
        }
    }
    async fn stage_remote(&self, r: &mut TlsRecord) -> Result<()> {
        let d = r.config.remote_dir.clone();
        if !r.created_directory {
            if self.remote.kind(&d).await? != NodeKind::Absent {
                return Err(Error::Conflict(
                    "Unconfirmed TLS staging directory preserved",
                ));
            }
            self.remote.mkdir(&d).await?;
            r.created_directory = true;
            self.save(r)?;
        }
        let mut files = self.static_files(r);
        // Only need host credentials while uploading a missing certificate/key.
        let missing_credential = self.remote.kind(&format!("{d}/server-cert.der")).await?
            == NodeKind::Absent
            || self.remote.kind(&format!("{d}/server-key.der")).await? == NodeKind::Absent;
        if missing_credential {
            files.extend(self.local_credentials(r)?);
        }
        for (name, bytes) in files {
            let path = format!("{d}/{name}");
            if self.remote.kind(&path).await? == NodeKind::Absent {
                if digest(&bytes) != r.hashes[&name] {
                    return Err(Error::Conflict(
                        "Payload changed during pending TLS transaction",
                    ));
                }
                self.remote
                    .put_new(
                        &path,
                        &bytes,
                        if ["e1-wifi-agent", "supervisor.sh"].contains(&name.as_str()) {
                            0o700
                        } else {
                            0o600
                        },
                    )
                    .await?;
            }
        }
        if self.remote.kind(&format!("{d}/install.json")).await? == NodeKind::Absent {
            self.remote
                .put_new(&format!("{d}/install.json"), &r.manifest()?, 0o600)
                .await?;
        }
        self.validate_remote(r, true).await?;
        r.staged_complete = true;
        r.phase = "staged".into();
        self.save(r)?;
        Ok(())
    }
    async fn activate(
        &self,
        r: &mut TlsRecord,
        current: &Option<PairingConfig>,
    ) -> Result<InstallationStatus> {
        let initial_hash = if r.migration.is_some() {
            Some(self.config_raw_hash()?)
        } else {
            None
        };
        self.stage_remote(r).await?;
        let d = r.config.remote_dir.clone();
        if self.remote.kind(HOOK_PARENT).await? == NodeKind::Absent {
            self.remote.mkdir(HOOK_PARENT).await?;
            r.created_parent = true;
            self.save(r)?;
        }
        self.preflight(&r.config.fingerprint, Some(r)).await?;
        if self.remote.kind(HOOK).await? == NodeKind::Absent {
            self.remote
                .publish_hook(&format!("{d}/boot-hook.staged"))
                .await?;
        }
        r.phase = "hook-installed".into();
        self.save(r)?;
        if self.remote.kind(&format!("{d}/enabled")).await? == NodeKind::Absent {
            self.remote
                .put_new(&format!("{d}/enabled"), b"", 0o600)
                .await?;
        }
        self.remote.launch(&d).await?;
        if !self.remote.healthy(&r.config).await? {
            return Err(Error::Remote);
        }
        if let Some(m) = r.migration.as_mut() {
            m.pending_config_hash = Some(digest(
                &serde_json::to_vec(&r.config).map_err(|_| Error::InvalidRecord)?,
            ));
            self.save(r)?;
        }
        {
            let _guard = lock(&self.paths.config.with_extension("json.lock"))?;
            let actual: Option<PairingConfig> = read_json(&self.paths.config, 64 * 1024)?;
            if initial_hash
                .as_ref()
                .is_some_and(|h| self.config_raw_hash().ok().as_ref() != Some(h))
            {
                return Err(Error::Conflict("Pairing bytes changed during migration"));
            }
            if &actual != current {
                return Err(Error::Conflict("Pairing changed; newer config preserved"));
            }
            write_private(&self.paths.config, &r.config)?;
        }
        r.phase = "installed".into();
        if let Some(m) = r.migration.as_mut() {
            m.committed_config_hash = m.pending_config_hash.take();
            m.step = "committed".into();
        }
        self.save(r)?;
        self.clean_stage(r)?;
        Ok(r.status())
    }
    pub async fn disable(&self, expected: &str) -> Result<InstallationStatus> {
        let _guard = lock(&self.paths.journal.with_extension("lock"))?;
        let mut r = self
            .record()?
            .ok_or(Error::Conflict("No TLS installation"))?;
        if r.phase == "rolling-back" {
            return Err(Error::Conflict(
                "TLS cleanup is incomplete; continue rollback",
            ));
        }
        if r.origin == TlsOrigin::LegacyMigration && self.migration_recovery_only(&r)? {
            return Err(Error::Conflict(
                "Incomplete recovery backups permit only explicit rollback_upgrade",
            ));
        }
        self.preflight(expected, Some(&r)).await?;
        self.validate_remote(&r, false).await?;
        if r.created_directory
            && self.remote.kind(&r.config.remote_dir).await? == NodeKind::Directory
        {
            self.remote.stop_owned(&r.config.remote_dir).await?;
        }
        r.phase = "disabled".into();
        self.save(&r)?;
        Ok(r.status())
    }
    /// Explicit fresh-install cleanup. It never restores or deletes a v2 service.
    pub async fn rollback(&self, expected: &str) -> Result<InstallationStatus> {
        let _guard = lock(&self.paths.journal.with_extension("lock"))?;
        let mut r = self
            .record()?
            .ok_or(Error::Conflict("No TLS recovery record"))?;
        if r.origin == TlsOrigin::LegacyMigration {
            return Err(Error::Conflict(
                "Use explicit rollback_upgrade to restore the legacy installation",
            ));
        }
        self.preflight(expected, Some(&r)).await?;
        self.validate_remote(&r, false).await?;
        // Prove local staged credentials before remote destruction as well.
        let stage = self.stage_dir(&r)?;
        if stage_exists(&stage)? {
            private_stage(&stage, false)?;
            for entry in fs::read_dir(&stage)? {
                let e = entry?;
                let n = e.file_name();
                let n = n.to_str().ok_or(Error::InvalidRecord)?;
                if !["server-cert.der", "server-key.der"].contains(&n)
                    || !plain_local(&e.path())?
                    || digest(&fs::read(e.path())?) != r.hashes[n]
                {
                    return Err(Error::InvalidRecord);
                }
            }
        }
        r.phase = "rolling-back".into();
        self.save(&r)?;
        let d = &r.config.remote_dir;
        let kind = self.remote.kind(d).await?;
        if kind == NodeKind::Directory && r.created_directory {
            self.remote.stop_owned(d).await?;
        }
        if r.created_directory {
            if self.remote.kind(HOOK).await? == NodeKind::File {
                self.remote.remove(HOOK).await?;
            }
            for name in r
                .hashes
                .keys()
                .map(String::as_str)
                .chain(std::iter::once("install.json"))
                .chain(RUNTIME)
            {
                let p = format!("{d}/{name}");
                if self.remote.kind(&p).await? == NodeKind::File {
                    self.remote.remove(&p).await?;
                }
            }
        }
        let retained = kind == NodeKind::Directory
            && (!r.created_directory || self.remote.rmdir(d).await.is_err());
        if r.created_parent {
            let _ = self.remote.rmdir(HOOK_PARENT).await;
        }
        {
            let _guard = lock(&self.paths.config.with_extension("json.lock"))?;
            let current: Option<PairingConfig> = read_json(&self.paths.config, 64 * 1024)?;
            if current.as_ref().is_some_and(|c| c.same_pairing(&r.config)) {
                remove_local(&self.paths.config)?;
            }
        }
        self.clean_stage(&r)?;
        remove_local(&journal_path(&self.paths))?;
        let mut status = r.status();
        status.phase = "rolled-back".into();
        status.preserved_directory = retained;
        Ok(status)
    }
}

fn private_stage(path: &Path, create: bool) -> Result<()> {
    if create {
        #[cfg(unix)]
        let builder = {
            use std::os::unix::fs::DirBuilderExt;
            let mut builder = fs::DirBuilder::new();
            builder.mode(0o700);
            builder
        };
        #[cfg(not(unix))]
        let builder = fs::DirBuilder::new();
        builder.create(path)?;
    }
    let metadata = fs::symlink_metadata(path)?;
    if !metadata.is_dir() || metadata.file_type().is_symlink() {
        return Err(Error::InvalidRecord);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if metadata.permissions().mode() & 0o777 != 0o700 {
            return Err(Error::InvalidRecord);
        }
    }
    Ok(())
}
fn write_stage_new(path: &Path, bytes: &[u8]) -> Result<()> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600).custom_flags(libc::O_NOFOLLOW);
    }
    let mut f = options.open(path)?;
    f.write_all(bytes)?;
    f.sync_all()?;
    Ok(())
}

fn stage_exists(path: &Path) -> Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e.into()),
    }
}
