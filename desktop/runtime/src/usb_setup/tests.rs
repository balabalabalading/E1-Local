use super::policy::allowed;
use super::*;

#[test]
fn install_requires_a_prepared_plan_and_explicit_confirmation() {
    let directory = tempfile::tempdir().unwrap();
    let manager = UsbManager::new(
        Arc::new(OperationGate::default()),
        Some(directory.path().to_path_buf()),
    );
    assert!(manager.begin_action("install", "unknown", true).is_err());
    let request = manager.begin_prepare().unwrap();
    manager.prepared(
        "ab".repeat(32),
        "planned".into(),
        Mode::TlsMigration,
        true,
        true,
    );
    let recovery = manager.snapshot();
    assert!(recovery.recovery_only);
    assert_eq!(recovery.allowed_actions, vec!["rollback-legacy"]);
    assert!(manager
        .begin_action("resume", recovery.confirmation_id.as_ref().unwrap(), true)
        .is_err());
    manager.prepared(
        "ab".repeat(32),
        "not-installed".into(),
        Mode::TlsFresh,
        false,
        false,
    );
    drop(request);
    let id = manager.snapshot().confirmation_id.unwrap();
    assert!(manager.begin_action("install", &id, false).is_err());
    assert!(manager.begin_action("install", "wrong", true).is_err());
    assert!(manager.begin_action("install", &id, true).is_ok());
}

#[test]
fn no_usb_and_authorization_timeout_display_recoverable_errors_without_secrets() {
    let directory = tempfile::tempdir().unwrap();
    let manager = UsbManager::new(
        Arc::new(OperationGate::default()),
        Some(directory.path().to_path_buf()),
    );
    for error in [e1_usb::Error::NoDevice, e1_usb::Error::Timeout] {
        let request = manager.begin_prepare().unwrap();
        manager.failed(usb_error(error), false);
        drop(request);
        let snapshot = manager.snapshot();
        assert!(!snapshot.active);
        assert_eq!(snapshot.state, "failed");
        assert!(snapshot.confirmation_id.is_none());
        let json = serde_json::to_string(&snapshot).unwrap();
        assert!(!json.contains("adbkey"));
        let value: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert!(value.get("token").is_none());
        assert!(value.get("key").is_none());
    }
}

#[test]
fn health_failure_keeps_recovery_explanation_instead_of_success() {
    let (message, recovery) = service_error(e1_service::Error::RecoveryNeeded);
    assert!(recovery);
    assert!(message.contains("恢复"));
    assert!(message.contains("USB"));
    let (message, recovery) = service_error(e1_service::Error::RollbackIncomplete);
    assert!(recovery);
    assert!(message.contains("记录"));
}

#[test]
fn status_does_not_initialize_keys_and_interruption_marker_survives_restart() {
    let directory = tempfile::tempdir().unwrap();
    let gate = Arc::new(OperationGate::default());
    let manager = UsbManager::new(gate.clone(), Some(directory.path().to_path_buf()));
    assert!(!manager.snapshot().active);
    assert!(!directory.path().join("adbkey").exists());
    write_marker(
        directory.path(),
        Action::Install,
        &"ab".repeat(32),
        Mode::TlsFresh,
        "not-installed",
    )
    .unwrap();
    let reopened = UsbManager::new(gate, Some(directory.path().to_path_buf()));
    assert!(reopened.snapshot().recovery_required);
    assert_eq!(reopened.snapshot().state, "needs-inspect");
    clear_marker(directory.path()).unwrap();
    assert!(!marker_path(directory.path()).exists());
}

#[test]
fn foreign_recovery_marker_is_preserved_and_refuses_new_transaction() {
    let directory = tempfile::tempdir().unwrap();
    let path = marker_path(directory.path());
    let content = br#"{"owner":"foreign","action":"install","fingerprint":"other"}"#;
    fs::write(&path, content).unwrap();
    assert!(write_marker(
        directory.path(),
        Action::Install,
        &"ab".repeat(32),
        Mode::TlsFresh,
        "not-installed"
    )
    .is_err());
    assert_eq!(fs::read(path).unwrap(), content);
}

#[test]
fn compiled_payload_and_interrupted_uninstall_plan_are_scoped() {
    assert!(TLS_AGENT.starts_with(b"\x7fELF"));
    assert!(!TLS_AGENT.windows(7).any(|bytes| bytes == b"/Users/"));
    assert!(trusted_tls_payloads().is_ok());
    assert_eq!(
        format!("{:x}", Sha256::digest(TLS_AGENT)),
        TLS_HELPER_SHA256
    );
    assert_eq!(
        allowed(Mode::LegacyV2, "uninstalling", false),
        vec!["uninstall"]
    );
    assert_eq!(allowed(Mode::LegacyV2, "planned", false), vec!["uninstall"]);
}

fn status(phase: &str) -> e1_service::InstallationStatus {
    e1_service::InstallationStatus {
        phase: phase.into(),
        host: None,
        remote_dir: None,
        preserved_directory: false,
    }
}
#[test]
fn mode_and_phase_changes_invalidate_confirmation_and_each_transaction_consumes_it() {
    let directory = tempfile::tempdir().unwrap();
    let manager = UsbManager::new(
        Arc::new(OperationGate::default()),
        Some(directory.path().into()),
    );
    manager.prepared(
        "ab".repeat(32),
        "installed".into(),
        Mode::LegacyV2,
        false,
        false,
    );
    let old = manager.snapshot().confirmation_id.unwrap();
    manager.prepared(
        "ab".repeat(32),
        "installed".into(),
        Mode::TlsMigration,
        true,
        false,
    );
    assert!(manager.begin_action("upgrade-tls", &old, true).is_err());
    let id = manager.snapshot().confirmation_id.unwrap();
    let request = manager.begin_action("rollback-legacy", &id, true).unwrap();
    assert!(manager.snapshot().confirmation_id.is_none());
    let changed = Inspection {
        mode: Mode::TlsMigration,
        status: status("disabled"),
        rollback_legacy_available: true,
        recovery_only: false,
    };
    assert!(manager.validate_request_plan(&request, &changed).is_err());
    manager.completed(
        status("legacy-restored"),
        Action::RollbackLegacy,
        Mode::LegacyV2,
    );
    assert!(manager.snapshot().confirmation_id.is_none());
    assert!(manager.snapshot().allowed_actions.is_empty());
    assert!(manager.begin_action("rollback-legacy", &id, true).is_err());
    drop(request);
}
#[test]
fn unknown_phase_and_exit_never_issue_or_use_a_mutation_ticket() {
    let directory = tempfile::tempdir().unwrap();
    let gate = Arc::new(OperationGate::default());
    let manager = UsbManager::new(gate.clone(), Some(directory.path().into()));
    manager.prepared(
        "ab".repeat(32),
        "unknown-phase".into(),
        Mode::TlsFresh,
        false,
        false,
    );
    assert!(manager.snapshot().confirmation_id.is_none());
    assert!(manager.snapshot().allowed_actions.is_empty());
    manager.prepared(
        "ab".repeat(32),
        "planned".into(),
        Mode::TlsMigration,
        true,
        true,
    );
    let recovery = manager.snapshot();
    assert!(recovery.recovery_only);
    assert_eq!(recovery.allowed_actions, vec!["rollback-legacy"]);
    assert!(manager
        .begin_action("resume", recovery.confirmation_id.as_ref().unwrap(), true)
        .is_err());
    manager.prepared(
        "ab".repeat(32),
        "not-installed".into(),
        Mode::TlsFresh,
        false,
        false,
    );
    let id = manager.snapshot().confirmation_id.unwrap();
    let request = manager.begin_action("install", &id, true).unwrap();
    gate.close();
    let current = Inspection {
        mode: Mode::TlsFresh,
        status: status("not-installed"),
        rollback_legacy_available: false,
        recovery_only: false,
    };
    assert!(manager.validate_request_plan(&request, &current).is_err());
    assert!(!marker_path(directory.path()).exists());
    drop(request);
    assert!(!gate.busy());
}
#[test]
fn usb_plan_and_import_still_contend_atomically_during_tls_actions() {
    let directory = tempfile::tempdir().unwrap();
    let gate = Arc::new(OperationGate::default());
    let manager = UsbManager::new(gate.clone(), Some(directory.path().into()));
    manager.prepared(
        "ab".repeat(32),
        "installed".into(),
        Mode::LegacyV2,
        false,
        false,
    );
    let id = manager.snapshot().confirmation_id.unwrap();
    let begin = Arc::new(std::sync::Barrier::new(3));
    let finish = Arc::new(std::sync::Barrier::new(3));
    let usb = {
        let manager = manager.clone();
        let begin = begin.clone();
        let finish = finish.clone();
        std::thread::spawn(move || {
            begin.wait();
            let held = manager.begin_action("upgrade-tls", &id, true);
            let won = held.is_ok();
            finish.wait();
            drop(held);
            won
        })
    };
    let import = {
        let gate = gate.clone();
        let begin = begin.clone();
        let finish = finish.clone();
        std::thread::spawn(move || {
            begin.wait();
            let held = gate.acquire("import");
            let won = held.is_ok();
            finish.wait();
            drop(held);
            won
        })
    };
    begin.wait();
    finish.wait();
    assert_eq!(usb.join().unwrap() as u8 + import.join().unwrap() as u8, 1);
    assert!(!gate.busy());
}

#[test]
fn agent_updates_require_same_inspected_tls_plan_and_recovery_excludes_normal_actions() {
    for mode in [Mode::TlsFresh, Mode::TlsMigration] {
        let manager = UsbManager::new(Arc::new(OperationGate::default()), None);
        manager.prepared(
            "12".repeat(32),
            "update-available".into(),
            mode,
            false,
            false,
        );
        let status = manager.snapshot();
        assert!(status.allowed_actions.contains(&"update-agent"));
        let id = status.confirmation_id.unwrap();
        assert!(manager.begin_action("update-agent", &id, false).is_err());
        manager.prepared("12".repeat(32), "update-pending".into(), mode, false, false);
        let pending = manager.snapshot();
        assert_eq!(pending.allowed_actions, vec!["recover-agent"]);
        assert!(manager.begin_action("update-agent", &id, true).is_err());
        assert!(manager
            .begin_action("recover-agent", &pending.confirmation_id.unwrap(), true)
            .is_ok());
    }
    assert!(
        !allowed_with_recovery(Mode::LegacyV2, "installed", false, false).contains(&"update-agent")
    );
}

#[test]
fn usb_probe_has_its_own_feedback_and_does_not_create_a_plan_or_key() {
    let directory = tempfile::tempdir().unwrap();
    let manager = UsbManager::new(
        Arc::new(OperationGate::default()),
        Some(directory.path().into()),
    );
    let initial = serde_json::to_value(manager.snapshot()).unwrap();
    assert_eq!(initial["adbStatus"], "unchecked");

    let probe = manager.begin_probe().unwrap();
    let checking = serde_json::to_value(manager.snapshot()).unwrap();
    assert_eq!(checking["adbStatus"], "checking");
    assert_eq!(checking["active"], true);
    assert_eq!(checking["state"], "idle");
    assert!(manager.begin_prepare().is_err());

    manager.probe_finished(AdbStatus::NotDetected);
    drop(probe);
    let checked = serde_json::to_value(manager.snapshot()).unwrap();
    assert_eq!(checked["adbStatus"], "not-detected");
    assert!(checked["adbMessage"].as_str().unwrap().contains("数据线"));
    assert_eq!(checked["active"], false);
    assert_eq!(checked["state"], "idle");
    assert!(checked["confirmationId"].is_null());
    assert!(checked["allowedActions"].as_array().unwrap().is_empty());
    assert!(!directory.path().join("adbkey").exists());

    let retry = manager.begin_probe().unwrap();
    manager.probe_finished(AdbStatus::AuthorizationRequired);
    drop(retry);
    let checked = serde_json::to_value(manager.snapshot()).unwrap();
    assert_eq!(checked["adbStatus"], "authorization-required");
    assert_eq!(checked["active"], false);
    assert!(!directory.path().join("adbkey").exists());
}

#[test]
fn usb_probe_cannot_interrupt_a_transaction_or_replace_its_plan() {
    let directory = tempfile::tempdir().unwrap();
    let manager = UsbManager::new(
        Arc::new(OperationGate::default()),
        Some(directory.path().into()),
    );
    let preparation = manager.begin_prepare().unwrap();
    manager.prepared(
        "ab".repeat(32),
        "not-installed".into(),
        Mode::TlsFresh,
        false,
        false,
    );
    drop(preparation);
    let plan = manager.snapshot();

    let probe = manager.begin_probe().unwrap();
    manager.probe_finished(AdbStatus::Connected);
    drop(probe);
    let checked = manager.snapshot();
    assert_eq!(checked.confirmation_id, plan.confirmation_id);
    assert_eq!(checked.service_phase, plan.service_phase);
    assert_eq!(checked.allowed_actions, plan.allowed_actions);

    let change = manager
        .begin_action("install", checked.confirmation_id.as_deref().unwrap(), true)
        .unwrap();
    manager.transaction_started();
    assert!(manager.begin_probe().is_err());
    let installing = manager.snapshot();
    assert!(installing.active);
    assert!(installing.transaction_started);
    assert!(installing.recovery_required);
    drop(change);
}
