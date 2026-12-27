//! Explicit userdata-only installation transactions. No API enumerates or opens
//! USB, generates an ADB key, or installs anything on construction.
mod native;
mod tls;
use async_trait::async_trait;
use fs2::FileExt;
pub use native::NativeRemote;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::net::Ipv4Addr;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};
pub use tls::{TlsInstaller, TlsOrigin, TlsPayloads, TlsRecordedStatus};

pub const BOOT: &str = "/etc/init.d/S98_lunch_init";
pub const HOOK: &str = "/data/cfg/rockchip_test/auto_reboot.sh";
pub const OEM_HOOK: &str = "/oem/rockchip_test/auto_reboot.sh";
pub const HOOK_PARENT: &str = "/data/cfg/rockchip_test";
pub const OWNER: &str = "sogou-e1-local-persistent-v1";
const FILES: [&str; 4] = [
    "boot-hook.staged",
    "e1-wifi-agent",
    "supervisor.sh",
    "token",
];
const RUNTIME: [&str; 5] = [
    "enabled",
    "supervisor.pid",
    "agent.pid",
    "supervisor.log",
    "supervisor.lock",
];
pub const SUPPORTED_BOOT: &str = r#"source /etc/profile.d/RkEnv.sh
case "$1" in
  start)
        aplay /usr/lib/silence.wav
        source /usr/bin/RkLunch.sh
        #recovery test
        if [ -e "/oem/rockchip_test/auto_reboot.sh" ]; then
            mkdir /data/cfg/rockchip_test
            cp /oem/rockchip_test/auto_reboot.sh /data/cfg/rockchip_test
        fi
        source /data/cfg/rockchip_test/auto_reboot.sh &
        ;;
  stop)
        printf "stop finished\n"
        ;;
  *)
        echo "Usage: $0 {start|stop}"
        exit 1
        ;;
esac
exit 0
"#;

pub type Result<T> = std::result::Result<T, Error>;
#[derive(Debug)]
pub enum Error {
    Io(io::Error),
    Invalid(&'static str),
    Identity,
    Conflict(&'static str),
    InvalidRecord,
    Busy,
    Remote,
    Random,
    RecoveryNeeded,
    RollbackIncomplete,
}
impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Io(_) => "Cannot access local installation state; existing files were preserved",
            Self::Invalid(s) | Self::Conflict(s) => s,
            Self::Identity => "USB device fingerprint does not match the requested pairing",
            Self::InvalidRecord => "Installation record is invalid; refusing to overwrite or delete",
            Self::Busy => "Another installation or pairing transaction is running",
            Self::Remote => "E1 operation did not complete successfully",
            Self::Random => "Cannot generate installation identity",
            Self::RecoveryNeeded => "Installation is disabled and recovery state retained; reconnect USB and resume or uninstall",
            Self::RollbackIncomplete => "Recovery could not be confirmed; installation journal retained for USB inspection",
        })
    }
}
impl std::error::Error for Error {}
impl From<io::Error> for Error {
    fn from(e: io::Error) -> Self {
        Self::Io(e)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum NodeKind {
    Absent,
    File,
    Directory,
    Symlink,
    Other,
}

/// Contains a secret. Deliberately does not implement Debug; never return this
/// or the journal over IPC. Public operation results use InstallationStatus.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PairingConfig {
    #[serde(with = "host_hint")]
    host: Option<Ipv4Addr>,
    port: u16,
    token: String,
    remote_dir: String,
    fingerprint: String,
    #[serde(default = "legacy_protocol")]
    protocol_version: u8,
    #[serde(
        default,
        deserialize_with = "tls_field",
        skip_serializing_if = "Option::is_none"
    )]
    tls_ca_der: Option<String>,
    #[serde(
        default,
        deserialize_with = "tls_field",
        skip_serializing_if = "Option::is_none"
    )]
    tls_server_name: Option<String>,
    #[serde(default = "temporary")]
    lifecycle: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    started_at: Option<u64>,
    #[serde(flatten)]
    extra: BTreeMap<String, serde_json::Value>,
}
// Preserve existing IPv4 strings. A missing or null host is still invalid.
// The explicit marker is accepted only for permanent, pinned TLS pairings.
mod host_hint {
    use serde::{Deserialize, Deserializer, Serializer};
    use std::net::Ipv4Addr;

    pub fn serialize<S: Serializer>(host: &Option<Ipv4Addr>, s: S) -> Result<S::Ok, S::Error> {
        match host {
            Some(ip) => s.collect_str(ip),
            None => s.serialize_str("bluetooth"),
        }
    }
    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Option<Ipv4Addr>, D::Error> {
        let value = String::deserialize(d)?;
        if value == "bluetooth" {
            return Ok(None);
        }
        value.parse().map(Some).map_err(serde::de::Error::custom)
    }
}
fn tls_field<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> std::result::Result<Option<String>, D::Error> {
    String::deserialize(deserializer).map(Some)
}
fn legacy_protocol() -> u8 {
    1
}
fn temporary() -> String {
    "temporary".into()
}
impl PairingConfig {
    pub fn host(&self) -> Option<Ipv4Addr> {
        self.host
    }
    pub fn remote_dir(&self) -> &str {
        &self.remote_dir
    }
    pub fn fingerprint(&self) -> &str {
        &self.fingerprint
    }
    pub fn is_persistent(&self) -> bool {
        self.lifecycle == "persistent"
    }
    pub fn client(&self) -> Result<e1_desktop_core::Client> {
        self.client_for(std::time::Duration::from_millis(800))
    }
    fn client_for(&self, timeout: std::time::Duration) -> Result<e1_desktop_core::Client> {
        self.validate()?;
        let address = (self.host.unwrap_or(Ipv4Addr::UNSPECIFIED), self.port).into();
        match self.protocol_version {
            2 => e1_desktop_core::Client::new(address, &self.token, timeout)
                .map_err(|_| Error::Remote),
            3 => {
                let ca = self.tls_peer()?;
                e1_desktop_core::Client::new_secure(
                    address,
                    &self.token,
                    timeout,
                    &ca,
                    self.tls_server_name
                        .as_deref()
                        .ok_or(Error::InvalidRecord)?,
                )
                .map_err(|_| Error::InvalidRecord)
            }
            _ => Err(Error::Invalid(
                "Persistent health checks require protocol v2 or v3",
            )),
        }
    }
    fn tls_peer(&self) -> Result<Vec<u8>> {
        e1_pairing::validate_peer(
            &self.fingerprint,
            self.tls_ca_der.as_deref().ok_or(Error::InvalidRecord)?,
            self.tls_server_name
                .as_deref()
                .ok_or(Error::InvalidRecord)?,
        )
        .map_err(|_| Error::InvalidRecord)
    }

    fn validate(&self) -> Result<()> {
        let valid_host = match self.host {
            Some(host) => host.is_private(),
            None => self.protocol_version == 3 && self.is_persistent(),
        };
        if !valid_host
            || self.port != 47437
            || !hex(&self.token, 64)
            || !hex(&self.fingerprint, 64)
            || !valid_dir(&self.remote_dir)
            || ![1, 2, 3].contains(&self.protocol_version)
            || !["temporary", "persistent"].contains(&self.lifecycle.as_str())
        {
            return Err(Error::InvalidRecord);
        }
        if self.protocol_version == 3 {
            self.tls_peer()?;
        } else if self.tls_ca_der.is_some()
            || self.tls_server_name.is_some()
            || self.extra.contains_key("tlsCaDer")
            || self.extra.contains_key("tlsServerName")
        {
            return Err(Error::InvalidRecord);
        }
        Ok(())
    }
    fn same_pairing(&self, other: &Self) -> bool {
        self.token == other.token
            && self.remote_dir == other.remote_dir
            && self.fingerprint == other.fingerprint
            && self.protocol_version == other.protocol_version
            && self.tls_ca_der == other.tls_ca_der
            && self.tls_server_name == other.tls_server_name
    }
}

/// Implementations must publish new files without replacing existing paths.
#[async_trait]
pub trait Remote: Send + Sync {
    fn fingerprint(&self) -> String;
    /// Confirm factory /data/cfg and the optional hook parent resolve inside
    /// /userdata, including intermediate symlinks. This must perform no writes.
    async fn userdata_layout(&self) -> Result<bool>;
    async fn kind(&self, path: &str) -> Result<NodeKind>;
    async fn read(&self, path: &str) -> Result<Vec<u8>>;
    async fn sha256(&self, path: &str) -> Result<String> {
        Ok(digest(&self.read(path).await?))
    }
    async fn mkdir(&self, path: &str) -> Result<()>;
    async fn put_new(&self, path: &str, data: &[u8], mode: u32) -> Result<()>;
    async fn publish_hook(&self, source: &str) -> Result<()>;
    /// Replace only a regular hook with exactly the caller-proven hash. The
    /// default is fail-closed; implementations must not unlink the live hook.
    async fn swap_owned_hook(&self, _source: &str, _expected_hash: &str) -> Result<()> {
        Err(Error::Conflict("Owned hook replacement is not supported"))
    }
    /// Link a known-good component or swap in its verified sibling. Implementations
    /// restrict these operations to the agent executable and install manifest.
    async fn backup_component(&self, _dir: &str, _name: &str, _expected: &str) -> Result<()> {
        Err(Error::Conflict("Component backups unavailable"))
    }
    async fn swap_component(
        &self,
        _dir: &str,
        _name: &str,
        _restore: bool,
        _expected: &str,
        _incoming: &str,
    ) -> Result<()> {
        Err(Error::Conflict("Component updates unavailable"))
    }
    async fn remove(&self, path: &str) -> Result<()>;
    async fn rmdir(&self, path: &str) -> Result<()>;
    async fn current_host(&self) -> Result<Ipv4Addr>;
    /// Implementations must still authenticate both PING and LIST on the
    /// selected transport before committing any TLS transaction.
    fn can_check_direct(&self) -> bool {
        false
    }
    async fn tls_host(&self, previous: Option<Ipv4Addr>) -> Result<Option<Ipv4Addr>> {
        match self.current_host().await {
            Ok(host) if host.is_private() => Ok(Some(host)),
            Ok(_) => Err(Error::Invalid("E1 requires private Wi-Fi IPv4")),
            Err(Error::Remote) if self.can_check_direct() => Ok(previous),
            Err(err) => Err(err),
        }
    }
    async fn stop_owned(&self, directory: &str) -> Result<()>;
    async fn launch(&self, directory: &str) -> Result<()>;
    async fn healthy(&self, config: &PairingConfig) -> Result<bool>;
    async fn retire_temporary(&self, config: &PairingConfig) -> Result<()>;
}

#[derive(Clone)]
pub struct Paths {
    pub journal: PathBuf,
    pub config: PathBuf,
}
impl Paths {
    pub fn in_directory(directory: &Path) -> Self {
        Self {
            journal: directory.join("persistent-install.json"),
            config: directory.join("wifi-session.json"),
        }
    }
    fn validate(&self) -> Result<()> {
        if !self.journal.is_absolute()
            || !self.config.is_absolute()
            || self.journal == self.config
            || self.journal.with_extension("lock") == self.config.with_extension("json.lock")
        {
            return Err(Error::Invalid(
                "Distinct absolute journal and pairing paths are required",
            ));
        }
        Ok(())
    }
}
pub struct Payloads {
    agent: Vec<u8>,
    supervisor: Vec<u8>,
    hook: String,
}
impl Payloads {
    pub fn new(agent: Vec<u8>, supervisor: Vec<u8>, hook: String) -> Result<Self> {
        if agent.is_empty()
            || supervisor.is_empty()
            || !hook.contains("@SERVICE_DIR@")
            || hook.contains('\0')
        {
            return Err(Error::Invalid(
                "Agent, supervisor and supported hook template are required",
            ));
        }
        Ok(Self {
            agent,
            supervisor,
            hook,
        })
    }
}
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InstallationStatus {
    pub phase: String,
    pub host: Option<Ipv4Addr>,
    pub remote_dir: Option<String>,
    pub preserved_directory: bool,
}
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InstallPlan {
    pub directory_pattern: &'static str,
    pub hook: &'static str,
    pub managed_files: Vec<&'static str>,
    pub recovery: &'static str,
}
pub fn plan() -> InstallPlan {
    InstallPlan {
        directory_pattern: "/userdata/.e1-local-agent-<16hex>",
        hook: HOOK,
        managed_files: FILES
            .into_iter()
            .chain(["install.json"])
            .chain(RUNTIME)
            .collect(),
        recovery: "USB resume re-enables an owned installation; USB uninstall removes only verified owned files",
    }
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Journal {
    owner: String,
    phase: String,
    config: PairingConfig,
    #[serde(default)]
    previous_config: Option<PairingConfig>,
    #[serde(default)]
    created_directory: bool,
    #[serde(default)]
    created_parent: bool,
    #[serde(default)]
    retired_temporary: bool,
    hashes: BTreeMap<String, String>,
    hook_hash: String,
    manifest_hash: String,
    #[serde(flatten)]
    extra: BTreeMap<String, serde_json::Value>,
}
impl Journal {
    fn validate(&self) -> Result<()> {
        self.config.validate()?;
        if let Some(c) = &self.previous_config {
            c.validate()?;
        }
        if self.owner != OWNER
            || ![
                "planned",
                "hook-installed",
                "installed",
                "recovery-needed",
                "uninstalling",
            ]
            .contains(&self.phase.as_str())
            || self.config.protocol_version != 2
            || !self.config.is_persistent()
            || self.hashes.keys().map(String::as_str).collect::<Vec<_>>() != FILES
            || !self.hashes.values().all(|v| hex(v, 64))
            || !hex(&self.hook_hash, 64)
            || !hex(&self.manifest_hash, 64)
            || self.hashes.get("boot-hook.staged") != Some(&self.hook_hash)
        {
            return Err(Error::InvalidRecord);
        }
        Ok(())
    }
    fn status(&self) -> InstallationStatus {
        InstallationStatus {
            phase: self.phase.clone(),
            host: self.config.host,
            remote_dir: Some(self.config.remote_dir.clone()),
            preserved_directory: false,
        }
    }
}

pub struct Installer<'a, R: Remote> {
    remote: &'a R,
    paths: Paths,
    payloads: Option<Payloads>,
}
impl<'a, R: Remote> Installer<'a, R> {
    pub fn new(remote: &'a R, paths: Paths, payloads: Payloads) -> Result<Self> {
        paths.validate()?;
        Ok(Self {
            remote,
            paths,
            payloads: Some(payloads),
        })
    }
    /// Existing legacy installations can be inspected, resumed, disabled,
    /// migrated and removed using their verified journal and device files.
    pub fn maintenance(remote: &'a R, paths: Paths) -> Result<Self> {
        paths.validate()?;
        Ok(Self {
            remote,
            paths,
            payloads: None,
        })
    }
    fn journal(&self) -> Result<Option<Journal>> {
        let record: Option<Journal> = read_json(&self.paths.journal, 256 * 1024)?;
        if let Some(r) = &record {
            r.validate()?;
        }
        Ok(record)
    }
    fn save(&self, record: &Journal) -> Result<()> {
        record.validate()?;
        write_private(&self.paths.journal, record)
    }
    fn pairing(&self) -> Result<Option<PairingConfig>> {
        let _guard = lock(&self.paths.config.with_extension("json.lock"))?;
        let value: Option<PairingConfig> = read_json(&self.paths.config, 64 * 1024)?;
        if let Some(c) = &value {
            c.validate()?;
        }
        Ok(value)
    }
    fn commit_config(
        &self,
        config: &PairingConfig,
        expected: &Option<PairingConfig>,
    ) -> Result<()> {
        let _guard = lock(&self.paths.config.with_extension("json.lock"))?;
        let current: Option<PairingConfig> = read_json(&self.paths.config, 64 * 1024)?;
        if &current != expected {
            return Err(Error::Conflict(
                "Pairing changed during installation; newer pairing was preserved",
            ));
        }
        write_private(&self.paths.config, config)
    }
    fn identity(&self, expected: &str) -> Result<()> {
        if !hex(expected, 64) || self.remote.fingerprint() != expected {
            return Err(Error::Identity);
        }
        Ok(())
    }
    async fn preflight(&self, expected: &str, record: Option<&Journal>) -> Result<()> {
        self.identity(expected)?;
        if record.is_some_and(|r| r.config.fingerprint != expected) {
            return Err(Error::Identity);
        }
        if !self.remote.userdata_layout().await? {
            return Err(Error::Conflict(
                "Factory data paths do not resolve inside userdata; refusing installation changes",
            ));
        }
        if self.remote.kind(BOOT).await? != NodeKind::File
            || canonical(&self.remote.read(BOOT).await?)? != canonical(SUPPORTED_BOOT.as_bytes())?
        {
            return Err(Error::Conflict(
                "Factory startup entry is unsupported; no system file was modified",
            ));
        }
        if self.remote.kind(OEM_HOOK).await? != NodeKind::Absent {
            return Err(Error::Conflict("OEM startup hook is occupied"));
        }
        let hook = self.remote.kind(HOOK).await?;
        if hook != NodeKind::Absent
            && (hook != NodeKind::File
                || record.is_none()
                || self.remote.sha256(HOOK).await? != record.ok_or(Error::InvalidRecord)?.hook_hash)
        {
            return Err(Error::Conflict(
                "Userdata startup hook contains unknown content; refusing to replace it",
            ));
        }
        if ![NodeKind::Absent, NodeKind::Directory].contains(&self.remote.kind(HOOK_PARENT).await?)
        {
            return Err(Error::Conflict(
                "Userdata startup parent is not a plain directory",
            ));
        }
        Ok(())
    }
    async fn owned(&self, r: &Journal) -> Result<()> {
        let d = &r.config.remote_dir;
        if self.remote.kind(d).await? != NodeKind::Directory {
            return Err(Error::Conflict(
                "Registered installation directory is unavailable",
            ));
        }
        for (name, hash) in r.hashes.iter().chain(std::iter::once((
            &"install.json".to_owned(),
            &r.manifest_hash,
        ))) {
            let path = format!("{d}/{name}");
            if self.remote.kind(&path).await? != NodeKind::File
                || self.remote.sha256(&path).await? != *hash
            {
                return Err(Error::Conflict(
                    "Registered installation file changed; refusing to overwrite or remove",
                ));
            }
        }
        self.safe_runtime(d).await?;
        Ok(())
    }
    async fn safe_runtime(&self, directory: &str) -> Result<()> {
        for name in RUNTIME {
            if ![NodeKind::Absent, NodeKind::File]
                .contains(&self.remote.kind(&format!("{directory}/{name}")).await?)
            {
                return Err(Error::Conflict(
                    "Runtime file is not a regular file; installation was preserved",
                ));
            }
        }
        Ok(())
    }
    /// Only reads device/configuration; no remote files or journal are written.
    pub async fn inspect(&self, expected: &str) -> Result<InstallationStatus> {
        let _guard = lock(&self.paths.journal.with_extension("lock"))?;
        tls::reject_legacy(&self.paths)?;
        let record = self.journal()?;
        self.preflight(expected, record.as_ref()).await?;
        if let Some(r) = record {
            self.owned(&r).await?;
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
    /// Read-only recovery inspection. Partial cleanup may omit managed files,
    /// but every remaining file and runtime path must retain proven ownership.
    pub async fn inspect_recovery(&self, expected: &str) -> Result<InstallationStatus> {
        let _guard = lock(&self.paths.journal.with_extension("lock"))?;
        tls::reject_legacy(&self.paths)?;
        let r = self
            .journal()?
            .ok_or(Error::Conflict("No registered recovery record"))?;
        self.preflight(expected, Some(&r)).await?;
        if ["installed", "recovery-needed"].contains(&r.phase.as_str()) {
            self.owned(&r).await?;
            return Ok(r.status());
        }
        if ![NodeKind::Absent, NodeKind::Directory]
            .contains(&self.remote.kind(&r.config.remote_dir).await?)
        {
            return Err(Error::Conflict(
                "Partial installation directory has unknown type",
            ));
        }
        for (name, hash) in r.hashes.iter().chain(std::iter::once((
            &"install.json".to_owned(),
            &r.manifest_hash,
        ))) {
            let path = format!("{}/{name}", r.config.remote_dir);
            match self.remote.kind(&path).await? {
                NodeKind::Absent => {}
                NodeKind::File if self.remote.sha256(&path).await? == *hash => {}
                _ => {
                    return Err(Error::Conflict(
                        "Partial installation file changed; cleanup requires inspection",
                    ));
                }
            }
        }
        self.safe_runtime(&r.config.remote_dir).await?;
        Ok(r.status())
    }
    pub async fn install(&self, expected: &str) -> Result<InstallationStatus> {
        let payloads = self
            .payloads
            .as_ref()
            .ok_or(Error::Invalid("Legacy installation disabled"))?;
        let _guard = lock(&self.paths.journal.with_extension("lock"))?;
        tls::reject_legacy(&self.paths)?;
        let existing = self.journal()?;
        self.preflight(expected, existing.as_ref()).await?;
        if let Some(record) = existing {
            if !["installed", "recovery-needed"].contains(&record.phase.as_str()) {
                return Err(Error::Conflict(
                    "Incomplete staging exists; inspect and uninstall before a new installation",
                ));
            }
            return self.resume_locked(expected, record).await;
        }
        let previous = self.pairing()?;
        if previous
            .as_ref()
            .is_some_and(|c| c.fingerprint != expected || c.is_persistent())
        {
            return Err(Error::Conflict(
                "Pairing belongs to another or unregistered persistent installation",
            ));
        }
        let directory = format!("/userdata/.e1-local-agent-{}", random_hex(8)?);
        if self.remote.kind(&directory).await? != NodeKind::Absent {
            return Err(Error::Conflict("New service directory already exists"));
        }
        let token = random_hex(32)?;
        let host = self.remote.current_host().await?;
        if !host.is_private() {
            return Err(Error::Invalid(
                "E1 needs a private Wi-Fi IPv4 before installation",
            ));
        }
        let config = PairingConfig {
            host: Some(host),
            port: 47437,
            token: token.clone(),
            remote_dir: directory.clone(),
            fingerprint: expected.into(),
            protocol_version: 2,
            tls_ca_der: None,
            tls_server_name: None,
            lifecycle: "persistent".into(),
            started_at: Some(
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map_err(|_| Error::Invalid("System clock is invalid"))?
                    .as_secs(),
            ),
            extra: BTreeMap::new(),
        };
        let hook = payloads
            .hook
            .replace("@SERVICE_DIR@", &directory)
            .into_bytes();
        let files = BTreeMap::from([
            ("e1-wifi-agent".to_owned(), payloads.agent.clone()),
            ("supervisor.sh".to_owned(), payloads.supervisor.clone()),
            ("token".to_owned(), format!("{token}\n").into_bytes()),
            ("boot-hook.staged".to_owned(), hook.clone()),
        ]);
        let hashes: BTreeMap<_, _> = files.iter().map(|(n, v)| (n.clone(), digest(v))).collect();
        let mut manifest=serde_json::to_vec(&serde_json::json!({"owner":OWNER,"fingerprint":expected,"remoteDir":directory,"hashes":hashes,"hookHash":digest(&hook)})).map_err(|_|Error::InvalidRecord)?;
        manifest.push(b'\n');
        let mut r = Journal {
            owner: OWNER.into(),
            phase: "planned".into(),
            config,
            previous_config: previous.clone(),
            created_directory: false,
            created_parent: false,
            retired_temporary: false,
            hashes,
            hook_hash: digest(&hook),
            manifest_hash: digest(&manifest),
            extra: BTreeMap::new(),
        };
        self.save(&r)?;
        let result = async {
            self.remote.mkdir(&directory).await?;
            r.created_directory = true;
            self.save(&r)?;
            for (name, bytes) in files {
                self.remote
                    .put_new(
                        &format!("{directory}/{name}"),
                        &bytes,
                        if name == "e1-wifi-agent" || name == "supervisor.sh" {
                            0o700
                        } else {
                            0o600
                        },
                    )
                    .await?;
            }
            self.remote
                .put_new(&format!("{directory}/install.json"), &manifest, 0o600)
                .await?;
            self.owned(&r).await?;
            self.preflight(expected, None).await?;
            if self.remote.kind(HOOK_PARENT).await? == NodeKind::Absent {
                self.remote.mkdir(HOOK_PARENT).await?;
                r.created_parent = true;
                self.save(&r)?;
            }
            self.remote
                .publish_hook(&format!("{directory}/boot-hook.staged"))
                .await?;
            r.phase = "hook-installed".into();
            self.save(&r)?;
            if let Some(old) = &previous {
                r.retired_temporary = true;
                self.save(&r)?;
                self.remote.retire_temporary(old).await?;
            }
            self.remote
                .put_new(&format!("{directory}/enabled"), b"", 0o600)
                .await?;
            self.remote.launch(&directory).await?;
            if !self.remote.healthy(&r.config).await? {
                return Err(Error::Remote);
            }
            r.phase = "installed".into();
            self.save(&r)?;
            self.commit_config(&r.config, &previous)?;
            Ok(r.status())
        }
        .await;
        match result {
            Ok(status) => Ok(status),
            Err(original) => {
                if r.phase != "planned" || r.retired_temporary {
                    return self
                        .keep_recovery(&mut r)
                        .await
                        .and(Err(Error::RecoveryNeeded));
                }
                if self.rollback(&r).await.is_err() || remove_local(&self.paths.journal).is_err() {
                    return Err(Error::RollbackIncomplete);
                }
                Err(original)
            }
        }
    }
    async fn keep_recovery(&self, r: &mut Journal) -> Result<()> {
        r.phase = "recovery-needed".into();
        let saved = self.save(r);
        let stopped = self.remote.stop_owned(&r.config.remote_dir).await;
        if saved.is_err() || stopped.is_err() {
            Err(Error::RollbackIncomplete)
        } else {
            Ok(())
        }
    }
    pub async fn resume(&self, expected: &str) -> Result<InstallationStatus> {
        let _guard = lock(&self.paths.journal.with_extension("lock"))?;
        tls::reject_legacy(&self.paths)?;
        self.resume_locked(
            expected,
            self.journal()?
                .ok_or(Error::Conflict("No registered persistent installation"))?,
        )
        .await
    }
    async fn resume_locked(&self, expected: &str, mut r: Journal) -> Result<InstallationStatus> {
        if !["installed", "recovery-needed"].contains(&r.phase.as_str()) {
            return Err(Error::Conflict(
                "Installation staging is incomplete; inspect or uninstall it",
            ));
        }
        self.preflight(expected, Some(&r)).await?;
        self.owned(&r).await?;
        if self.remote.kind(HOOK).await? != NodeKind::File {
            return Err(Error::Conflict("Registered startup hook is missing"));
        }
        let current = self.pairing()?;
        if current.as_ref().is_some_and(|c| {
            !c.same_pairing(&r.config)
                && !r
                    .previous_config
                    .as_ref()
                    .is_some_and(|p| c.same_pairing(p))
        }) {
            return Err(Error::Conflict(
                "A newer pairing exists; refusing to replace it",
            ));
        }
        let host = self.remote.current_host().await?;
        if !host.is_private() {
            return Err(Error::Invalid(
                "E1 needs a private Wi-Fi IPv4 before resume",
            ));
        }
        r.config.host = Some(host);
        self.save(&r)?;
        let directory = r.config.remote_dir.clone();
        let result = async {
            match self.remote.kind(&format!("{directory}/enabled")).await? {
                NodeKind::Absent => {
                    self.remote
                        .put_new(&format!("{directory}/enabled"), b"", 0o600)
                        .await?
                }
                NodeKind::File => {}
                _ => return Err(Error::Conflict("Enabled marker is not a regular file")),
            }
            self.remote.launch(&directory).await?;
            if !self.remote.healthy(&r.config).await? {
                return Err(Error::Remote);
            }
            self.commit_config(&r.config, &current)?;
            r.phase = "installed".into();
            self.save(&r)?;
            Ok(r.status())
        }
        .await;
        match result {
            Ok(s) => Ok(s),
            Err(_) => {
                self.keep_recovery(&mut r).await?;
                Err(Error::RecoveryNeeded)
            }
        }
    }
    pub async fn disable(&self, expected: &str) -> Result<InstallationStatus> {
        let _guard = lock(&self.paths.journal.with_extension("lock"))?;
        tls::reject_legacy(&self.paths)?;
        let r = self
            .journal()?
            .ok_or(Error::Conflict("No registered installation"))?;
        self.identity(expected)?;
        if r.config.fingerprint != expected {
            return Err(Error::Identity);
        }
        self.owned(&r).await?;
        self.remote.stop_owned(&r.config.remote_dir).await?;
        let mut status = r.status();
        status.phase = "disabled".into();
        Ok(status)
    }
    async fn rollback(&self, r: &Journal) -> Result<bool> {
        if !r.created_directory {
            return Ok(false);
        }
        let d = &r.config.remote_dir;
        let kind = self.remote.kind(d).await?;
        if ![NodeKind::Directory, NodeKind::Absent].contains(&kind) {
            return Err(Error::Conflict(
                "Installation directory changed; recovery retained",
            ));
        }
        self.safe_runtime(d).await?;
        if kind == NodeKind::Directory {
            self.remote.stop_owned(d).await?;
        }
        let hook = self.remote.kind(HOOK).await?;
        if hook != NodeKind::Absent {
            if hook != NodeKind::File || self.remote.sha256(HOOK).await? != r.hook_hash {
                return Err(Error::Conflict("Startup hook changed; recovery retained"));
            }
            self.remote.remove(HOOK).await?;
        }
        for (name, hash) in r.hashes.iter().chain(std::iter::once((
            &"install.json".to_owned(),
            &r.manifest_hash,
        ))) {
            let path = format!("{d}/{name}");
            let kind = self.remote.kind(&path).await?;
            if kind == NodeKind::Absent {
                continue;
            }
            if kind != NodeKind::File || self.remote.sha256(&path).await? != *hash {
                return Err(Error::Conflict(
                    "Installation file changed; recovery retained",
                ));
            }
            self.remote.remove(&path).await?;
        }
        for name in RUNTIME {
            let p = format!("{d}/{name}");
            match self.remote.kind(&p).await? {
                NodeKind::Absent => {}
                NodeKind::File => self.remote.remove(&p).await?,
                _ => {
                    return Err(Error::Conflict(
                        "Runtime file type changed; directory retained",
                    ));
                }
            }
        }
        // All managed content was confirmed removed. Never recurse into foreign
        // files; a nonempty or otherwise unremovable container is preserved.
        let retained = kind == NodeKind::Directory && self.remote.rmdir(d).await.is_err();
        if r.created_parent {
            let _ = self.remote.rmdir(HOOK_PARENT).await;
        }
        Ok(retained)
    }
    pub async fn uninstall(&self, expected: &str) -> Result<InstallationStatus> {
        let _guard = lock(&self.paths.journal.with_extension("lock"))?;
        tls::reject_legacy(&self.paths)?;
        let mut r = self
            .journal()?
            .ok_or(Error::Conflict("No installation recovery record"))?;
        self.pairing()?;
        self.preflight(expected, Some(&r)).await?;
        if ["installed", "recovery-needed"].contains(&r.phase.as_str()) {
            self.owned(&r).await?;
        }
        r.phase = "uninstalling".into();
        self.save(&r)?;
        let retained = self.rollback(&r).await?;
        let _config_guard = lock(&self.paths.config.with_extension("json.lock"))?;
        let current: Option<PairingConfig> = read_json(&self.paths.config, 64 * 1024)?;
        if current.as_ref().is_some_and(|c| {
            c.same_pairing(&r.config)
                || (r.retired_temporary
                    && r.previous_config
                        .as_ref()
                        .is_some_and(|p| c.same_pairing(p)))
        }) {
            remove_local(&self.paths.config)?;
        }
        remove_local(&self.paths.journal)?;
        Ok(InstallationStatus {
            phase: "uninstalled".into(),
            host: None,
            remote_dir: Some(r.config.remote_dir),
            preserved_directory: retained,
        })
    }
}

pub(crate) fn digest(data: &[u8]) -> String {
    format!("{:x}", Sha256::digest(data))
}
pub(crate) fn hex(value: &str, len: usize) -> bool {
    value.len() == len
        && value
            .bytes()
            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
}
pub(crate) fn valid_dir(value: &str) -> bool {
    value
        .strip_prefix("/userdata/.e1-local-agent-")
        .is_some_and(|s| hex(s, 16))
}
pub(crate) fn random_hex(bytes: usize) -> Result<String> {
    let mut b = vec![0; bytes];
    getrandom::fill(&mut b).map_err(|_| Error::Random)?;
    Ok(b.iter().map(|v| format!("{v:02x}")).collect())
}
fn canonical(data: &[u8]) -> Result<String> {
    Ok(std::str::from_utf8(data)
        .map_err(|_| Error::InvalidRecord)?
        .lines()
        .filter(|l| !l.trim().is_empty() && !l.trim_start().starts_with('#'))
        .map(|l| l.split_whitespace().collect::<Vec<_>>().join(" "))
        .collect::<Vec<_>>()
        .join("\n"))
}
fn plain_local(path: &Path) -> Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(m) if m.is_file() && !m.file_type().is_symlink() => Ok(true),
        Ok(_) => Err(Error::InvalidRecord),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e.into()),
    }
}
fn read_json<T: serde::de::DeserializeOwned>(path: &Path, limit: u64) -> Result<Option<T>> {
    if !plain_local(path)? {
        return Ok(None);
    }
    let mut bytes = vec![];
    File::open(path)?.take(limit + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > limit {
        return Err(Error::InvalidRecord);
    }
    serde_json::from_slice(&bytes)
        .map(Some)
        .map_err(|_| Error::InvalidRecord)
}
fn write_private<T: Serialize>(path: &Path, value: &T) -> Result<()> {
    plain_local(path)?;
    let parent = path.parent().ok_or(Error::InvalidRecord)?;
    fs::create_dir_all(parent)?;
    let mut temp = tempfile::NamedTempFile::new_in(parent)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        temp.as_file()
            .set_permissions(fs::Permissions::from_mode(0o600))?;
    }
    serde_json::to_writer(temp.as_file_mut(), value).map_err(|_| Error::InvalidRecord)?;
    temp.as_file_mut().flush()?;
    temp.as_file().sync_all()?;
    temp.persist(path).map_err(|e| Error::Io(e.error))?;
    #[cfg(unix)]
    File::open(parent)?.sync_all()?;
    Ok(())
}
fn remove_local(path: &Path) -> Result<()> {
    if plain_local(path)? {
        fs::remove_file(path)?;
    }
    Ok(())
}
struct Lock(File);
impl Drop for Lock {
    fn drop(&mut self) {
        let _ = FileExt::unlock(&self.0);
    }
}
fn lock(path: &Path) -> Result<Lock> {
    plain_local(path)?;
    fs::create_dir_all(path.parent().ok_or(Error::InvalidRecord)?)?;
    let mut options = OpenOptions::new();
    options.read(true).write(true).create(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600).custom_flags(libc::O_NOFOLLOW);
    }
    let f = options.open(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        f.set_permissions(fs::Permissions::from_mode(0o600))?;
    }
    f.try_lock_exclusive().map_err(|e| {
        if e.kind() == io::ErrorKind::WouldBlock
            || e.raw_os_error() == fs2::lock_contended_error().raw_os_error()
        {
            Error::Busy
        } else {
            e.into()
        }
    })?;
    Ok(Lock(f))
}
