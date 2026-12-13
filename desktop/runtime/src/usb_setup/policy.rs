//! USB action policy, independent of hardware and installation implementation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Mode {
    Unverified,
    TlsFresh,
    LegacyV2,
    TlsMigration,
}
impl Mode {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Unverified => "unverified",
            Self::TlsFresh => "tls-fresh",
            Self::LegacyV2 => "legacy-v2",
            Self::TlsMigration => "tls-migration",
        }
    }
}
pub(crate) fn allowed(
    mode: Mode,
    phase: &str,
    rollback_legacy_available: bool,
) -> Vec<&'static str> {
    if matches!(mode, Mode::TlsFresh | Mode::TlsMigration) {
        if phase == "update-pending" {
            return vec!["recover-agent"];
        }
        if phase == "update-available" {
            let mut installed = allowed(mode, "installed", rollback_legacy_available);
            installed.insert(0, "update-agent");
            return installed;
        }
    }
    match mode {
        Mode::Unverified => vec![],
        Mode::LegacyV2 => match phase {
            "installed" => vec!["upgrade-tls", "resume", "disable", "uninstall"],
            "disabled" | "recovery-needed" => vec!["resume", "uninstall"],
            "planned" | "hook-installed" | "uninstalling" => vec!["uninstall"],
            _ => vec![],
        },
        Mode::TlsFresh => match phase {
            "not-installed" => vec!["install"],
            "installed" => vec!["resume", "disable", "cleanup-tls"],
            "planned" | "staged" | "hook-installed" | "disabled" | "recovery-needed" => {
                vec!["resume", "cleanup-tls"]
            }
            "rolling-back" => vec!["cleanup-tls"],
            _ => vec![],
        },
        Mode::TlsMigration => {
            let mut result = match phase {
                "installed" => vec!["resume", "disable"],
                "planned" | "staged" | "hook-installed" | "disabled" | "recovery-needed" => {
                    vec!["resume"]
                }
                "rolling-back" => vec![],
                _ => return vec![],
            };
            if rollback_legacy_available {
                result.push("rollback-legacy");
            }
            result
        }
    }
}
pub(crate) fn allowed_with_recovery(
    mode: Mode,
    phase: &str,
    rollback_legacy_available: bool,
    recovery_only: bool,
) -> Vec<&'static str> {
    let mut actions = allowed(mode, phase, rollback_legacy_available);
    if recovery_only {
        actions.retain(|action| *action == "rollback-legacy");
    }
    actions
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn new_install_and_transaction_origins_have_distinct_explicit_actions() {
        assert_eq!(
            allowed(Mode::TlsFresh, "not-installed", false),
            vec!["install"]
        );
        assert_eq!(
            allowed(Mode::LegacyV2, "installed", false),
            vec!["upgrade-tls", "resume", "disable", "uninstall"]
        );
        assert_eq!(
            allowed(Mode::TlsFresh, "installed", false),
            vec!["resume", "disable", "cleanup-tls"]
        );
        assert_eq!(
            allowed(Mode::TlsMigration, "installed", true),
            vec!["resume", "disable", "rollback-legacy"]
        );
        assert_eq!(
            allowed(Mode::TlsMigration, "disabled", false),
            vec!["resume"]
        );
    }
    #[test]
    fn partial_unknown_and_rollback_states_never_cross_cleanup_boundaries() {
        assert_eq!(allowed(Mode::LegacyV2, "planned", false), vec!["uninstall"]);
        assert_eq!(
            allowed(Mode::LegacyV2, "uninstalling", false),
            vec!["uninstall"]
        );
        assert_eq!(
            allowed(Mode::TlsFresh, "rolling-back", false),
            vec!["cleanup-tls"]
        );
        assert_eq!(
            allowed(Mode::TlsMigration, "rolling-back", true),
            vec!["rollback-legacy"]
        );
        assert!(allowed(Mode::TlsMigration, "rolling-back", false).is_empty());
        assert_eq!(
            allowed_with_recovery(Mode::TlsMigration, "planned", true, true),
            vec!["rollback-legacy"]
        );
        assert!(allowed_with_recovery(Mode::TlsFresh, "planned", false, true).is_empty());
        assert!(allowed(Mode::Unverified, "installed", true).is_empty());
        for mode in [Mode::TlsFresh, Mode::LegacyV2, Mode::TlsMigration] {
            assert!(allowed(mode, "unknown", true).is_empty());
        }
    }
}
