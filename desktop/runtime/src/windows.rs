//! Only implemented capabilities are reachable through the Windows ABI.
use crate::{connection, operation::OperationGate, usb_setup::AdbStatus};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

const ABI: u32 = 1;

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "camelCase", deny_unknown_fields)]
enum Request {
    Status {},
    Diagnose {},
    SuspendInputs {},
    ResumeInputs {},
    Shutdown {},
}

#[derive(Serialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum Wifi {
    Connected,
    Unpaired,
    Invalid,
    Rejected,
    Unreachable,
    Unavailable,
}

#[derive(Serialize)]
#[serde(rename_all = "kebab-case")]
enum Render {
    Missing,
    Found,
    Unsupported,
    Unavailable,
}

#[derive(Serialize)]
#[serde(rename_all = "kebab-case")]
enum Capture {
    Missing,
    Found,
    Unavailable,
}

fn cable_endpoint(name: &str, expected: &str) -> bool {
    let label = name.trim().to_ascii_lowercase();
    label == expected
        || label
            .strip_prefix(expected)
            .is_some_and(|s| s.starts_with(" ("))
}

fn classify(devices: &[e1_audio::OutputDevice]) -> Render {
    let mut result = Render::Missing;
    for device in devices {
        // Report a matching playback endpoint only. This cannot establish
        // that the corresponding capture device is being read.
        if cable_endpoint(&device.name, "cable input") {
            if device.format.is_some() {
                return Render::Found;
            }
            result = Render::Unsupported;
        }
    }
    result
}

fn report(adb: AdbStatus, wifi: Wifi, render: Render, capture: Capture, elapsed: u32) -> Value {
    json!({"abi":ABI, "adb":adb, "wifi":wifi, "render":render, "capture":capture, "elapsedMs":elapsed})
}

#[cfg(windows)]
fn local_file(path: &std::path::Path) -> bool {
    use std::os::windows::fs::MetadataExt;
    // Never follow a junction or symlink in the local E1 directory.
    let regular = |p: &std::path::Path, dir| match p.symlink_metadata() {
        Ok(m) => m.file_attributes() & 0x400 == 0 && if dir { m.is_dir() } else { m.is_file() },
        Err(e) => e.kind() == std::io::ErrorKind::NotFound,
    };
    path.parent().is_some_and(|dir| regular(dir, true)) && regular(path, false)
}

#[cfg(not(windows))]
fn local_file(_: &std::path::Path) -> bool {
    true
}

fn probe(gate: &OperationGate) -> Value {
    let start = Instant::now();
    let path = connection::default_pairing_path();
    let key = path.as_ref().map(|p| p.with_file_name("adbkey"));
    let adb = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt
            .block_on(e1_usb::probe_e1(
                key.as_deref().filter(|p| local_file(p)),
                Duration::from_secs(3),
            ))
            .into(),
        Err(_) => AdbStatus::Unavailable,
    };
    let wifi = match path.as_deref() {
        Some(p) if !gate.closing() && local_file(p) => {
            connection::diagnose_wifi(p, &|| gate.closing())
        }
        _ => Wifi::Unavailable,
    };
    let render = if gate.closing() {
        Render::Unavailable
    } else {
        e1_audio::enumerate_output_devices()
            .map(|devices| classify(&devices))
            .unwrap_or(Render::Unavailable)
    };
    #[cfg(windows)]
    let capture = if gate.closing() {
        Capture::Unavailable
    } else {
        match e1_audio::matching_capture_endpoint(|name| cable_endpoint(name, "cable output")) {
            Ok(true) => Capture::Found,
            Ok(false) => Capture::Missing,
            Err(_) => Capture::Unavailable,
        }
    };
    #[cfg(not(windows))]
    let capture = Capture::Unavailable;
    report(
        adb,
        wifi,
        render,
        capture,
        start.elapsed().as_millis().min(u32::MAX as u128) as u32,
    )
}

fn run(
    gate: &Arc<OperationGate>,
    request: Request,
    diagnose: impl FnOnce(&OperationGate) -> Value,
) -> Result<Value, String> {
    match request {
        Request::Status {} => {}
        Request::Diagnose {} => {
            let lease = gate.acquire("diagnostics")?;
            #[cfg(windows)]
            crate::input_changed();
            let report = diagnose(gate);
            drop(lease);
            #[cfg(windows)]
            crate::input_changed();
            return Ok(report);
        }
        Request::SuspendInputs {} => gate.suspend_inputs(true),
        Request::ResumeInputs {} => gate.suspend_inputs(false),
        Request::Shutdown {} => gate.close(),
    }
    Ok(json!({
        "abi":ABI, "capabilities":["diagnose"], "busy":gate.busy(),
        "inputsBlocked":gate.inputs_blocked(), "closing":gate.closing()
    }))
}

pub(crate) fn dispatch(bytes: &[u8]) -> Result<Value, String> {
    static GATE: OnceLock<Arc<OperationGate>> = OnceLock::new();
    let request: Request = serde_json::from_slice(bytes).map_err(|_| "请求参数无效。")?;
    run(GATE.get_or_init(Default::default), request, probe)
}

#[cfg(test)]
mod tests;
