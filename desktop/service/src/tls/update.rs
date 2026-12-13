//! Reuse the installed TLS identity, hook and supervisor. The local journal is
//! the commit point. Before it changes, recovery selects the old executable.
//! Afterwards it only removes the four verified transaction links.
use super::*;

const AGENT: &str = "e1-wifi-agent";
const MANIFEST: &str = "install.json";
const SLOTS: [&str; 4] = [
    ".agent-prev",
    ".manifest-prev",
    ".agent-next",
    ".manifest-next",
];

#[derive(Serialize, Deserialize, Clone)]
pub(super) struct Change {
    prior: String,
    next: String,
    old_manifest: String,
    new_manifest: String,
}
impl Change {
    pub(super) fn validate(&self, r: &TlsRecord) -> Result<()> {
        let old = r.hashes[AGENT] == self.prior && r.manifest_hash == self.old_manifest;
        let new = r.hashes[AGENT] == self.next && r.manifest_hash == self.new_manifest;
        if r.phase != "installed"
            || !r.staged_complete
            || self.prior == self.next
            || (!old && !new)
            || self.slot_hashes().iter().any(|v| !hex(v, 64))
            || self.old_manifest != digest(&manifest(r, &self.prior)?)
            || self.new_manifest != digest(&manifest(r, &self.next)?)
        {
            return Err(Error::InvalidRecord);
        }
        Ok(())
    }
    fn slot_hashes(&self) -> [&str; 4] {
        [
            &self.prior,
            &self.old_manifest,
            &self.next,
            &self.new_manifest,
        ]
    }
}
fn manifest(r: &TlsRecord, agent: &str) -> Result<Vec<u8>> {
    let mut hashes = r.hashes.clone();
    hashes.insert(AGENT.into(), agent.into());
    r.manifest_for(&hashes)
}

impl<R: Remote> TlsInstaller<'_, R> {
    async fn check_owner(&self, expected: &str, r: &TlsRecord) -> Result<()> {
        self.preflight(expected, Some(r)).await?;
        if self.current()?.as_ref() != Some(&r.config)
            || r.phase != "installed"
            || r.migration.as_ref().is_some_and(|m| m.step != "committed")
            || self.remote.kind(HOOK).await? != NodeKind::File
            || self.remote.sha256(HOOK).await? != r.hashes["boot-hook.staged"]
            || self.remote.kind(&r.config.remote_dir).await? != NodeKind::Directory
        {
            return Err(Error::Conflict(
                "Active TLS service ownership is not established",
            ));
        }
        Ok(())
    }

    pub(super) async fn validate_update(&self, expected: &str, r: &TlsRecord) -> Result<()> {
        self.check_owner(expected, r).await?;
        let c = r.update.as_ref().ok_or(Error::InvalidRecord)?;
        c.validate(r)?;
        let d = &r.config.remote_dir;
        for (name, hash) in &r.hashes {
            let path = format!("{d}/{name}");
            if self.remote.kind(&path).await? != NodeKind::File {
                return Err(Error::Conflict("Missing active TLS file"));
            }
            let actual = self.remote.sha256(&path).await?;
            let valid = if name == AGENT {
                actual == c.prior || actual == c.next
            } else {
                actual == *hash
            };
            if !valid {
                return Err(Error::Conflict("A TLS file changed outside this update"));
            }
        }
        let path = format!("{d}/{MANIFEST}");
        if self.remote.kind(&path).await? != NodeKind::File {
            return Err(Error::InvalidRecord);
        }
        let actual = self.remote.sha256(&path).await?;
        if actual != c.old_manifest && actual != c.new_manifest {
            return Err(Error::Conflict("Unknown installation manifest"));
        }
        for (name, hash) in SLOTS.into_iter().zip(c.slot_hashes()) {
            let path = format!("{d}/{name}");
            match self.remote.kind(&path).await? {
                NodeKind::Absent => {}
                NodeKind::File if self.remote.sha256(&path).await? == hash => {}
                _ => return Err(Error::Conflict("Unrecognized update staging file")),
            }
        }
        for name in RUNTIME {
            if !matches!(
                self.remote.kind(&format!("{d}/{name}")).await?,
                NodeKind::File | NodeKind::Absent
            ) {
                return Err(Error::Conflict("Invalid runtime path"));
            }
        }
        Ok(())
    }

    async fn test_current(&self, r: &TlsRecord) -> Result<()> {
        let mut config = r.config.clone();
        config.host = self.remote.tls_host(config.host).await?;
        if !self.remote.healthy(&config).await? {
            return Err(Error::Remote);
        }
        Ok(())
    }

    async fn launch_update(&self, r: &TlsRecord) -> Result<()> {
        let d = &r.config.remote_dir;
        if self.remote.kind(&format!("{d}/enabled")).await? == NodeKind::Absent {
            self.remote
                .put_new(&format!("{d}/enabled"), b"", 0o600)
                .await?;
        }
        self.remote.launch(d).await?;
        self.test_current(r).await
    }

    async fn clear_slots(&self, expected: &str, r: &mut TlsRecord) -> Result<InstallationStatus> {
        self.validate_update(expected, r).await?;
        self.validate_remote(r, true).await?;
        let d = &r.config.remote_dir;
        for (name, hash) in SLOTS
            .into_iter()
            .zip(r.update.as_ref().ok_or(Error::InvalidRecord)?.slot_hashes())
        {
            let path = format!("{d}/{name}");
            match self.remote.kind(&path).await? {
                NodeKind::Absent => (),
                NodeKind::File if self.remote.sha256(&path).await? == hash => {
                    self.remote.remove(&path).await?
                }
                _ => return Err(Error::Conflict("Unknown staging file retained")),
            }
        }
        r.update = None;
        self.save(r)?;
        Ok(r.status())
    }

    async fn recover_locked(&self, expected: &str, mut r: TlsRecord) -> Result<InstallationStatus> {
        self.validate_update(expected, &r).await?;
        let d = &r.config.remote_dir;
        let c = r.update.as_ref().ok_or(Error::InvalidRecord)?;
        let old = r.hashes[AGENT] == c.prior;
        let mut changes = vec![];
        for (name, tag, desired) in [
            (AGENT, "agent", &r.hashes[AGENT]),
            (MANIFEST, "manifest", &r.manifest_hash),
        ] {
            let actual = self.remote.sha256(&format!("{d}/{name}")).await?;
            if actual != *desired {
                let source = format!("{d}/.{tag}-{}", if old { "prev" } else { "next" });
                if self.remote.kind(&source).await? != NodeKind::File
                    || self.remote.sha256(&source).await? != *desired
                {
                    return Err(Error::Conflict("Missing verified recovery material"));
                }
                changes.push((name, actual, desired));
            }
        }
        if !changes.is_empty() {
            self.remote.stop_owned(d).await?;
            for (name, actual, desired) in changes {
                self.remote
                    .swap_component(d, name, old, &actual, desired)
                    .await?;
            }
        }
        self.validate_remote(&r, true).await?;
        if self.remote.kind(&format!("{d}/enabled")).await? == NodeKind::Absent {
            self.launch_update(&r).await?;
        } else {
            // The USB cable can be removed between creating "enabled" and
            // launching the supervisor. A marker is not proof of liveness.
            // The verified supervisor uses a nonblocking single-instance flock.
            match self.test_current(&r).await {
                Err(Error::Remote) => self.launch_update(&r).await?,
                other => other?,
            }
        }
        self.clear_slots(expected, &mut r).await
    }
    pub async fn recover_agent(&self, expected: &str) -> Result<InstallationStatus> {
        let _guard = lock(&self.paths.journal.with_extension("lock"))?;
        let r = self.read_record()?.ok_or(Error::InvalidRecord)?;
        self.recover_locked(expected, r).await
    }
    pub async fn update_agent(&self, expected: &str) -> Result<InstallationStatus> {
        let _guard = lock(&self.paths.journal.with_extension("lock"))?;
        let mut r = self.record()?.ok_or(Error::InvalidRecord)?;
        self.check_owner(expected, &r).await?;
        self.validate_remote(&r, true).await?;
        let d = r.config.remote_dir.clone();
        let next = digest(&self.payloads.agent);
        if next == r.hashes[AGENT] {
            return Ok(r.status());
        }
        if self.remote.kind(&format!("{d}/enabled")).await? != NodeKind::File {
            return Err(Error::Conflict("Activate the current service first"));
        }
        for name in SLOTS {
            if self.remote.kind(&format!("{d}/{name}")).await? != NodeKind::Absent {
                return Err(Error::Conflict("Update path is occupied"));
            }
        }
        // Check connectivity while the previous service is still running.
        self.test_current(&r).await?;
        let bytes = manifest(&r, &next)?;
        let change = Change {
            prior: r.hashes[AGENT].clone(),
            next,
            old_manifest: r.manifest_hash.clone(),
            new_manifest: digest(&bytes),
        };
        r.update = Some(change.clone());
        self.save(&r)?;
        let transaction: Result<()> = async {
            self.remote
                .backup_component(&d, AGENT, &change.prior)
                .await?;
            self.remote
                .backup_component(&d, MANIFEST, &change.old_manifest)
                .await?;
            self.remote
                .put_new(&format!("{d}/.agent-next"), &self.payloads.agent, 0o700)
                .await?;
            self.remote
                .put_new(&format!("{d}/.manifest-next"), &bytes, 0o600)
                .await?;
            self.validate_update(expected, &r).await?;
            self.validate_remote(&r, true).await?;
            for (name, hash) in SLOTS.into_iter().zip(change.slot_hashes()) {
                if self.remote.sha256(&format!("{d}/{name}")).await? != hash {
                    return Err(Error::Remote);
                }
            }
            self.remote.stop_owned(&d).await?;
            self.remote
                .swap_component(&d, AGENT, false, &change.prior, &change.next)
                .await?;
            self.remote
                .swap_component(
                    &d,
                    MANIFEST,
                    false,
                    &change.old_manifest,
                    &change.new_manifest,
                )
                .await?;
            r.hashes.insert(AGENT.into(), change.next);
            r.manifest_hash = change.new_manifest;
            self.validate_remote(&r, true).await?;
            self.launch_update(&r).await?;
            self.check_owner(expected, &r).await?;
            self.save(&r)
        }
        .await;
        if let Err(error) = transaction {
            // Re-read the durable commit point even on an ambiguous USB error.
            let stored = self.read_record()?.ok_or(Error::InvalidRecord)?;
            if self.recover_locked(expected, stored).await.is_err() {
                return Err(Error::RecoveryNeeded);
            }
            return Err(error);
        }
        self.clear_slots(expected, &mut r)
            .await
            .map_err(|_| Error::RecoveryNeeded)
    }
}
