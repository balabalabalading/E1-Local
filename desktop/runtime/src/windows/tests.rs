use super::*;
use std::sync::Arc;

#[test]
fn reading_status_does_not_start_monitoring_or_request_access() {
    let status = dispatch(br#"{"action":"status"}"#).unwrap();
    assert_eq!(status["abi"], 1);
    assert_eq!(status["busy"], false);
    assert_eq!(status["capabilities"], serde_json::json!(["diagnose"]));
}

#[test]
fn legacy_or_missing_pairings_never_start_a_network_operation() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("session");
    let cancel = || panic!("unexpected network operation");
    assert!(matches!(
        connection::diagnose_wifi(&path, &cancel),
        Wifi::Unpaired
    ));
    let legacy = serde_json::json!({"host":"192.168.1.7","port":47437,"token":"ab".repeat(32),"protocolVersion":2});
    std::fs::write(&path, legacy.to_string()).unwrap();
    assert!(matches!(
        connection::diagnose_wifi(&path, &cancel),
        Wifi::Invalid
    ));
}

#[test]
fn read_only_requests_reject_unrecognized_parameters_and_mutations() {
    for json in [
        r#"{"action":"micStart"}"#,
        r#"{"action":"keysOn"}"#,
        r#"{"action":"usbApply","confirmed":true}"#,
        r#"{"action":"trashRecording"}"#,
        r#"{"action":"diagnose","record":true}"#,
        r#"{"action":"diagnose","path":"secret"}"#,
        r#"{"action":"status","action":"diagnose"}"#,
    ] {
        assert!(serde_json::from_str::<Request>(json).is_err(), "{json}");
    }
}

#[test]
fn reports_are_closed_and_do_not_serialize_identifiers_or_preferences() {
    let report = report(
        AdbStatus::AuthorizationRequired,
        Wifi::Unpaired,
        Render::Missing,
        Capture::Found,
        1700,
    );
    assert_eq!(
        report,
        serde_json::json!({
            "abi":1, "adb":"authorization-required", "wifi":"unpaired",
            "render":"missing", "capture":"found", "elapsedMs":1700
        })
    );
    let device = e1_audio::OutputDevice {
        id: "sensitive-system-id".into(),
        name: "CABLE Input (VB-Audio Virtual Cable)".into(),
        format: None,
    };
    assert!(matches!(classify(&[device]), Render::Unsupported));
    assert!(matches!(classify(&[]), Render::Missing));
    assert_eq!(serde_json::to_value(Capture::Missing).unwrap(), "missing");
}

#[test]
fn capture_endpoint_is_not_playback_or_a_similarly_named_device() {
    assert!(cable_endpoint(
        "CABLE Output (VB-Audio Virtual Cable)",
        "cable output"
    ));
    assert!(!cable_endpoint(
        "CABLE Input (VB-Audio Virtual Cable)",
        "cable output"
    ));
    assert!(!cable_endpoint("CABLE Output Monitor", "cable output"));
}

#[test]
fn busy_or_closed_runtime_cannot_probe() {
    let gate = Arc::new(OperationGate::default());
    let lease = gate.acquire("usb").unwrap();
    assert!(run(&gate, Request::Diagnose {}, |_| panic!()).is_err());
    drop(lease);
    let result = run(&gate, Request::Diagnose {}, |_| {
        assert!(gate.acquire("usb").is_err());
        serde_json::json!({"abi":1})
    });
    assert!(result.is_ok());
    gate.close();
    assert!(run(&gate, Request::Diagnose {}, |_| panic!()).is_err());
}
