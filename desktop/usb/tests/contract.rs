use e1_usb::{CheckedCommand, DeviceDescriptor, Error, fingerprint, select_e1};
use std::process::Command;

fn device(serial: &str, vendor: u16, product: u16) -> DeviceDescriptor {
    DeviceDescriptor {
        serial: serial.into(),
        vendor_id: vendor,
        product_id: product,
    }
}

#[test]
fn explicit_selection_never_accepts_another_device_type() {
    let other = device("other", 0x18d1, 0x4ee7);
    assert!(matches!(
        select_e1(&[other], Some("other")),
        Err(Error::WrongDevice)
    ));
}

#[test]
fn zero_one_and_multiple_e1_require_unambiguous_selection() {
    assert!(matches!(select_e1(&[], None), Err(Error::NoDevice)));
    let one = device("one", 0x2207, 0x0011);
    let two = device("two", 0x2207, 0x0011);
    assert_eq!(select_e1(std::slice::from_ref(&one), None).unwrap(), one);
    assert!(matches!(
        select_e1(&[one.clone(), two.clone()], None),
        Err(Error::MultipleDevices)
    ));
    assert_eq!(select_e1(&[one, two.clone()], Some("two")).unwrap(), two);
}

#[test]
fn fingerprint_matches_existing_pairing_contract() {
    use sha2::{Digest, Sha256};
    let expected = format!("{:x}", Sha256::digest(b"SogouE1\0sample"));
    assert_eq!(fingerprint("sample"), expected);
}

#[cfg(unix)]
#[test]
fn real_shell_failure_cannot_be_hidden_by_later_success() {
    let checked = CheckedCommand::new("false; printf should_not_run").unwrap();
    let result = Command::new("/bin/sh")
        .arg("-c")
        .arg(checked.script())
        .output()
        .unwrap();
    assert!(!result.status.success());
    assert!(matches!(
        checked.parse_output(&result.stdout),
        Err(Error::RemoteFailure)
    ));
    assert!(!String::from_utf8_lossy(&result.stdout).contains("should_not_run"));
}

#[cfg(unix)]
#[test]
fn checked_shell_preserves_quotes_and_does_not_expand_outer_command() {
    let checked =
        CheckedCommand::new("printf '%s' 'quote '\"'\"' $HOME $(false) `false`'").unwrap();
    let result = Command::new("/bin/sh")
        .arg("-c")
        .arg(checked.script())
        .output()
        .unwrap();
    assert!(result.status.success());
    assert_eq!(
        checked.parse_output(&result.stdout).unwrap(),
        b"quote ' $HOME $(false) `false`"
    );
    assert!(checked.parse_output(b"pretend success\n").is_err());
}

#[test]
fn shell_command_rejects_nul() {
    assert!(CheckedCommand::new("echo\0bad").is_err());
}
