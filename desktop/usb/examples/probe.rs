//! Explicit, read-only hardware acceptance probe. Never run by the test suite.
use e1_usb::{Error, UsbSession, enumerate, select_e1};
use std::{env, path::PathBuf, process::ExitCode, time::Duration};

async fn run() -> Result<(), &'static str> {
    let mut args = env::args_os().skip(1);
    let private_key = PathBuf::from(
        args.next()
            .ok_or("Usage: probe <explicit-existing-adb-private-key-path>")?,
    );
    if args.next().is_some() {
        return Err("Usage: probe <explicit-existing-adb-private-key-path>");
    }
    // connect() reads this exact existing path; the probe never initializes keys.
    let devices = enumerate(Duration::from_secs(10))
        .await
        .map_err(|_| "E1 USB enumeration failed")?;
    println!("Matching E1 USB devices: {}", devices.len());
    let selected =
        select_e1(&devices, None).map_err(|_| "Exactly one E1 with a usable serial is required")?;
    let session = UsbSession::connect(&selected, &private_key, Duration::from_secs(15))
        .await
        .map_err(|_| "E1 USB connection or existing-key authorization failed")?;
    let output = session
        .shell_checked("printf E1_USB_OK", Duration::from_secs(10))
        .await
        .map_err(|_| "Read-only USB success-marker check failed")?;
    if output != b"E1_USB_OK" {
        return Err("Read-only USB command returned unexpected bytes");
    }
    println!("Existing-key connection and checked shell: passed");
    match session
        .shell_checked("false; printf MUST_NOT_PASS", Duration::from_secs(10))
        .await
    {
        Err(Error::RemoteFailure) => {
            println!("Expected remote command failure: correctly rejected");
        }
        Ok(_) => return Err("Remote failure was incorrectly reported as success"),
        Err(_) => return Err("Failure check ended with an unexpected transport error"),
    }
    session.close();
    Ok(())
}

#[tokio::main]
async fn main() -> ExitCode {
    match run().await {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            // Static messages only: never print serials, keys, command output,
            // or backend errors that could contain device identifiers.
            eprintln!("USB probe failed: {message}");
            ExitCode::FAILURE
        }
    }
}
