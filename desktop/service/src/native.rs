use super::*;
#[cfg(target_os = "macos")]
use e1_desktop_core::link_unreachable as may_check_direct;
use e1_usb::{UsbSession, shell_quote};
use std::time::{Duration, Instant};

/// Owns a caller-authenticated session. Construction never opens USB or writes
/// a device. Shell success framing is delegated to the reviewed e1-usb library.
pub struct NativeRemote {
    session: UsbSession,
    #[cfg(target_os = "macos")]
    direct: Option<(e1_desktop_core::DirectLink, bool)>,
}
impl NativeRemote {
    pub fn new(session: UsbSession) -> Self {
        Self {
            session,
            #[cfg(target_os = "macos")]
            direct: None,
        }
    }
    #[cfg(target_os = "macos")]
    pub fn with_direct_health(mut self, link: e1_desktop_core::DirectLink, only: bool) -> Self {
        self.direct = Some((link, only));
        self
    }
    async fn checked(&self, command: &str, seconds: u64) -> Result<Vec<u8>> {
        self.session
            .shell_checked(command, Duration::from_secs(seconds))
            .await
            .map_err(|_| Error::Remote)
    }
}
fn q(value: &str) -> Result<String> {
    shell_quote(value).map_err(|_| Error::Invalid("Invalid remote path"))
}
fn owned_target(path: &str) -> bool {
    path.rsplit_once('/').is_some_and(|(d, n)| {
        valid_dir(d)
            && (FILES.contains(&n)
                || RUNTIME.contains(&n)
                || [
                    "install.json",
                    "server-cert.der",
                    "server-key.der",
                    ".agent-next",
                    ".agent-prev",
                    ".manifest-next",
                    ".manifest-prev",
                ]
                .contains(&n))
    })
}
fn component_paths(dir: &str, name: &str, previous: bool) -> Result<(String, String)> {
    if !valid_dir(dir) {
        return Err(Error::InvalidRecord);
    }
    let tag = match name {
        "e1-wifi-agent" => "agent",
        "install.json" => "manifest",
        _ => return Err(Error::InvalidRecord),
    };
    let suffix = if previous { "prev" } else { "next" };
    Ok((format!("{dir}/{name}"), format!("{dir}/.{tag}-{suffix}")))
}
fn directory(d: &str) -> Result<String> {
    if !valid_dir(d) {
        return Err(Error::Invalid("Remote directory is outside owned userdata"));
    }
    q(d)
}
#[async_trait]
impl Remote for NativeRemote {
    fn fingerprint(&self) -> String {
        self.session.device().fingerprint()
    }
    async fn userdata_layout(&self) -> Result<bool> {
        let script = r#"if [ "$(readlink -f /userdata)" = /userdata ] && [ "$(readlink -f /data)" = /userdata ] && [ "$(readlink -f /data/cfg)" = /userdata/cfg ]; then
 if [ -e /data/cfg/rockchip_test ] || [ -L /data/cfg/rockchip_test ]; then
  if [ "$(readlink -f /data/cfg/rockchip_test)" = /userdata/cfg/rockchip_test ]; then echo yes; else echo no; fi
 else echo yes; fi
else echo no; fi"#;
        Ok(self.checked(script, 30).await?.trim_ascii() == b"yes")
    }
    async fn kind(&self, path: &str) -> Result<NodeKind> {
        let p = q(path)?;
        let out=self.checked(&format!("if [ -L {p} ]; then echo symlink; elif [ -f {p} ]; then echo file; elif [ -d {p} ]; then echo dir; elif [ -e {p} ]; then echo other; else echo absent; fi"),30).await?;
        match std::str::from_utf8(&out).map_err(|_| Error::Remote)?.trim() {
            "absent" => Ok(NodeKind::Absent),
            "file" => Ok(NodeKind::File),
            "dir" => Ok(NodeKind::Directory),
            "symlink" => Ok(NodeKind::Symlink),
            "other" => Ok(NodeKind::Other),
            _ => Err(Error::Remote),
        }
    }
    async fn read(&self, path: &str) -> Result<Vec<u8>> {
        // ADB shell may enable PTY ONLCR; encode before the transport so real
        // LF/CRLF/NUL bytes are reconstructed rather than normalized.
        let encoded = self.checked(&binary_read_command(path)?, 30).await?;
        decode_hex_read(&encoded, 4 * 1024 * 1024)
    }
    async fn sha256(&self, path: &str) -> Result<String> {
        let out = self
            .checked(&format!("/usr/bin/sha256sum {}", q(path)?), 30)
            .await?;
        let hash = std::str::from_utf8(&out)
            .map_err(|_| Error::Remote)?
            .split_whitespace()
            .next()
            .ok_or(Error::Remote)?;
        if !hex(hash, 64) {
            return Err(Error::Remote);
        }
        Ok(hash.into())
    }
    async fn mkdir(&self, path: &str) -> Result<()> {
        if path != HOOK_PARENT && !valid_dir(path) {
            return Err(Error::Invalid("Directory is outside installation scope"));
        }
        let p = q(path)?;
        self.checked(
            &format!("test ! -e {p} && test ! -L {p} && mkdir -m 700 {p}"),
            30,
        )
        .await?;
        Ok(())
    }
    async fn put_new(&self, path: &str, data: &[u8], mode: u32) -> Result<()> {
        if !owned_target(path) || ![0o600, 0o700].contains(&mode) {
            return Err(Error::Invalid("File is outside installation scope"));
        }
        let (parent, _) = path.rsplit_once('/').ok_or(Error::Remote)?;
        if self.kind(parent).await? != NodeKind::Directory {
            return Err(Error::Remote);
        }
        let upload = format!("{parent}/.upload-{}", random_hex(8)?);
        let u = q(&upload)?;
        let target = q(path)?;
        if self.kind(&upload).await? != NodeKind::Absent {
            return Err(Error::Remote);
        }
        let mut local = tempfile::NamedTempFile::new()?;
        local.write_all(data)?;
        local.as_file().sync_all()?;
        let result=async {
            self.session.push_file(local.path(),&upload,0o600,Duration::from_secs(90)).await.map_err(|_|Error::Remote)?;
            let expected=digest(data);
            self.checked(&format!("test \"$(/usr/bin/sha256sum {u} | cut -d ' ' -f 1)\" = {expected}\nchmod {mode:o} {u}\nln -T {u} {target}\nrm -f {u}"),30).await?;
            if self.sha256(path).await?!=expected {return Err(Error::Remote);}Ok(())
        }.await;
        let cleanup = self.checked(&format!("rm -f {u}"), 30).await;
        if cleanup.is_err() {
            return Err(Error::Remote);
        }
        result
    }
    async fn publish_hook(&self, source: &str) -> Result<()> {
        if !source
            .strip_suffix("/boot-hook.staged")
            .is_some_and(valid_dir)
        {
            return Err(Error::Invalid("Hook source is outside owned installation"));
        }
        self.checked(&format!("ln -T {} {}", q(source)?, q(HOOK)?), 30)
            .await?;
        Ok(())
    }
    async fn swap_owned_hook(&self, source: &str, expected_hash: &str) -> Result<()> {
        let parent = source
            .strip_suffix("/boot-hook.staged")
            .filter(|p| valid_dir(p))
            .ok_or(Error::Invalid("Hook source is outside owned userdata"))?;
        let temp = format!("{parent}/.hook-swap-{}", random_hex(8)?);
        self.checked(&owned_swap_script(source, HOOK, &temp, expected_hash)?, 30)
            .await?;
        Ok(())
    }
    async fn backup_component(&self, dir: &str, name: &str, expected: &str) -> Result<()> {
        let (active, previous) = component_paths(dir, name, true)?;
        if !hex(expected, 64) || self.kind(dir).await? != NodeKind::Directory {
            return Err(Error::InvalidRecord);
        }
        let (a, p) = (q(&active)?, q(&previous)?);
        self.checked(
            &format!(
                r#"test -f {a} && test ! -L {a} || exit 1
test "$(/usr/bin/sha256sum {a} | cut -d ' ' -f 1)" = {expected} || exit 1
ln -T {a} {p}"#
            ),
            30,
        )
        .await?;
        Ok(())
    }
    async fn swap_component(
        &self,
        dir: &str,
        name: &str,
        restore: bool,
        expected: &str,
        incoming: &str,
    ) -> Result<()> {
        let (active, source) = component_paths(dir, name, restore)?;
        if !hex(incoming, 64) || self.kind(dir).await? != NodeKind::Directory {
            return Err(Error::InvalidRecord);
        }
        let temp = format!("{dir}/.swap-{}", random_hex(8)?);
        let script = owned_swap_script(&source, &active, &temp, expected)?;
        let src = q(&source)?;
        self.checked(
            &format!(
                r#"test -f {src} && test ! -L {src} || exit 1
test "$(/usr/bin/sha256sum {src} | cut -d ' ' -f 1)" = {incoming} || exit 1
{script}"#
            ),
            30,
        )
        .await?;
        if self.sha256(&active).await? != incoming {
            return Err(Error::Remote);
        }
        Ok(())
    }
    async fn remove(&self, path: &str) -> Result<()> {
        if path != HOOK && !owned_target(path) {
            return Err(Error::Invalid("Removal is outside installation scope"));
        }
        self.checked(&format!("rm -f {}", q(path)?), 30).await?;
        Ok(())
    }
    async fn rmdir(&self, path: &str) -> Result<()> {
        if path != HOOK_PARENT && !valid_dir(path) {
            return Err(Error::Invalid(
                "Directory removal is outside installation scope",
            ));
        }
        self.checked(&format!("rmdir {}", q(path)?), 30).await?;
        Ok(())
    }
    async fn current_host(&self) -> Result<Ipv4Addr> {
        let out = self.checked("ip -4 -o addr show dev wlan0", 30).await?;
        let text = std::str::from_utf8(&out).map_err(|_| Error::Remote)?;
        let mut fields = text.split_whitespace();
        while let Some(word) = fields.next() {
            if word == "inet" {
                return fields
                    .next()
                    .and_then(|v| v.split('/').next())
                    .and_then(|v| v.parse().ok())
                    .ok_or(Error::Remote);
            }
        }
        Err(Error::Remote)
    }
    async fn stop_owned(&self, dir: &str) -> Result<()> {
        let d = directory(dir)?;
        let script = q(&format!("{dir}/supervisor.sh"))?;
        let binary = q(&format!("{dir}/e1-wifi-agent"))?;
        if self.kind(dir).await? != NodeKind::Directory {
            return Err(Error::Remote);
        }
        self.checked(&format!(r#"rm -f {d}/enabled
for entry in supervisor agent; do
  f={d}/$entry.pid
  if [ -f "$f" ] && [ ! -L "$f" ]; then
    p=$(cat "$f")
    case "$p" in ''|*[!0-9]*) exit 1;; esac
    if [ -d /proc/$p ]; then
      if [ "$entry" = supervisor ]; then
        tr '\000' '\n' < /proc/$p/cmdline | grep -Fqx {script} || exit 1
      else
        test "$(readlink /proc/$p/exe)" = {binary} || exit 1
      fi
      kill -TERM "$p"
      n=0; while kill -0 "$p" 2>/dev/null; do n=$((n+1)); test "$n" -lt 50 || exit 1; sleep 0.1; done
    fi
  fi
done"#),20).await?;
        Ok(())
    }
    async fn launch(&self, dir: &str) -> Result<()> {
        let d = directory(dir)?;
        let script = q(&format!("{dir}/supervisor.sh"))?;
        self.checked(
            &format!(
                r#"/usr/bin/setsid /bin/sh {d}/supervisor.sh </dev/null >>{d}/supervisor.log 2>&1 &
sleep 1
test -f {d}/supervisor.pid && test ! -L {d}/supervisor.pid
p=$(cat {d}/supervisor.pid)
case "$p" in ''|*[!0-9]*) exit 1;; esac
kill -0 "$p"
tr '\000' '\n' < /proc/$p/cmdline | grep -Fqx {script}"#
            ),
            10,
        )
        .await?;
        Ok(())
    }
    #[cfg(target_os = "macos")]
    fn can_check_direct(&self) -> bool {
        self.direct.is_some()
    }

    async fn healthy(&self, config: &PairingConfig) -> Result<bool> {
        let client = config.client()?;
        let secure = client.is_secure();
        #[cfg(target_os = "macos")]
        let direct = match self.direct.as_ref().filter(|_| secure) {
            Some((link, only)) => Some((
                config
                    .client_for(Duration::from_secs(5))?
                    .with_direct_link(link.clone())
                    .map_err(|_| Error::InvalidRecord)?,
                *only || config.host().is_none(),
            )),
            None => None,
        };
        tokio::task::spawn_blocking(move || {
            let end = Instant::now() + Duration::from_secs(8);
            while Instant::now() < end {
                let mut probe = &client;
                #[cfg(target_os = "macos")]
                if let Some((radio, true)) = &direct {
                    probe = radio;
                }
                let ping = probe.ping();
                #[cfg(target_os = "macos")]
                let ping = match (&direct, &ping) {
                    (Some((radio, false)), Err(error)) if may_check_direct(error) => {
                        probe = radio;
                        radio.ping()
                    }
                    _ => ping,
                };
                match ping {
                    Ok(_) if !secure || probe.list_recordings().is_ok() => return true,
                    Err(error) if !e1_desktop_core::link_unreachable(&error) => return false,
                    _ => std::thread::sleep(Duration::from_millis(200)),
                }
            }
            false
        })
        .await
        .map_err(|_| Error::Remote)
    }
    async fn retire_temporary(&self, config: &PairingConfig) -> Result<()> {
        if config.is_persistent() || config.fingerprint() != self.fingerprint() {
            return Err(Error::Identity);
        }
        let d = directory(config.remote_dir())?;
        let binary = q(&format!("{}/e1-wifi-agent", config.remote_dir()))?;
        if self.kind(config.remote_dir()).await? != NodeKind::Directory {
            return Err(Error::Remote);
        }
        self.checked(
            &format!(
                r#"if [ -f {d}/pid ] && [ ! -L {d}/pid ]; then
 p=$(cat {d}/pid);case "$p" in ''|*[!0-9]*) exit 1;; esac
 if [ -d /proc/$p ]; then
  test "$(readlink /proc/$p/exe)" = {binary} || exit 1
  kill -TERM "$p"
  n=0;while kill -0 "$p" 2>/dev/null;do n=$((n+1));test "$n" -lt 50 || exit 1;sleep 0.1;done
 fi
fi"#
            ),
            20,
        )
        .await?;
        Ok(())
    }
}

fn owned_swap_script(source: &str, target: &str, temp: &str, expected: &str) -> Result<String> {
    if !hex(expected, 64) {
        return Err(Error::Invalid("Invalid expected hook hash"));
    }
    let (source, target, temp) = (q(source)?, q(target)?, q(temp)?);
    let cleanup = q(&format!("rm -f {temp}"))?;
    Ok(format!(
        r#"test -f {source} && test ! -L {source} || exit 1
test -f {target} && test ! -L {target} || exit 1
test "$(/usr/bin/sha256sum {target} | cut -d ' ' -f 1)" = {expected} || exit 1
test ! -e {temp} && test ! -L {temp} || exit 1
ln -T {source} {temp} || exit 1
trap {cleanup} EXIT || exit 1
# Recheck immediately before atomic replacement; never unlink the live hook.
test -f {target} && test ! -L {target} || exit 1
test "$(/usr/bin/sha256sum {target} | cut -d ' ' -f 1)" = {expected} || exit 1
# This device's BusyBox mv supports -f, not -T. The checked absolute target
# is an existing plain file on the same userdata filesystem; do not unlink it.
mv -f {temp} {target}"#
    ))
}

#[cfg(all(test, unix))]
mod swap_tests {
    use super::*;
    use std::os::unix::fs::symlink;
    #[test]
    fn actual_shell_owned_swap_preserves_source_and_rejects_unknown_or_symlink_hook() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("new hook");
        let dst = dir.path().join("live hook");
        let tmp = dir.path().join("stage hook");
        fs::write(&src, b"new owned hook").unwrap();
        fs::write(&dst, b"old owned hook").unwrap();
        let expected = digest(b"old owned hook");
        let script = owned_swap_script(
            src.to_str().unwrap(),
            dst.to_str().unwrap(),
            tmp.to_str().unwrap(),
            &expected,
        )
        .unwrap();
        // Only sha256sum/ln are adapted for the macOS host. The device's
        // BusyBox mv supports -f/-i/-n, not -T: never rewrite mv in this fixture.
        let script = script
            .replace("/usr/bin/sha256sum", "shasum -a 256")
            .replace("ln -T ", "ln ");
        let script = format!(
            r#"mv() {{
 for argument in "$@"; do
  if [ "$argument" = -T ]; then echo 'device mv fixture rejects -T' >&2; return 2; fi
 done
 command /bin/mv "$@"
}}
{script}"#
        );
        let run = || {
            std::process::Command::new("/bin/sh")
                .arg("-c")
                .arg(&script)
                .status()
                .unwrap()
        };
        fs::write(&dst, b"third-party hook").unwrap();
        assert!(!run().success());
        assert_eq!(fs::read(&dst).unwrap(), b"third-party hook");
        assert_eq!(fs::read(&src).unwrap(), b"new owned hook");
        assert!(!tmp.exists());
        fs::remove_file(&dst).unwrap();
        symlink(&src, &dst).unwrap();
        assert!(!run().success());
        assert!(fs::symlink_metadata(&dst).unwrap().file_type().is_symlink());
        assert!(!tmp.exists());
        assert_eq!(fs::read(&src).unwrap(), b"new owned hook");
        fs::remove_file(&dst).unwrap();
        fs::create_dir(&dst).unwrap();
        assert!(!run().success());
        assert_eq!(fs::read_dir(&dst).unwrap().count(), 0);
        assert_eq!(fs::read(&src).unwrap(), b"new owned hook");
        assert!(!tmp.exists());
        fs::remove_dir(&dst).unwrap();
        fs::write(&dst, b"old owned hook").unwrap();
        assert!(run().success());
        assert_eq!(fs::read(&dst).unwrap(), b"new owned hook");
        assert_eq!(fs::read(&src).unwrap(), b"new owned hook");
        assert!(!tmp.exists());
    }
}

fn binary_read_command(path: &str) -> Result<String> {
    Ok(format!("/usr/bin/xxd -p {}", q(path)?))
}
fn decode_hex_read(input: &[u8], limit: usize) -> Result<Vec<u8>> {
    let mut decoded = Vec::with_capacity((input.len() / 2).min(limit));
    let mut high = None;
    for &byte in input {
        if byte.is_ascii_whitespace() {
            continue;
        }
        let value = match byte {
            b'0'..=b'9' => byte - b'0',
            b'a'..=b'f' => byte - b'a' + 10,
            b'A'..=b'F' => byte - b'A' + 10,
            _ => return Err(Error::Remote),
        };
        if let Some(previous) = high.take() {
            if decoded.len() >= limit {
                return Err(Error::Remote);
            }
            decoded.push(previous * 16 + value);
        } else {
            high = Some(value);
        }
    }
    if high.is_some() {
        return Err(Error::Remote);
    }
    Ok(decoded)
}

#[cfg(all(test, unix))]
mod binary_read_tests {
    use super::*;
    use std::os::fd::FromRawFd;
    fn actual_pty_shell(command: &str) -> Vec<u8> {
        let mut master = -1;
        let mut slave = -1;
        assert_eq!(
            unsafe {
                libc::openpty(
                    &mut master,
                    &mut slave,
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                )
            },
            0
        );
        let mut master = unsafe { File::from_raw_fd(master) };
        let slave = unsafe { File::from_raw_fd(slave) };
        let mut flags = std::mem::MaybeUninit::<libc::termios>::uninit();
        assert_eq!(
            unsafe { libc::tcgetattr(slave.as_raw_fd(), flags.as_mut_ptr()) },
            0
        );
        let mut flags = unsafe { flags.assume_init() };
        flags.c_oflag |= libc::OPOST | libc::ONLCR;
        assert_eq!(
            unsafe { libc::tcsetattr(slave.as_raw_fd(), libc::TCSANOW, &flags) },
            0
        );
        let mut child = std::process::Command::new("/bin/sh")
            .args(["-c", command])
            .stdin(std::process::Stdio::null())
            .stdout(slave.try_clone().unwrap())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap();
        drop(slave);
        let mut bytes = Vec::new();
        let mut buffer = [0; 4096];
        loop {
            match master.read(&mut buffer) {
                Ok(0) => break,
                Ok(n) => bytes.extend_from_slice(&buffer[..n]),
                Err(e) if e.raw_os_error() == Some(libc::EIO) => break,
                Err(e) => panic!("PTY fixture failed: {e}"),
            }
        }
        assert!(child.wait().unwrap().success());
        bytes
    }
    use std::os::fd::AsRawFd;
    #[test]
    fn binary_read_real_pty_cat_changes_newlines_but_hex_roundtrip_preserves_original_bytes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("binary fixture");
        let original = b"NUL\x00LF\nCRLF\r\nFF\xffEND\n";
        fs::write(&path, original).unwrap();
        let quoted = q(path.to_str().unwrap()).unwrap();
        let raw_cat = actual_pty_shell(&format!("cat {quoted}"));
        assert_ne!(raw_cat, original);
        assert_ne!(digest(&raw_cat), digest(original));
        let encoded = actual_pty_shell(&binary_read_command(path.to_str().unwrap()).unwrap());
        assert!(encoded.windows(2).any(|w| w == b"\r\n"));
        assert_eq!(decode_hex_read(&encoded, 1024).unwrap(), original);
    }
    #[test]
    fn binary_read_malformed_hex_or_oversized_decoded_data_is_rejected() {
        for bad in [
            b"0".as_slice(),
            b"00xz",
            b"xxd: unavailable",
            b"00\x0001",
            b"00 0",
        ] {
            assert!(decode_hex_read(bad, 16).is_err());
        }
        assert!(decode_hex_read(b"000102", 2).is_err());
        assert_eq!(
            decode_hex_read(b"00 0d\r\n0a ff\t", 4).unwrap(),
            b"\0\r\n\xff"
        );
        assert!(decode_hex_read(b" \r\n", 0).unwrap().is_empty());
    }
}

#[cfg(all(test, target_os = "macos"))]
mod health_tests {
    use super::*;
    use e1_desktop_core::Error as Wire;
    #[test]
    fn only_a_transport_outage_can_switch_the_usb_health_check_to_direct() {
        assert!(may_check_direct(&Wire::Io(
            io::ErrorKind::HostUnreachable.into()
        )));
        assert!(!may_check_direct(&Wire::Io(
            io::ErrorKind::Interrupted.into()
        )));
        assert!(!may_check_direct(&Wire::Authentication));
        assert!(!may_check_direct(&Wire::Protocol("TLS")));
        assert!(!may_check_direct(&Wire::Remote("busy".into())));
    }
}
