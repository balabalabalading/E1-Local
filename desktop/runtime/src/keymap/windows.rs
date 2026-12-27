//! Virtual-key codes are deliberately separate from Mac key codes. Only
//! chords confirmed in the Windows editor reach the shared press machine.
use super::{Action, Settings, Shortcut};
use serde::Deserialize;
use std::collections::BTreeSet;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Profile {
    toggle: Shortcut,
    stop: Shortcut,
    hold: Shortcut,
    volume_up: Option<Shortcut>,
    volume_down: Option<Shortcut>,
}

fn group(key: u16) -> Option<u8> {
    match key {
        0xa0 | 0xa1 => Some(1), // Shift
        0xa2 | 0xa3 => Some(2), // Control
        0xa4 | 0xa5 => Some(4), // Alt
        _ => None,
    }
}

impl Profile {
    pub(crate) fn settings(self) -> Result<Settings, String> {
        let mut settings = Settings::default();
        let mut used = BTreeSet::new();
        for (code, shortcut) in [
            (2, Some(self.hold)),
            (3, Some(self.stop)),
            (4, Some(self.toggle)),
            (5, self.volume_up),
            (6, self.volume_down),
        ] {
            let Some(shortcut) = shortcut else { continue };
            let mut mask = 0u8;
            for &key in &shortcut.modifiers {
                let bit = group(key).ok_or("不支持的修饰键。")?;
                if mask & bit != 0 {
                    return Err("同一类修饰键只能选择一次。".into());
                }
                mask |= bit;
            }
            let key = shortcut.key;
            let valid = matches!(key, 0x70..=0x7b)
                || if mask == 0 {
                    key == 13 || group(key).is_some()
                } else {
                    matches!(key, 0x20 | 0x30..=0x39 | 0x41..=0x5a)
                };
            if !valid {
                return Err(
                    "请选择回车、修饰键、F1 至 F12，或用修饰键搭配字母、数字、空格。".into(),
                );
            }
            if !used.insert((key, mask)) {
                return Err("不同实体按键需要不同的快捷键。".into());
            }
            settings.bindings.insert(code, Action::Shortcut);
            settings.shortcuts.insert(code, shortcut);
        }
        Ok(settings)
    }
}

#[cfg(windows)]
pub(super) fn emit(key: u16, down: bool, _: u64) -> bool {
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::*;
    // Never release a key the user was already holding. Shared keys owned
    // by another E1 button are filtered before reaching this callback.
    if down && unsafe { GetAsyncKeyState(i32::from(key)) } < 0 {
        return false;
    }
    let mut flags = if down { 0 } else { KEYEVENTF_KEYUP };
    if matches!(key, VK_RCONTROL | VK_RMENU) {
        flags |= KEYEVENTF_EXTENDEDKEY;
    }
    let mut input = INPUT::default();
    input.r#type = INPUT_KEYBOARD;
    input.Anonymous.ki = KEYBDINPUT {
        wVk: key,
        dwFlags: flags,
        ..Default::default()
    };
    // SAFETY: one correctly sized keyboard INPUT, borrowed only for this call.
    unsafe { SendInput(1, &input, std::mem::size_of::<INPUT>() as i32) == 1 }
}

#[cfg(test)]
mod tests {
    use super::super::voice_shortcuts::Mapping;
    use super::*;

    fn profile() -> Profile {
        serde_json::from_str(
            r#"{
            "toggle":{"key":120,"modifiers":[]},
            "stop":{"key":13,"modifiers":[]},
            "hold":{"key":121,"modifiers":[]},
            "volumeUp":{"key":65,"modifiers":[162]},
            "volumeDown":{"key":66,"modifiers":[162]}
        }"#,
        )
        .unwrap()
    }

    #[test]
    fn windows_five_physical_keys_share_modifiers_and_clean_up_on_disconnect() {
        let bindings = profile().settings().unwrap().shortcuts;
        assert_eq!(bindings[&3].key, 13);
        assert_eq!(bindings[&4].key, 120);
        assert_eq!(bindings[&2].key, 121);
        let mut sent = vec![];
        {
            let mut keys = Mapping::new(|key, down, _| {
                sent.push((key, down));
                true
            });
            for (code, value) in [(5, 1), (5, 2), (6, 1), (5, 0)] {
                keys.event(code, value, &bindings, || true).unwrap();
            }
        }
        assert_eq!(
            sent,
            [
                (162, true),
                (65, true),
                (66, true),
                (65, false),
                (66, false),
                (162, false)
            ]
        );
    }

    #[test]
    fn windows_disconnect_reports_unreleased_keys_after_bounded_cleanup() {
        use std::cell::Cell;
        let bindings = profile().settings().unwrap().shortcuts;
        let attempts = Cell::new(0);
        let mut keys = Mapping::new(|key, down, _| {
            if key == 162 && !down {
                attempts.set(attempts.get() + 1);
                return false;
            }
            true
        });
        keys.event(5, 1, &bindings, || true).unwrap();
        assert!(keys.finish().is_err());
        assert_eq!(attempts.get(), 3);

        let mut log = vec![];
        let mut restored = Mapping::new(|key, down, _| {
            log.push((key, down));
            down || key != 162 || log.iter().filter(|p| **p == (162, false)).count() >= 3
        });
        restored.event(5, 1, &bindings, || true).unwrap();
        assert!(restored.event(5, 0, &bindings, || true).is_err());
        assert!(restored.finish().is_ok());
        drop(restored);
        assert_eq!(
            log,
            [
                (162, true),
                (65, true),
                (65, false),
                (162, false),
                (162, false),
                (162, false)
            ]
        );
    }

    #[test]
    fn windows_rejects_duplicate_chords_mac_codes_and_bare_text() {
        for invalid in [
            Shortcut {
                key: 65,
                modifiers: vec![163],
            },
            Shortcut {
                key: 65,
                modifiers: vec![],
            },
            Shortcut {
                key: 13,
                modifiers: vec![],
            },
            Shortcut {
                key: 63,
                modifiers: vec![],
            },
            Shortcut {
                key: 66,
                modifiers: vec![162, 163],
            },
            Shortcut {
                key: 66,
                modifiers: vec![0],
            },
        ] {
            let mut p = profile();
            p.volume_down = Some(invalid);
            assert!(p.settings().is_err());
        }
        let mut p = profile();
        p.volume_down = None;
        p.volume_up = None;
        let saved = p.settings().unwrap();
        assert_eq!(saved.shortcuts.len(), 3);
        assert!(matches!(saved.bindings[&5], Action::None));
        assert!(matches!(saved.bindings[&6], Action::None));
    }
}
