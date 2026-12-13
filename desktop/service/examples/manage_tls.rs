//! Explicit TLS hardware acceptance/recovery tool. No action runs by default.
use e1_service::{Installer, NativeRemote, Paths, Payloads, TlsInstaller, TlsOrigin, TlsPayloads};
use e1_usb::{UsbSession, enumerate, select_e1};
use std::{
    env,
    ffi::OsString,
    fs::File,
    io::Read,
    path::{Path, PathBuf},
    process::ExitCode,
    time::Duration,
};

const USAGE: &str = "Usage: manage_tls <inspect|install|upgrade|resume|disable|rollback|rollback-upgrade> <absolute-state-directory> <absolute-TLS-helper-file> [--expected <64-lowercase-hex-fingerprint>]\nNo arguments/help perform no operation. Existing adbkey is required and reused. All local record identities must agree. No implicit upgrade, build, key generation or deployment occurs.";
struct Options {
    action: String,
    state: PathBuf,
    helper: PathBuf,
    expected: Option<String>,
}
fn valid_fingerprint(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}
fn parse(args: Vec<OsString>) -> Result<Option<Options>, &'static str> {
    if args.is_empty() || (args.len() == 1 && ["--help", "-h"].iter().any(|v| args[0] == *v)) {
        return Ok(None);
    }
    if ![3, 5].contains(&args.len()) {
        return Err(USAGE);
    }
    let action = args[0]
        .to_str()
        .filter(|v| {
            [
                "inspect",
                "install",
                "upgrade",
                "resume",
                "disable",
                "rollback",
                "rollback-upgrade",
            ]
            .contains(v)
        })
        .ok_or(USAGE)?;
    let state = PathBuf::from(&args[1]);
    let helper = PathBuf::from(&args[2]);
    if !state.is_absolute() || !helper.is_absolute() {
        return Err("State directory and TLS helper file must be explicit absolute paths");
    }
    let expected = if args.len() == 5 {
        if args[3] != "--expected" {
            return Err(USAGE);
        }
        let value = args[4]
            .to_str()
            .filter(|v| valid_fingerprint(v))
            .ok_or("Expected fingerprint must be 64 lowercase hexadecimal characters")?;
        Some(value.to_owned())
    } else {
        None
    };
    Ok(Some(Options {
        action: action.into(),
        state,
        helper,
        expected,
    }))
}
fn bounded_file(path: &Path, limit: u64) -> Result<Vec<u8>, &'static str> {
    let metadata =
        std::fs::symlink_metadata(path).map_err(|_| "Required local file is unavailable")?;
    if !metadata.is_file() || metadata.file_type().is_symlink() || metadata.len() > limit {
        return Err("Required local file is not an allowed regular file");
    }
    let mut bytes = vec![];
    File::open(path)
        .map_err(|_| "Required local file cannot be opened")?
        .take(limit + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| "Required local file cannot be read")?;
    if bytes.len() as u64 > limit {
        return Err("Required local file exceeds size limit");
    }
    Ok(bytes)
}
fn record_fingerprint(path: &Path, journal: bool) -> Result<Option<String>, &'static str> {
    match std::fs::symlink_metadata(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err("Local pairing or journal cannot be inspected"),
        Ok(_) => {}
    }
    let value: serde_json::Value = serde_json::from_slice(&bounded_file(
        path,
        if journal { 256 * 1024 } else { 64 * 1024 },
    )?)
    .map_err(|_| "Local pairing or journal is invalid")?;
    let fingerprint = if journal {
        value.pointer("/config/fingerprint")
    } else {
        value.get("fingerprint")
    }
    .and_then(serde_json::Value::as_str)
    .filter(|v| valid_fingerprint(v))
    .ok_or("Local record has no valid fingerprint; refusing to trust another identity")?;
    Ok(Some(fingerprint.to_owned()))
}
fn expected_fingerprint(state: &Path, explicit: Option<&str>) -> Result<String, &'static str> {
    if explicit.is_some_and(|v| !valid_fingerprint(v)) {
        return Err("Explicit fingerprint is invalid");
    }
    let config = record_fingerprint(&state.join("wifi-session.json"), false)?;
    let journal = record_fingerprint(&state.join("persistent-install.json"), true)?;
    let tls = record_fingerprint(&state.join("persistent-tls-install.json"), true)?;
    let expected=explicit.or(config.as_deref()).or(journal.as_deref()).or(tls.as_deref()).ok_or("No existing device identity; first installation requires an explicit --expected fingerprint")?;
    if config.as_deref().is_some_and(|v| v != expected)
        || journal.as_deref().is_some_and(|v| v != expected)
        || tls.as_deref().is_some_and(|v| v != expected)
    {
        return Err(
            "Local and explicit device identities disagree; no USB operation was attempted",
        );
    }
    Ok(expected.into())
}

async fn run(options: Options) -> Result<(), String> {
    let metadata = std::fs::symlink_metadata(&options.state)
        .map_err(|_| "Existing state directory is required")?;
    if !metadata.is_dir() || metadata.file_type().is_symlink() {
        return Err("State must be a regular absolute directory".into());
    }
    let expected = expected_fingerprint(&options.state, options.expected.as_deref())?;
    let key = options.state.join("adbkey");
    let _ = bounded_file(&key, 64 * 1024)
        .map_err(|_| "An existing bounded regular adbkey is required; keys are never generated")?;
    let helper = bounded_file(&options.helper, 32 * 1024 * 1024)?;
    if helper.is_empty() {
        return Err("TLS helper file is empty".into());
    }
    let devices = enumerate(Duration::from_secs(10))
        .await
        .map_err(|_| "E1 USB enumeration failed")?;
    let device = select_e1(&devices, None).map_err(|_| "Exactly one usable E1 is required")?;
    if device.fingerprint() != expected {
        return Err("Connected E1 identity differs; USB session was not opened".into());
    }
    let session = UsbSession::connect(&device, &key, Duration::from_secs(15))
        .await
        .map_err(|_| "Existing-key USB authorization or connection failed")?;
    let remote = NativeRemote::new(session);
    let paths = Paths::in_directory(&options.state);
    let tls = TlsInstaller::new(
        &remote,
        paths.clone(),
        TlsPayloads::new(helper.clone()).map_err(|_| "Invalid TLS helper")?,
    )
    .map_err(|_| "Invalid installation paths")?;
    // An error must never be interpreted as absence/legacy fallback.
    let recorded = tls
        .recorded_status()
        .map_err(|e| format!("TLS state inspection failed: {e}"))?;
    let origin = recorded.as_ref().map(|s| s.origin);
    if recorded.as_ref().is_some_and(|s| s.recovery_only)
        && !["inspect", "rollback-upgrade"].contains(&options.action.as_str())
    {
        return Err(
            "Incomplete recovery backups permit only inspect or explicit rollback-upgrade".into(),
        );
    }
    let result=match options.action.as_str() {
        "inspect" if recorded.is_none()=>{
            // Legacy payload fields are unused by these read-only inspection
            // methods. Real templates are embedded; no old action can be selected.
            let payload=Payloads::new(helper,
                include_bytes!("../../../device/service/supervisor.sh").to_vec(),
                include_str!("../../../device/service/boot-hook.sh.in").into()).map_err(|_|"Invalid embedded inspection templates")?;
            let legacy=Installer::new(&remote,paths,payload).map_err(|_|"Invalid installation paths")?;
            match legacy.inspect(&expected).await {Ok(status)=>Ok(status),Err(_)=>legacy.inspect_recovery(&expected).await}
        }
        "inspect"=>tls.inspect(&expected).await,
        "install" if origin!=Some(TlsOrigin::LegacyMigration)=>tls.install(&expected).await,
        "upgrade" if origin!=Some(TlsOrigin::Fresh)=>tls.upgrade_from_legacy(&expected).await,
        "resume" if recorded.is_some()=>tls.resume(&expected).await,
        "disable" if recorded.is_some()=>tls.disable(&expected).await,
        "rollback" if origin==Some(TlsOrigin::Fresh)=>tls.rollback(&expected).await,
        "rollback-upgrade" if origin==Some(TlsOrigin::LegacyMigration)=>tls.rollback_upgrade(&expected).await,
        _=>return Err("Action does not match the recorded installation origin; choose an explicit matching recovery action".into()),
    }.map_err(|e|format!("Service action failed: {e}"))?;
    println!(
        "Service action {} completed; phase: {}",
        options.action, result.phase
    );
    if result.preserved_directory {
        println!("Unknown content was preserved in a directory");
    }
    Ok(())
}

#[tokio::main]
async fn main() -> ExitCode {
    match parse(env::args_os().skip(1).collect()) {
        Ok(None) => {
            println!("{USAGE}");
            ExitCode::SUCCESS
        }
        Err(message) => {
            eprintln!("{message}");
            ExitCode::FAILURE
        }
        Ok(Some(options)) => match run(options).await {
            Ok(()) => ExitCode::SUCCESS,
            Err(message) => {
                eprintln!("{message}");
                ExitCode::FAILURE
            }
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsString;
    const FP: &str = "ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff";
    fn args(values: &[&str]) -> Vec<OsString> {
        values.iter().map(OsString::from).collect()
    }
    #[test]
    fn no_arguments_and_help_never_select_usb_or_a_mutation() {
        assert!(parse(vec![]).unwrap().is_none());
        assert!(parse(args(&["--help"])).unwrap().is_none());
        assert!(parse(args(&["upgrade"])).is_err());
        assert!(parse(args(&["unknown", "/state", "/helper"])).is_err());
    }
    #[test]
    fn explicit_actions_and_absolute_helper_and_state_are_required() {
        let temp = std::env::temp_dir();
        for action in [
            "inspect",
            "install",
            "upgrade",
            "resume",
            "disable",
            "rollback",
            "rollback-upgrade",
        ] {
            assert_eq!(
                parse(vec![
                    action.into(),
                    temp.join("state").into_os_string(),
                    temp.join("helper").into_os_string()
                ])
                .unwrap()
                .unwrap()
                .action,
                action
            );
        }
        assert!(parse(args(&["upgrade", "relative", "/helper"])).is_err());
        assert!(parse(args(&["upgrade", "/state", "relative"])).is_err());
        assert!(
            parse(args(&[
                "upgrade",
                "/state",
                "/helper",
                "--expected",
                "invalid"
            ]))
            .is_err()
        );
    }
    #[test]
    fn all_three_local_records_and_explicit_identity_must_agree_before_usb() {
        let temp = tempfile::tempdir().unwrap();
        assert!(expected_fingerprint(temp.path(), None).is_err());
        assert_eq!(expected_fingerprint(temp.path(), Some(FP)).unwrap(), FP);
        for (name, journal) in [
            ("wifi-session.json", false),
            ("persistent-install.json", true),
            ("persistent-tls-install.json", true),
        ] {
            let value = if journal {
                serde_json::json!({"config":{"fingerprint":FP}})
            } else {
                serde_json::json!({"fingerprint":FP})
            };
            std::fs::write(temp.path().join(name), serde_json::to_vec(&value).unwrap()).unwrap();
        }
        assert_eq!(expected_fingerprint(temp.path(), None).unwrap(), FP);
        assert!(expected_fingerprint(temp.path(), Some(&"e".repeat(64))).is_err());
        std::fs::write(
            temp.path().join("persistent-tls-install.json"),
            serde_json::to_vec(&serde_json::json!({"config":{"fingerprint":"e".repeat(64)}}))
                .unwrap(),
        )
        .unwrap();
        assert!(expected_fingerprint(temp.path(), None).is_err());
    }
}
