use super::*;

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Migration {
    journal_hash: String,
    config_hash: String,
    hook_hash: String,
    enabled: bool,
    pub(super) step: String,
    pub(super) pending_config_hash: Option<String>,
    pub(super) committed_config_hash: Option<String>,
}
impl Migration {
    pub(super) fn validate(&self) -> Result<()> {
        if ![&self.journal_hash, &self.config_hash, &self.hook_hash]
            .iter()
            .all(|h| hex(h, 64))
            || ![
                "prepared",
                "stop-intent",
                "swap-intent",
                "committed",
                "rollback-intent",
                "old-restored",
            ]
            .contains(&self.step.as_str())
            || self
                .pending_config_hash
                .as_ref()
                .is_some_and(|h| !hex(h, 64))
            || self
                .committed_config_hash
                .as_ref()
                .is_some_and(|h| !hex(h, 64))
        {
            return Err(Error::InvalidRecord);
        }
        Ok(())
    }
}
struct Snapshot {
    journal: Journal,
    config: Vec<u8>,
}

impl<R: Remote> TlsInstaller<'_, R> {
    fn backup_dir(&self, r: &TlsRecord) -> Result<PathBuf> {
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
            .join(format!(".e1-tls-rollback-{suffix}")))
    }
    pub(super) fn config_raw_hash(&self) -> Result<String> {
        Ok(digest(&read_raw(&self.paths.config, 64 * 1024)?))
    }
    fn snapshot(&self, r: &TlsRecord, partial: bool) -> Result<Snapshot> {
        let m = r.migration.as_ref().ok_or(Error::InvalidRecord)?;
        m.validate()?;
        let backup = self.backup_dir(r)?;
        if stage_exists(&backup)? {
            private_stage(&backup, false)?;
        } else if !partial {
            return Err(Error::InvalidRecord);
        }
        let mut journal = None;
        let mut config = None;
        for (name, hash, live) in [
            (
                "legacy-journal.json",
                &m.journal_hash,
                Some(&self.paths.journal),
            ),
            (
                "legacy-config.json",
                &m.config_hash,
                Some(&self.paths.config),
            ),
            ("legacy-hook.sh", &m.hook_hash, None),
        ] {
            let path = backup.join(name);
            let bytes = if plain_local(&path)? {
                Some(read_raw(&path, 256 * 1024)?)
            } else if partial {
                live.map(|p| read_raw(p, 256 * 1024)).transpose()?
            } else {
                return Err(Error::InvalidRecord);
            };
            if let Some(bytes) = bytes {
                if digest(&bytes) != *hash {
                    return Err(Error::Conflict("Legacy recovery snapshot changed"));
                }
                if name == "legacy-journal.json" {
                    journal = Some(
                        serde_json::from_slice::<Journal>(&bytes)
                            .map_err(|_| Error::InvalidRecord)?,
                    );
                }
                if name == "legacy-config.json" {
                    config = Some(bytes);
                }
            }
        }
        if digest(&read_raw(&self.paths.journal, 256 * 1024)?) != m.journal_hash {
            return Err(Error::Conflict("Legacy installation journal changed"));
        }
        let journal = journal.ok_or(Error::InvalidRecord)?;
        journal.validate()?;
        let config = config.ok_or(Error::InvalidRecord)?;
        let parsed: PairingConfig =
            serde_json::from_slice(&config).map_err(|_| Error::InvalidRecord)?;
        parsed.validate()?;
        if journal.phase != "installed"
            || journal.config.protocol_version != 2
            || !parsed.same_pairing(&journal.config)
            || journal.config.fingerprint != r.config.fingerprint
            || journal.hook_hash != m.hook_hash
            || journal.config.remote_dir == r.config.remote_dir
        {
            return Err(Error::InvalidRecord);
        }
        Ok(Snapshot { journal, config })
    }
    fn snapshot_for_inspection(&self, r: &TlsRecord) -> Result<(Snapshot, bool)> {
        match self.snapshot(r, false) {
            Ok(snapshot) => Ok((snapshot, false)),
            Err(error) => {
                let m = r.migration.as_ref().ok_or(Error::InvalidRecord)?;
                let prepared = m.step == "prepared"
                    && ["planned", "staged", "recovery-needed"].contains(&r.phase.as_str());
                let restored = r.phase == "rolling-back" && m.step == "old-restored";
                if !prepared && !restored {
                    return Err(error);
                }
                let snapshot = self.snapshot(r, true)?;
                // A missing private backup is recoverable only while the live
                // original host records still prove exactly the old identity.
                if self.config_raw_hash()? != m.config_hash {
                    return Err(Error::Conflict(
                        "Live legacy pairing changed during recovery",
                    ));
                }
                self.validate_host_cleanup(r)?;
                Ok((snapshot, true))
            }
        }
    }
    pub(super) fn migration_recovery_only(&self, r: &TlsRecord) -> Result<bool> {
        Ok(self.snapshot_for_inspection(r)?.1)
    }
    /// Host-only validated summary. Errors are not permission to fall back to
    /// legacy; only None means no TLS transaction has been recorded.
    pub fn recorded_status(&self) -> Result<Option<TlsRecordedStatus>> {
        let _guard = lock(&self.paths.journal.with_extension("lock"))?;
        let Some(r) = self.read_record()? else {
            return Ok(None);
        };
        let (rollback_legacy_available, recovery_only) = if r.migration.is_some() {
            let (_, recovery_only) = self.snapshot_for_inspection(&r)?;
            (true, recovery_only)
        } else {
            (false, false)
        };
        Ok(Some(TlsRecordedStatus {
            update_available: r.phase == "installed"
                && r.update.is_none()
                && digest(&self.payloads.agent) != r.hashes["e1-wifi-agent"],
            origin: r.origin,
            installation: r.status(),
            rollback_legacy_available,
            recovery_only,
        }))
    }
    async fn legacy_owned(&self, j: &Journal) -> Result<()> {
        if self.remote.kind(&j.config.remote_dir).await? != NodeKind::Directory {
            return Err(Error::Conflict(
                "Legacy installation directory is unavailable",
            ));
        }
        for (name, hash) in j.hashes.iter().chain(std::iter::once((
            &"install.json".to_owned(),
            &j.manifest_hash,
        ))) {
            let path = format!("{}/{name}", j.config.remote_dir);
            if self.remote.kind(&path).await? != NodeKind::File
                || self.remote.sha256(&path).await? != *hash
            {
                return Err(Error::Conflict("Legacy owned file changed"));
            }
        }
        for name in RUNTIME {
            if ![NodeKind::File, NodeKind::Absent].contains(
                &self
                    .remote
                    .kind(&format!("{}/{name}", j.config.remote_dir))
                    .await?,
            ) {
                return Err(Error::Conflict("Legacy runtime path has unknown type"));
            }
        }
        Ok(())
    }
    pub(super) async fn migration_preflight(&self, expected: &str, r: &TlsRecord) -> Result<()> {
        if !hex(expected, 64)
            || self.remote.fingerprint() != expected
            || r.config.fingerprint != expected
        {
            return Err(Error::Identity);
        }
        let (snap, recovery_only) = self.snapshot_for_inspection(r)?;
        self.legacy_owned(&snap.journal).await?;
        if !self.remote.userdata_layout().await?
            || self.remote.kind(BOOT).await? != NodeKind::File
            || canonical(&self.remote.read(BOOT).await?)? != canonical(SUPPORTED_BOOT.as_bytes())?
            || self.remote.kind(OEM_HOOK).await? != NodeKind::Absent
            || self.remote.kind(HOOK_PARENT).await? != NodeKind::Directory
        {
            return Err(Error::Conflict("Unsupported migration startup layout"));
        }
        let m = r.migration.as_ref().ok_or(Error::InvalidRecord)?;
        if self.remote.kind(HOOK).await? != NodeKind::File {
            return Err(Error::Conflict(
                "Migration hook is missing or has unknown type",
            ));
        }
        let hash = self.remote.sha256(HOOK).await?;
        if hash != m.hook_hash && (recovery_only || hash != r.hashes["boot-hook.staged"]) {
            return Err(Error::Conflict(
                "Migration hook contains third-party content",
            ));
        }
        let actual = self.config_raw_hash()?;
        if actual != m.config_hash
            && m.pending_config_hash.as_ref() != Some(&actual)
            && m.committed_config_hash.as_ref() != Some(&actual)
        {
            return Err(Error::Conflict("Pairing changed outside this migration"));
        }
        Ok(())
    }
    pub async fn upgrade_from_legacy(&self, expected: &str) -> Result<InstallationStatus> {
        let _guard = lock(&self.paths.journal.with_extension("lock"))?;
        if let Some(r) = self.record()? {
            if r.origin != TlsOrigin::LegacyMigration {
                return Err(Error::Conflict(
                    "Existing fresh TLS transaction is not a legacy migration",
                ));
            }
            return self.resume_migration_locked(expected, r).await;
        }
        if !hex(expected, 64) || self.remote.fingerprint() != expected {
            return Err(Error::Identity);
        }
        let raw_journal = read_raw(&self.paths.journal, 256 * 1024)?;
        let j: Journal = serde_json::from_slice(&raw_journal).map_err(|_| Error::InvalidRecord)?;
        j.validate()?;
        if j.phase != "installed" || j.config.fingerprint != expected {
            return Err(Error::Conflict(
                "Only an installed owned v2 service can migrate",
            ));
        }
        let _config_guard = lock(&self.paths.config.with_extension("json.lock"))?;
        let raw_config = read_raw(&self.paths.config, 64 * 1024)?;
        let c: PairingConfig =
            serde_json::from_slice(&raw_config).map_err(|_| Error::InvalidRecord)?;
        c.validate()?;
        if !c.same_pairing(&j.config) {
            return Err(Error::Conflict("Legacy pairing does not match its journal"));
        }
        self.legacy_owned(&j).await?;
        if !self.remote.userdata_layout().await?
            || self.remote.kind(BOOT).await? != NodeKind::File
            || canonical(&self.remote.read(BOOT).await?)? != canonical(SUPPORTED_BOOT.as_bytes())?
            || self.remote.kind(OEM_HOOK).await? != NodeKind::Absent
            || self.remote.kind(HOOK).await? != NodeKind::File
            || self.remote.sha256(HOOK).await? != j.hook_hash
        {
            return Err(Error::Conflict("Legacy startup entry is not owned"));
        }
        let raw_hook = self.remote.read(HOOK).await?;
        let enabled = match self
            .remote
            .kind(&format!("{}/enabled", j.config.remote_dir))
            .await?
        {
            NodeKind::File => true,
            NodeKind::Absent => false,
            _ => return Err(Error::InvalidRecord),
        };
        let host = self.remote.tls_host(j.config.host).await?;
        let directory = format!("/userdata/.e1-local-agent-{}", random_hex(8)?);
        if self.remote.kind(&directory).await? != NodeKind::Absent {
            return Err(Error::Conflict("New TLS directory is occupied"));
        }
        let material = e1_pairing::issue(expected, SystemTime::now())
            .map_err(|_| Error::Invalid("Cannot issue TLS identity"))?;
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
            origin: TlsOrigin::LegacyMigration,
            migration: Some(Migration {
                journal_hash: digest(&raw_journal),
                config_hash: digest(&raw_config),
                hook_hash: digest(&raw_hook),
                enabled,
                step: "prepared".into(),
                pending_config_hash: None,
                committed_config_hash: None,
            }),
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
        self.save(&r)?;
        let result = (|| -> Result<()> {
            let backup = self.backup_dir(&r)?;
            private_stage(&backup, true)?;
            for (name, bytes) in [
                ("legacy-journal.json", raw_journal),
                ("legacy-config.json", raw_config),
                ("legacy-hook.sh", raw_hook),
            ] {
                write_stage_new(&backup.join(name), &bytes)?;
            }
            let stage = self.stage_dir(&r)?;
            private_stage(&stage, true)?;
            for name in ["server-cert.der", "server-key.der"] {
                write_stage_new(&stage.join(name), &files[name])?;
            }
            Ok(())
        })();
        drop(_config_guard);
        if result.is_err() {
            r.phase = "recovery-needed".into();
            self.save(&r)?;
            return Err(Error::RecoveryNeeded);
        }
        self.resume_migration_locked(expected, r).await
    }
    pub(super) async fn resume_migration_locked(
        &self,
        expected: &str,
        mut r: TlsRecord,
    ) -> Result<InstallationStatus> {
        if r.phase == "rolling-back" {
            return Err(Error::Conflict("Continue explicit rollback_upgrade"));
        }
        if self.migration_recovery_only(&r)? {
            return Err(Error::Conflict(
                "Incomplete recovery backups permit only explicit rollback_upgrade",
            ));
        }
        self.migration_preflight(expected, &r).await?;
        self.validate_remote(&r, r.staged_complete).await?;
        let host = self.remote.tls_host(r.config.host).await?;
        r.config.host = host;
        self.save(&r)?;
        let result = async {
            self.stage_remote(&mut r).await?;
            let snap = self.snapshot(&r, false)?;
            // Durable intent precedes any stop. No automatic plaintext fallback.
            r.migration.as_mut().ok_or(Error::InvalidRecord)?.step = "stop-intent".into();
            self.save(&r)?;
            self.remote
                .stop_owned(&snap.journal.config.remote_dir)
                .await?;
            r.migration.as_mut().ok_or(Error::InvalidRecord)?.step = "swap-intent".into();
            self.save(&r)?;
            self.migration_preflight(expected, &r).await?;
            let old_hash = &r.migration.as_ref().ok_or(Error::InvalidRecord)?.hook_hash;
            if self.remote.sha256(HOOK).await? == *old_hash {
                self.remote
                    .swap_owned_hook(
                        &format!("{}/boot-hook.staged", r.config.remote_dir),
                        old_hash,
                    )
                    .await?;
            }
            self.migration_preflight(expected, &r).await?;
            let current = self.current()?;
            self.activate(&mut r, &current).await
        }
        .await;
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
    pub async fn rollback_upgrade(&self, expected: &str) -> Result<InstallationStatus> {
        let _guard = lock(&self.paths.journal.with_extension("lock"))?;
        let mut r = self
            .record()?
            .ok_or(Error::Conflict("No TLS migration recovery record"))?;
        if r.origin != TlsOrigin::LegacyMigration {
            return Err(Error::Conflict(
                "Fresh TLS uses rollback, not rollback_upgrade",
            ));
        }
        let prepared = r.migration.as_ref().is_some_and(|m| m.step == "prepared");
        let restored = r
            .migration
            .as_ref()
            .is_some_and(|m| m.step == "old-restored");
        let snap = self.snapshot(&r, prepared || restored)?;
        if !hex(expected, 64)
            || self.remote.fingerprint() != expected
            || r.config.fingerprint != expected
        {
            return Err(Error::Identity);
        }
        if !self.remote.userdata_layout().await?
            || self.remote.kind(BOOT).await? != NodeKind::File
            || canonical(&self.remote.read(BOOT).await?)? != canonical(SUPPORTED_BOOT.as_bytes())?
            || self.remote.kind(OEM_HOOK).await? != NodeKind::Absent
            || self.remote.kind(HOOK_PARENT).await? != NodeKind::Directory
        {
            return Err(Error::Conflict("Unsupported migration recovery layout"));
        }
        if prepared {
            self.legacy_owned(&snap.journal).await?;
            if self.remote.kind(HOOK).await? != NodeKind::File
                || self.remote.sha256(HOOK).await? != snap.journal.hook_hash
                || self.config_raw_hash()?
                    != r.migration
                        .as_ref()
                        .ok_or(Error::InvalidRecord)?
                        .config_hash
            {
                return Err(Error::Conflict("Prepared legacy state changed"));
            }
        } else {
            self.migration_preflight(expected, &r).await?;
        }
        self.validate_remote(&r, false).await?;
        self.validate_host_cleanup(&r)?;
        r.phase = "rolling-back".into();
        r.migration.as_mut().ok_or(Error::InvalidRecord)?.step = if prepared || restored {
            "old-restored"
        } else {
            "rollback-intent"
        }
        .into();
        self.save(&r)?;
        let d = r.config.remote_dir.clone();
        if r.created_directory && self.remote.kind(&d).await? == NodeKind::Directory {
            self.remote.stop_owned(&d).await?;
        }
        let old = &snap.journal.config.remote_dir;
        if self.remote.sha256(HOOK).await? != snap.journal.hook_hash {
            self.remote
                .swap_owned_hook(
                    &format!("{old}/boot-hook.staged"),
                    &r.hashes["boot-hook.staged"],
                )
                .await?;
        }
        // Hold the same pairing lock through exact-byte CAS restoration.
        {
            let _guard = lock(&self.paths.config.with_extension("json.lock"))?;
            let actual = self.config_raw_hash()?;
            let m = r.migration.as_ref().ok_or(Error::InvalidRecord)?;
            if actual != m.config_hash
                && m.pending_config_hash.as_ref() != Some(&actual)
                && m.committed_config_hash.as_ref() != Some(&actual)
            {
                return Err(Error::Conflict("Newer pairing preserved during rollback"));
            }
            write_raw_private(&self.paths.config, &snap.config)?;
        }
        if r.migration.as_ref().ok_or(Error::InvalidRecord)?.enabled {
            if self.remote.kind(&format!("{old}/enabled")).await? == NodeKind::Absent {
                self.remote
                    .put_new(&format!("{old}/enabled"), b"", 0o600)
                    .await?;
            }
            self.remote.launch(old).await?;
            let mut config = snap.journal.config.clone();
            config.host = Some(self.remote.current_host().await?);
            if !self.remote.healthy(&config).await? {
                return Err(Error::RecoveryNeeded);
            }
        } else {
            self.remote.stop_owned(old).await?;
        }
        r.migration.as_mut().ok_or(Error::InvalidRecord)?.step = "old-restored".into();
        self.save(&r)?;
        let retained = self.cleanup_migration_remote(&r).await?;
        self.clean_stage(&r)?;
        self.clean_backup(&r)?;
        remove_local(&journal_path(&self.paths))?;
        let mut status = r.status();
        status.phase = "legacy-restored".into();
        status.host = snap.journal.config.host;
        status.remote_dir = Some(old.clone());
        status.preserved_directory = retained;
        Ok(status)
    }
    fn validate_host_cleanup(&self, r: &TlsRecord) -> Result<()> {
        for (d, names) in [
            (
                self.stage_dir(r)?,
                vec!["server-cert.der", "server-key.der"],
            ),
            (
                self.backup_dir(r)?,
                vec![
                    "legacy-journal.json",
                    "legacy-config.json",
                    "legacy-hook.sh",
                ],
            ),
        ] {
            if !stage_exists(&d)? {
                continue;
            }
            private_stage(&d, false)?;
            for e in fs::read_dir(&d)? {
                let e = e?;
                let n = e.file_name();
                let n = n.to_str().ok_or(Error::InvalidRecord)?;
                if !names.contains(&n) || !plain_local(&e.path())? {
                    return Err(Error::InvalidRecord);
                }
                let expected = match n {
                    "legacy-journal.json" => {
                        &r.migration
                            .as_ref()
                            .ok_or(Error::InvalidRecord)?
                            .journal_hash
                    }
                    "legacy-config.json" => {
                        &r.migration
                            .as_ref()
                            .ok_or(Error::InvalidRecord)?
                            .config_hash
                    }
                    "legacy-hook.sh" => {
                        &r.migration.as_ref().ok_or(Error::InvalidRecord)?.hook_hash
                    }
                    _ => &r.hashes[n],
                };
                if digest(&read_raw(&e.path(), 256 * 1024)?) != *expected {
                    return Err(Error::InvalidRecord);
                }
            }
        }
        Ok(())
    }
    fn clean_backup(&self, r: &TlsRecord) -> Result<()> {
        self.validate_host_cleanup(r)?;
        let d = self.backup_dir(r)?;
        if stage_exists(&d)? {
            for n in [
                "legacy-journal.json",
                "legacy-config.json",
                "legacy-hook.sh",
            ] {
                remove_local(&d.join(n))?;
            }
            fs::remove_dir(d)?;
        }
        Ok(())
    }
    async fn cleanup_migration_remote(&self, r: &TlsRecord) -> Result<bool> {
        let d = &r.config.remote_dir;
        let kind = self.remote.kind(d).await?;
        if r.created_directory {
            for n in r
                .hashes
                .keys()
                .map(String::as_str)
                .chain(std::iter::once("install.json"))
                .chain(RUNTIME)
            {
                let p = format!("{d}/{n}");
                if self.remote.kind(&p).await? == NodeKind::File {
                    self.remote.remove(&p).await?;
                }
            }
        }
        Ok(kind == NodeKind::Directory
            && (!r.created_directory || self.remote.rmdir(d).await.is_err()))
    }
}
fn read_raw(path: &Path, limit: u64) -> Result<Vec<u8>> {
    if !plain_local(path)? {
        return Err(Error::InvalidRecord);
    }
    let mut bytes = Vec::new();
    File::open(path)?.take(limit + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > limit {
        return Err(Error::InvalidRecord);
    }
    Ok(bytes)
}
fn write_raw_private(path: &Path, bytes: &[u8]) -> Result<()> {
    plain_local(path)?;
    let parent = path.parent().ok_or(Error::InvalidRecord)?;
    let mut tmp = tempfile::NamedTempFile::new_in(parent)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        tmp.as_file()
            .set_permissions(fs::Permissions::from_mode(0o600))?;
    }
    tmp.write_all(bytes)?;
    tmp.as_file().sync_all()?;
    tmp.persist(path).map_err(|e| Error::Io(e.error))?;
    #[cfg(unix)]
    File::open(parent)?.sync_all()?;
    Ok(())
}
