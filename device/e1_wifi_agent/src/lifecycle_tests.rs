use super::*;

fn fixture() -> (PathBuf, Config) {
    let base = tempfile::tempdir().unwrap().keep();
    let root = base.join(".e1-local-agent-0123456789abcdef");
    fs::create_dir_all(&root).unwrap();
    let config = Config {
        bind: "127.0.0.1:0".into(),
        token_file: root.join("token"),
        database: root.join("database"),
        recording_root: root.clone(),
        arecord: "/usr/bin/true".into(),
        mic_device: "unused".into(),
        lifecycle: Lifecycle::Temporary,
        interface: None,
        transport: TransportMode::LegacyV2,
        tls_cert: None,
        tls_key: None,
    };
    (base, config)
}
fn state() -> State {
    State::new()
}
#[test]
fn persistent_stop_disables_supervisor_without_deleting_installation() {
    let (base, mut config) = fixture();
    config.lifecycle = Lifecycle::Persistent;
    let root = config.token_file.parent().unwrap();
    for name in [
        "token",
        "enabled",
        "supervisor.sh",
        "install.json",
        "agent.log",
        "pid",
    ] {
        fs::write(root.join(name), b"owned").unwrap();
    }
    let state = state();
    request_stop(&config, &state).unwrap();
    cleanup_agent_files(&config);
    assert!(!root.join("enabled").exists());
    for name in ["token", "supervisor.sh", "install.json", "agent.log", "pid"] {
        assert!(root.join(name).exists(), "removed {name}");
    }
    assert!(!state.running.load(Ordering::Acquire));
    fs::remove_dir_all(base).unwrap();
}
#[test]
fn temporary_stop_retains_cleanup_behavior() {
    let (base, config) = fixture();
    let root = config.token_file.parent().unwrap();
    for name in ["token", "agent.log", "pid"] {
        fs::write(root.join(name), b"temporary").unwrap();
    }
    request_stop(&config, &state()).unwrap();
    cleanup_agent_files(&config);
    assert!(!root.exists());
    fs::remove_dir_all(base).unwrap();
}
#[test]
fn persistent_mode_requires_enabled_marker() {
    let (base, mut config) = fixture();
    config.lifecycle = Lifecycle::Persistent;
    assert!(validate_lifecycle(&config).is_err());
    fs::write(
        config.token_file.parent().unwrap().join("enabled"),
        b"enabled",
    )
    .unwrap();
    assert!(validate_lifecycle(&config).is_ok());
    fs::remove_dir_all(base).unwrap();
}
#[test]
fn interface_option_is_wlan0_only_and_requires_wildcard_fixed_port() {
    let (base, mut config) = fixture();
    config.interface = Some("eth0".into());
    assert!(validate_interface_config(&config).is_err());
    config.interface = Some("wlan0".into());
    assert!(validate_interface_config(&config).is_err());
    config.bind = "0.0.0.0:47437".into();
    assert!(validate_interface_config(&config).is_ok());
    config.bind = "0.0.0.0:12".into();
    assert!(validate_interface_config(&config).is_err());
    fs::remove_dir_all(base).unwrap();
}
#[test]
fn explicit_stop_failure_keeps_service_running() {
    let (base, mut config) = fixture();
    config.lifecycle = Lifecycle::Persistent;
    let root = config.token_file.parent().unwrap();
    fs::create_dir(root.join("enabled")).unwrap();
    let state = state();
    assert!(request_stop(&config, &state).is_err());
    assert!(state.running.load(Ordering::Acquire));
    fs::remove_dir_all(base).unwrap();
}

#[test]
fn capture_guard_reaps_child_and_resets_state_on_early_return() {
    let state = state();
    let child = Command::new("/bin/sleep").arg("30").spawn().unwrap();
    let pid = child.id();
    state.mic_pid.store(pid as i32, Ordering::Release);
    state.mic_running.store(true, Ordering::Release);
    {
        let _capture = CaptureGuard {
            child,
            state: &state,
        };
    }
    assert_eq!(state.mic_pid.load(Ordering::Acquire), 0);
    assert!(!state.mic_running.load(Ordering::Acquire));
    #[cfg(unix)]
    assert_eq!(unsafe { kill(pid as i32, 0) }, -1);
}
