//! Explicit hardware acceptance harness. It is never run by the test suite.
use e1_service::{Installer, NativeRemote, Paths, Payloads};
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

const USAGE: &str = "Usage: manage <inspect|resume|disable|install|uninstall> <absolute-state-directory> <absolute-payload-repository-root> [--expected <64-lowercase-hex-fingerprint>]\nThe state directory must contain an existing adbkey. No argument means no operation. First installation without local records requires --expected.";
struct Options {
    action: String,
    state: PathBuf,
    payload: PathBuf,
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
        .filter(|v| ["inspect", "resume", "disable", "install", "uninstall"].contains(v))
        .ok_or(USAGE)?;
    let state = PathBuf::from(&args[1]);
    let payload = PathBuf::from(&args[2]);
    if !state.is_absolute() || !payload.is_absolute() {
        return Err("State and payload directories must be explicit absolute paths");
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
        payload,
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
    let value: serde_json::Value = serde_json::from_slice(&bounded_file(path, 256 * 1024)?)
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
    let expected=explicit.or(config.as_deref()).or(journal.as_deref()).ok_or("No existing device identity; first installation requires an explicit --expected fingerprint")?;
    if config.as_deref().is_some_and(|v| v != expected)
        || journal.as_deref().is_some_and(|v| v != expected)
    {
        return Err(
            "Local and explicit device identities disagree; no USB operation was attempted",
        );
    }
    Ok(expected.into())
}
fn payloads(root: &Path) -> Result<Payloads, &'static str> {
    let agent = bounded_file(
        &root.join("mac/vendor/e1-wifi-agent-linux-aarch64"),
        32 * 1024 * 1024,
    )?;
    let supervisor = bounded_file(&root.join("device/service/supervisor.sh"), 64 * 1024)?;
    let hook = String::from_utf8(bounded_file(
        &root.join("device/service/boot-hook.sh.in"),
        64 * 1024,
    )?)
    .map_err(|_| "Hook template is not UTF-8")?;
    Payloads::new(agent, supervisor, hook).map_err(|_| "Payload set is incomplete or invalid")
}
async fn run(options: Options) -> Result<(), String> {
    // Validate identity, key existence and payloads before opening any USB device.
    let expected = expected_fingerprint(&options.state, options.expected.as_deref())?;
    let key = options.state.join("adbkey");
    let metadata = std::fs::symlink_metadata(&key)
        .map_err(|_| "An existing adbkey is required; this tool never creates keys")?;
    if !metadata.is_file() || metadata.file_type().is_symlink() {
        return Err("Existing adbkey must be a regular file".into());
    }
    let payloads = payloads(&options.payload)?;
    let devices = enumerate(Duration::from_secs(10))
        .await
        .map_err(|_| "E1 USB enumeration failed")?;
    let selected =
        select_e1(&devices, None).map_err(|_| "Exactly one E1 with a usable serial is required")?;
    if selected.fingerprint() != expected {
        return Err(
            "Connected E1 does not match the expected fingerprint; USB session was not opened"
                .into(),
        );
    }
    let session = UsbSession::connect(&selected, &key, Duration::from_secs(15))
        .await
        .map_err(|_| "Existing-key USB authorization or connection failed")?;
    let remote = NativeRemote::new(session);
    let installer = Installer::new(&remote, Paths::in_directory(&options.state), payloads)
        .map_err(|_| "Local installation paths or payloads are invalid")?;
    let result = match options.action.as_str() {
        "inspect" => installer.inspect(&expected).await,
        "install" => installer.install(&expected).await,
        "resume" => installer.resume(&expected).await,
        "disable" => installer.disable(&expected).await,
        "uninstall" => installer.uninstall(&expected).await,
        _ => return Err(USAGE.into()),
    }
    .map_err(|error| format!("Service action failed: {error}"))?;
    println!(
        "Service action {} completed; phase: {}",
        options.action, result.phase
    );
    if result.preserved_directory {
        println!("A directory was preserved because it could not be removed safely");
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
    fn args(values: &[&str]) -> Vec<OsString> {
        values.iter().map(OsString::from).collect()
    }
    const FP: &str = "ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff";
    #[test]
    fn no_arguments_and_help_do_not_select_an_operation() {
        assert!(parse(vec![]).unwrap().is_none());
        assert!(parse(args(&["--help"])).unwrap().is_none());
        assert!(parse(args(&["install"])).is_err());
        assert!(parse(args(&["unknown", "/state", "/payload"])).is_err());
    }
    #[test]
    fn explicit_action_and_absolute_paths_are_required() {
        let root = std::env::temp_dir();
        let parsed = parse(vec![
            OsString::from("inspect"),
            root.join("state").into_os_string(),
            root.join("payload").into_os_string(),
        ])
        .unwrap()
        .unwrap();
        assert_eq!(parsed.action, "inspect");
        assert!(parse(args(&["install", "relative", "/payload"])).is_err());
        assert!(
            parse(args(&[
                "install",
                "/state",
                "/payload",
                "--expected",
                "invalid"
            ]))
            .is_err()
        );
    }
    #[test]
    fn first_install_needs_explicit_identity_and_existing_records_must_agree() {
        let directory = tempfile::tempdir().unwrap();
        assert!(expected_fingerprint(directory.path(), None).is_err());
        assert_eq!(
            expected_fingerprint(directory.path(), Some(FP)).unwrap(),
            FP
        );
        std::fs::write(
            directory.path().join("wifi-session.json"),
            serde_json::to_vec(&serde_json::json!({"fingerprint":FP})).unwrap(),
        )
        .unwrap();
        assert_eq!(expected_fingerprint(directory.path(), None).unwrap(), FP);
        assert!(expected_fingerprint(directory.path(), Some(&"e".repeat(64))).is_err());
        std::fs::write(
            directory.path().join("persistent-install.json"),
            serde_json::to_vec(&serde_json::json!({"config":{"fingerprint":"e".repeat(64)}}))
                .unwrap(),
        )
        .unwrap();
        assert!(expected_fingerprint(directory.path(), None).is_err());
    }
}
