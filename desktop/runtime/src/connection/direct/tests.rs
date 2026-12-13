use super::*;

#[test]
fn direct_address_is_private_validated_and_scoped_to_one_pairing() {
    let dir = tempfile::tempdir().unwrap();
    let location = dir.path().join("recorder.json");
    let key = "ff".repeat(32);
    for bad in [
        "",
        "00:00:00:00:00:00",
        "FF:FF:FF:FF:FF:FF",
        "AB:11:22:33:44:55!",
        "AB:11:22:33:44:5",
        "hello",
        "11:22:33:44:GG:66",
    ] {
        assert!(store_peer(&location, &key, Some(bad), None).is_err());
    }
    store_peer(&location, &key, Some("ab:11:22:33:44:55"), None).unwrap();
    use std::os::unix::fs::PermissionsExt;
    assert_eq!(
        std::fs::metadata(&location).unwrap().permissions().mode() & 0o077,
        0
    );
    assert_eq!(
        load_peer(&location, &key).as_deref(),
        Some("AB:11:22:33:44:55")
    );
    assert_eq!(load_peer(&location, &"aa".repeat(32)), None);
    let status: e1_desktop_core::RecordingList = serde_json::from_str(r#"{"count":0,"local":0,"completed":0,"items":[],"bluetoothAddress":"AA:BB:CC:DD:EE:FF","battery":73}"#).unwrap();
    assert_eq!(status.battery, Some(73));
    assert!(!serde_json::to_string(&status).unwrap().contains("AA:BB"));
}

#[test]
fn automatic_link_never_retries_identity_errors_or_user_cancellation() {
    use e1_desktop_core::Error;
    assert!(may_fallback(&Error::Io(io::ErrorKind::TimedOut.into())));
    assert!(!may_fallback(&Error::Authentication));
    assert!(!may_fallback(&Error::Io(io::ErrorKind::Interrupted.into())));
    assert!(!may_fallback(&Error::Protocol("invalid TLS")));
    assert!(!may_fallback(&Error::Remote("busy".into())));
}

#[test]
fn fresh_usb_ip_is_only_a_private_hint_and_never_rewrites_pairing() {
    let dir = tempfile::tempdir().unwrap();
    let peer = dir.path().join("direct-peer.json");
    let original = dir.path().join("wifi-session.json");
    std::fs::write(&original, "keep me").unwrap();
    let key = "dc".repeat(32);
    let latest = "192.168.11.14".parse().unwrap();
    store_peer(&peer, &key, Some("ab:11:22:33:44:55"), Some(latest)).unwrap();
    assert_eq!(load_hint(&peer, &key), Some(latest));
    assert!(load_hint(&peer, "other").is_none());
    store_peer(&peer, &key, Some("ab:11:22:33:44:55"), None).unwrap();
    assert_eq!(load_hint(&peer, &key), Some(latest));
    store_peer(
        &peer,
        &key,
        Some("ab:11:22:33:44:55"),
        Some("1.1.1.1".parse().unwrap()),
    )
    .unwrap();
    assert_eq!(load_hint(&peer, &key), Some(latest));
    assert_eq!(std::fs::read_to_string(&original).unwrap(), "keep me");
}

#[test]
fn a_recent_authenticated_bluetooth_route_is_reused_for_the_next_transfer() {
    let link = (None, Duration::from_secs(7));
    assert!(prefer_direct(Preference::Auto, Some(link)));
    assert!(!prefer_direct(Preference::Wifi, Some(link)));
    assert!(!prefer_direct(Preference::Auto, None));
    assert!(!prefer_direct(
        Preference::Auto,
        Some((None, Duration::from_secs(30)))
    ));
    assert!(!prefer_direct(
        Preference::Auto,
        Some((Some("192.168.1.1:47437".parse().unwrap()), Duration::ZERO))
    ));
}

#[test]
fn automatic_input_prefers_a_direct_probe_even_after_reading_the_library_on_wifi() {
    use InputPath::*;
    let address = "192.0.2.7:41000".parse().unwrap();
    let wifi = Some((Some(address), Duration::from_secs(2)));
    let bluetooth = Some((None, Duration::from_secs(2)));
    assert_eq!(
        input_path(Preference::Auto, true, None, wifi),
        ProbeBluetooth
    );
    assert_eq!(
        input_path(Preference::Auto, true, bluetooth, wifi),
        Bluetooth
    );
    assert_eq!(
        input_path(Preference::Auto, true, None, bluetooth),
        Bluetooth
    );
    assert_eq!(
        input_path(Preference::Wifi, true, None, wifi),
        Wifi(address)
    );
    assert_eq!(
        input_path(Preference::Auto, false, None, wifi),
        Wifi(address)
    );
    assert_eq!(input_path(Preference::Auto, false, None, None), ProbeWifi);
    // A recent fallback avoids repeated Bluetooth waits until the next probe.
    assert_eq!(
        input_path(Preference::Auto, true, wifi, wifi),
        Wifi(address)
    );
    assert_eq!(
        input_path(
            Preference::Auto,
            true,
            Some((Some(address), Duration::from_secs(30))),
            wifi
        ),
        ProbeBluetooth
    );
}

#[test]
fn an_input_route_does_not_replace_the_library_route_or_cross_pairings() {
    let routes = Routes {
        preference: Preference::Auto,
        verified: Some((
            "test".to_owned(),
            Some("192.0.2.7:41000".parse().unwrap()),
            Instant::now(),
        )),
        input: Some(("test".to_owned(), None, Instant::now())),
    };
    assert_eq!(routes.current("test", false), Some("wifi"));
    assert_eq!(routes.current("test", true), Some("bluetooth"));
    assert_eq!(routes.current("another", true), None);
    assert_eq!(routes.current("another", false), None);
}

#[test]
fn a_previous_fallback_cannot_label_a_new_bluetooth_session_as_wifi() {
    let mut state = Routes {
        preference: Preference::Auto,
        verified: Some(("test".to_owned(), None, Instant::now())),
        input: Some((
            "test".to_owned(),
            Some("192.0.2.7:41000".parse().unwrap()),
            Instant::now() - Duration::from_secs(45),
        )),
    };
    // The displayed transport of an ongoing session must not change with age.
    assert_eq!(state.current("test", true), Some("wifi"));
    let path = state.next_input("test", true);
    assert_eq!(path, InputPath::Bluetooth);
    assert_eq!(state.current("test", true), Some("bluetooth"));
}

#[test]
fn usb_wifi_hint_is_saved_without_a_bluetooth_address_and_scoped() {
    let dir = tempfile::tempdir().unwrap();
    let peer = dir.path().join("direct-peer.json");
    let first = "aa".repeat(32);
    let second = "bb".repeat(32);
    let host = "192.168.11.98".parse().unwrap();
    store_peer(&peer, &first, None, Some(host)).unwrap();
    assert_eq!(load_hint(&peer, &first), Some(host));
    assert_eq!(load_peer(&peer, &first), None);
    assert_eq!(load_hint(&peer, &second), None);

    store_peer(&peer, &first, Some("ab:11:22:33:44:55"), None).unwrap();
    let new_host = "192.168.11.99".parse().unwrap();
    store_peer(&peer, &first, Some("unknown"), Some(new_host)).unwrap();
    assert_eq!(load_hint(&peer, &first), Some(new_host));
    assert_eq!(
        load_peer(&peer, &first).as_deref(),
        Some("AB:11:22:33:44:55")
    );

    store_peer(&peer, &second, None, Some(host)).unwrap();
    assert_eq!(load_hint(&peer, &second), Some(host));
    assert_eq!(load_peer(&peer, &second), None);
    assert_eq!(load_hint(&peer, &first), None);
}

#[test]
fn a_new_usb_wifi_hint_invalidates_the_previous_wifi_route_only() {
    let old = "192.168.11.98:47437".parse().unwrap();
    let updated = "192.168.11.99".parse().unwrap();
    let key = "pairing";
    let at = Instant::now();
    let wifi = (key.into(), Some(old), at);
    let bluetooth = (key.into(), None, at);
    let mut routes = Routes {
        preference: Preference::Auto,
        verified: Some(wifi.clone()),
        input: Some(bluetooth.clone()),
    };
    routes.updated_usb_host("other", updated);
    assert_eq!(routes.verified, Some(wifi));
    routes.updated_usb_host(key, updated);
    assert_eq!(routes.verified, None);
    assert_eq!(routes.input, Some(bluetooth));
}

#[test]
fn a_failed_file_refresh_does_not_relabel_the_microphone_route() {
    let mut routes = Routes {
        preference: Preference::Auto,
        verified: Some((
            "test".to_owned(),
            Some("192.0.2.7:41000".parse().unwrap()),
            Instant::now(),
        )),
        input: Some(("test".to_owned(), None, Instant::now())),
    };
    routes.invalidated_file("another");
    assert_eq!(routes.current("test", false), Some("wifi"));
    routes.invalidated_file("test");
    assert_eq!(routes.current("test", false), None);
    assert_eq!(routes.current("test", true), Some("bluetooth"));
}
