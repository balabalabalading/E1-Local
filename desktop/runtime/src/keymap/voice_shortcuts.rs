use super::{fresh_press, modifier_flag, Action, Settings, Shortcut};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    io::{self, Read, Write},
    path::{Path, PathBuf},
};

pub(super) const MARK: u16 = 2;
pub(super) const RECORD: u16 = 4;
pub(super) const STOP: u16 = 3;
const RETURN: u16 = 36;
const FN_FLAG: u64 = 1 << 23;
const INDEPENDENT_MODIFIERS: u64 = 0x1e0000;

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct VoiceShortcuts {
    pub(super) toggle: Shortcut,
    pub(super) hold: Shortcut,
    #[serde(default = "default_stop_shortcut")]
    pub(super) stop: Shortcut,
}
fn default_stop_shortcut() -> Shortcut {
    Shortcut {
        key: RETURN,
        modifiers: vec![],
    }
}

impl Default for VoiceShortcuts {
    fn default() -> Self {
        Self {
            toggle: Shortcut {
                key: 9,
                modifiers: vec![62, 55],
            },
            hold: Shortcut {
                key: 63,
                modifiers: vec![],
            },
            stop: default_stop_shortcut(),
        }
    }
}
impl VoiceShortcuts {
    pub(super) fn load(path: Option<&Path>) -> Self {
        path.and_then(|path| {
            if !std::fs::symlink_metadata(path.parent()?).ok()?.is_dir()
                || !std::fs::symlink_metadata(path).ok()?.is_file()
            {
                return None;
            }
            let mut bytes = Vec::new();
            std::fs::File::open(path)
                .ok()?
                .take(4097)
                .read_to_end(&mut bytes)
                .ok()?;
            (bytes.len() <= 4096).then_some(bytes)
        })
        .and_then(|bytes| serde_json::from_slice::<Self>(&bytes).ok())
        .filter(|shortcuts| shortcuts.validate().is_ok())
        .unwrap_or_default()
    }

    pub(super) fn settings(self) -> Settings {
        let mut settings = Settings::default();
        settings.bindings.insert(MARK, Action::Shortcut);
        settings.bindings.insert(RECORD, Action::Shortcut);
        settings.bindings.insert(STOP, Action::Shortcut);
        settings.shortcuts.insert(MARK, self.hold);
        settings.shortcuts.insert(RECORD, self.toggle);
        settings.shortcuts.insert(STOP, self.stop);
        settings
    }

    fn validate(&self) -> Result<(), &'static str> {
        if !valid(&self.toggle) || !valid(&self.hold) || !valid(&self.stop) {
            return Err(
                "快捷键无效。请选择受支持的单键，或用修饰键搭配字母、数字、空格或 F1–F12。",
            );
        }
        let conflicts = |left: &Shortcut, right: &Shortcut| {
            left.key == right.key && modifier_groups(left) == modifier_groups(right)
        };
        if conflicts(&self.toggle, &self.hold)
            || conflicts(&self.toggle, &self.stop)
            || conflicts(&self.hold, &self.stop)
        {
            return Err("录音与暂停键、MARK 键和 STOP 键需要不同的快捷键。");
        }
        Ok(())
    }

    pub(super) fn save(&self, path: &Path) -> Result<(), String> {
        self.validate()?;
        let bytes = serde_json::to_vec(self).map_err(|_| "无法处理按键映射配置。")?;
        let error = "无法保存按键映射。";
        let parent = path.parent().ok_or(error)?;
        prepare_private_directory(parent).map_err(|_| error)?;
        match std::fs::symlink_metadata(path) {
            Ok(metadata) if metadata.is_file() => {}
            Err(failure) if failure.kind() == io::ErrorKind::NotFound => {}
            _ => return Err(error.into()),
        }
        let nonce = getrandom::u64().map_err(|_| error)?;
        let temp = path.with_extension(format!("json.{nonce:016x}.tmp"));
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(&temp).map_err(|_| error)?;
        let written = file.write_all(&bytes).and_then(|_| file.sync_all());
        drop(file);
        if written.and_then(|()| std::fs::rename(&temp, path)).is_err() {
            let _ = std::fs::remove_file(temp);
            return Err(error.into());
        }
        Ok(())
    }
}

fn prepare_private_directory(path: &Path) -> io::Result<()> {
    match std::fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_dir() => return Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            let mut builder = std::fs::DirBuilder::new();
            builder.recursive(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::DirBuilderExt;
                builder.mode(0o700);
            }
            builder.create(path)?;
        }
        Err(error) => return Err(error),
        Ok(_) => {}
    }
    if std::fs::symlink_metadata(path)?.is_dir() {
        Ok(())
    } else {
        Err(io::ErrorKind::InvalidInput.into())
    }
}

pub(super) fn path() -> Option<PathBuf> {
    super::super::connection::default_pairing_path()
        .and_then(|path| path.parent().map(|dir| dir.join("voice-shortcuts.json")))
}

fn modifier_groups(shortcut: &Shortcut) -> u64 {
    shortcut
        .modifiers
        .iter()
        .filter_map(|&key| modifier_flag(key))
        .fold(0, |flags, modifier| {
            flags | (modifier & INDEPENDENT_MODIFIERS)
        })
}

fn valid(shortcut: &Shortcut) -> bool {
    let function = matches!(shortcut.key, 96..=101 | 103 | 109 | 111 | 118 | 120 | 122);
    if shortcut.modifiers.is_empty() {
        return function
            || matches!(shortcut.key, RETURN | 63)
            || modifier_flag(shortcut.key).is_some();
    }
    let alphanumeric_or_space = matches!(shortcut.key,
        0..=9 | 11..=23 | 25..=26 | 28..=29 | 31..=32 | 34..=35 | 37..=38 | 40 | 45..=46 | 49);
    (function || alphanumeric_or_space)
        // This also rejects unknown modifiers and both sides of one group.
        && shortcut.modifiers.len() == modifier_groups(shortcut).count_ones() as usize
        && shortcut.modifiers.iter().all(|&key| modifier_flag(key).is_some())
}

struct Stroke {
    code: u16,
    keys: Vec<u16>,
    #[cfg(feature = "local-voice-logs")]
    trace: crate::voice_log::Trace,
}

pub(super) struct Mapping<Emit: FnMut(u16, bool, u64) -> bool> {
    down: BTreeSet<u16>,
    // Keep the actual keys pressed, even if settings change before key-up.
    held: Vec<Stroke>,
    emit: Emit,
}

impl<Emit: FnMut(u16, bool, u64) -> bool> Mapping<Emit> {
    pub(super) fn new(emit: Emit) -> Self {
        Self {
            down: BTreeSet::new(),
            held: Vec::new(),
            emit,
        }
    }

    fn is_held(&self, key: u16) -> bool {
        self.held.iter().any(|stroke| stroke.keys.contains(&key))
    }

    fn flags(&self) -> u64 {
        self.held
            .iter()
            .flat_map(|stroke| &stroke.keys)
            .fold(0, |flags, &key| {
                flags
                    | if key == 63 {
                        FN_FLAG
                    } else {
                        modifier_flag(key).unwrap_or(0)
                    }
            })
    }

    pub(super) fn event(
        &mut self,
        code: u16,
        value: i32,
        shortcuts: &BTreeMap<u16, Shortcut>,
        allowed: impl FnOnce() -> bool,
    ) -> Result<Option<u16>, &'static str> {
        if !fresh_press(&mut self.down, code, value) {
            if value == 0 {
                if let Some(index) = self.held.iter().position(|stroke| stroke.code == code) {
                    self.release(index, false)?;
                }
            }
            return Ok(None);
        }
        if !matches!(code, MARK | RECORD | STOP) {
            return Ok(Some(code));
        }
        #[cfg(feature = "local-voice-logs")]
        let trace = {
            let trace = crate::voice_log::Trace::new();
            trace.emit("shortcut_press", "hold");
            trace
        };
        #[cfg(feature = "local-voice-logs")]
        let dispatch = |detail| trace.emit("shortcut_dispatch", detail);
        if !allowed() {
            #[cfg(feature = "local-voice-logs")]
            dispatch("permission_denied");
            return Err("发送快捷键失败，请检查辅助功能权限。");
        }
        let Some(shortcut) = shortcuts.get(&code) else {
            #[cfg(feature = "local-voice-logs")]
            dispatch("missing_mapping");
            return Err("该按键的快捷键尚未配置。");
        };
        let index = self.held.len();
        self.held.push(Stroke {
            code,
            keys: Vec::with_capacity(shortcut.modifiers.len() + 1),
            #[cfg(feature = "local-voice-logs")]
            trace,
        });
        for key in shortcut.modifiers.iter().copied().chain([shortcut.key]) {
            let shared = self.is_held(key);
            self.held[index].keys.push(key);
            if !shared {
                let flags = self.flags();
                if !(self.emit)(key, true, flags) {
                    self.held[index].keys.pop();
                    #[cfg(feature = "local-voice-logs")]
                    dispatch("press_failed");
                    let _ = self.release(index, true);
                    return Err("发送快捷键失败，请检查辅助功能权限。");
                }
            }
        }
        #[cfg(feature = "local-voice-logs")]
        dispatch("pressed");
        Ok(Some(code))
    }

    #[cfg(feature = "local-voice-logs")]
    pub(super) fn stream_ended(&self, cancelled: bool) {
        if !cancelled {
            if self.held.is_empty() {
                crate::voice_log::Trace::new().emit("shortcut_stream", "disconnected");
            }
            for stroke in &self.held {
                stroke.trace.emit("shortcut_stream", "disconnected");
            }
        }
    }

    fn release(&mut self, index: usize, _cleanup: bool) -> Result<(), &'static str> {
        let mut released = true;
        while let Some(key) = self.held[index].keys.pop() {
            // Only the last physical owner releases a shared keyboard key.
            if !self.is_held(key) {
                let flags = self.flags();
                if !(self.emit)(key, false, flags) && !(self.emit)(key, false, flags) {
                    released = false;
                }
            }
        }
        let _stroke = self.held.remove(index);
        #[cfg(feature = "local-voice-logs")]
        _stroke.trace.emit(
            "shortcut_release",
            match (_cleanup, released) {
                (false, true) => "released",
                (false, false) => "release_failed",
                (true, true) => "cleanup_released",
                (true, false) => "cleanup_release_failed",
            },
        );
        if !released {
            return Err("释放快捷键失败，请检查辅助功能权限。");
        }
        Ok(())
    }
}
impl<Emit: FnMut(u16, bool, u64) -> bool> Drop for Mapping<Emit> {
    fn drop(&mut self) {
        while !self.held.is_empty() {
            let _ = self.release(self.held.len() - 1, true);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    fn chord(key: u16, modifiers: &[u16]) -> Shortcut {
        Shortcut {
            key,
            modifiers: modifiers.to_vec(),
        }
    }

    #[test]
    fn bare_return_is_an_assignable_shortcut() {
        assert!(valid(&chord(36, &[])));
    }

    #[test]
    fn isolated_profile_exposes_three_shortcuts_and_persists_only_valid_configurations() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("voice-shortcuts.json");
        let legacy_file = dir.path().join("keymap-settings.json");
        std::fs::write(&legacy_file, b"legacy settings").unwrap();

        let settings = VoiceShortcuts::load(Some(&path)).settings();
        assert_eq!(settings.shortcuts[&4], chord(9, &[62, 55]));
        assert_eq!(settings.shortcuts[&2], chord(63, &[]));
        assert_eq!(settings.shortcuts[&STOP], chord(36, &[]));
        assert_eq!(settings.trigger, 63);
        assert_eq!(settings.tap_trigger, None);
        let mut bindings = Settings::default().bindings;
        for code in [MARK, RECORD, STOP] {
            bindings.insert(code, Action::Shortcut);
        }
        assert_eq!(settings.bindings, bindings);

        std::fs::write(
            &path,
            br#"{"toggle":{"key":4,"modifiers":[55]},"hold":{"key":61,"modifiers":[]}}"#,
        )
        .unwrap();
        let migrated = VoiceShortcuts::load(Some(&path));
        assert_eq!(migrated.toggle, chord(4, &[55]));
        assert_eq!(migrated.hold, chord(61, &[]));
        assert_eq!(migrated.stop, chord(36, &[]));

        let updated = VoiceShortcuts {
            toggle: chord(4, &[55]),
            hold: chord(36, &[]),
            stop: chord(122, &[]),
        };
        updated.save(&path).unwrap();
        let loaded = VoiceShortcuts::load(Some(&path));
        assert_eq!(loaded.toggle, updated.toggle);
        assert_eq!(loaded.hold, updated.hold);
        assert_eq!(loaded.stop, updated.stop);
        assert_eq!(std::fs::read(&legacy_file).unwrap(), b"legacy settings");

        let conflicting = VoiceShortcuts {
            toggle: chord(9, &[62, 55]),
            hold: chord(9, &[54, 59]),
            ..VoiceShortcuts::default()
        };
        assert!(conflicting.save(&path).is_err());
        assert_eq!(VoiceShortcuts::load(Some(&path)).hold, updated.hold);
        std::fs::write(&path, b"{bad json").unwrap();
        assert_eq!(
            VoiceShortcuts::load(Some(&path)).hold,
            settings.shortcuts[&2]
        );
    }

    #[test]
    fn first_use_saves_before_pairing_and_refuses_unexpected_paths() {
        let temp = tempfile::tempdir().unwrap();
        let app_support = temp.path().join("Library/Application Support");
        let directory = app_support.join("SogouE1");
        let path = directory.join("voice-shortcuts.json");
        let shortcuts = VoiceShortcuts::default();

        shortcuts.save(&path).unwrap();
        assert_eq!(VoiceShortcuts::load(Some(&path)).hold, shortcuts.hold);
        assert!(!directory.join("wifi-session.json").exists());

        let another_file = app_support.join("old-file");
        std::fs::write(&another_file, b"contents unrelated to E1").unwrap();
        assert!(shortcuts
            .save(&another_file.join("voice-shortcuts.json"))
            .is_err());
        assert_eq!(
            std::fs::read(&another_file).unwrap(),
            b"contents unrelated to E1"
        );

        #[cfg(unix)]
        {
            use std::os::unix::fs::{symlink, PermissionsExt};
            let mode = |path: &Path| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode(&directory), 0o700);
            std::fs::set_permissions(&directory, std::fs::Permissions::from_mode(0o750)).unwrap();
            shortcuts.save(&path).unwrap();
            assert_eq!(mode(&directory), 0o750);
            assert_eq!(mode(&path), 0o600);

            let linked_parent = app_support.join("linked-directory");
            symlink(&directory, &linked_parent).unwrap();
            assert!(shortcuts
                .save(&linked_parent.join("voice-shortcuts.json"))
                .is_err());
            let linked_file = directory.join("linked-file.json");
            symlink(&another_file, &linked_file).unwrap();
            assert!(shortcuts.save(&linked_file).is_err());
            assert!(std::fs::symlink_metadata(&linked_file)
                .unwrap()
                .is_symlink());
        }
    }

    #[test]
    fn real_shortcuts_accept_supported_keys_and_reject_ambiguous_input() {
        for key in [54, 60, 61, 62, 63, 122, 111] {
            assert!(valid(&chord(key, &[])));
        }
        assert!(valid(&chord(49, &[54])));
        assert!(valid(&chord(9, &[62, 55])));
        assert!(valid(&chord(111, &[55])));
        for invalid in [
            chord(9, &[]),
            chord(61, &[55]),
            chord(63, &[55]),
            chord(9, &[62, 59]),
            chord(9, &[55, 55]),
            chord(9, &[63]),
            chord(127, &[55]),
            chord(53, &[]),
            chord(52, &[55]),
        ] {
            assert!(!valid(&invalid), "{invalid:?}");
        }
    }

    #[test]
    fn left_modifier_singles_preserve_shortcut_conflict_rules() {
        for (left, right) in [(55, 54), (56, 60), (58, 61), (59, 62)] {
            let shortcuts = VoiceShortcuts {
                toggle: chord(left, &[]),
                hold: chord(right, &[]),
                ..VoiceShortcuts::default()
            };
            assert_eq!(shortcuts.validate(), Ok(()), "single key {left}");
            let duplicate = VoiceShortcuts {
                toggle: chord(left, &[]),
                hold: chord(left, &[]),
                ..VoiceShortcuts::default()
            };
            let opposite_side_chords = VoiceShortcuts {
                toggle: chord(9, &[left]),
                hold: chord(9, &[right]),
                ..VoiceShortcuts::default()
            };
            let conflict = Err("录音与暂停键、MARK 键和 STOP 键需要不同的快捷键。");
            assert_eq!(duplicate.validate(), conflict);
            assert_eq!(opposite_side_chords.validate(), conflict);
            assert!(!valid(&chord(9, &[left, right])));
        }
    }

    #[test]
    fn left_modifier_singles_dispatch_flags_changed_with_side_specific_flags() {
        for (key, flag) in [
            (55, 0x100008),
            (56, 0x020002),
            (58, 0x080020),
            (59, 0x040001),
        ] {
            let mut events = Vec::new();
            let mut mapping = Mapping::new(|key, pressed, flags| {
                events.push((key, super::super::shortcut_event_type(key, pressed), flags));
                true
            });
            for code in [RECORD, MARK] {
                let shortcuts = BTreeMap::from([(code, chord(key, &[]))]);
                assert_eq!(mapping.event(code, 1, &shortcuts, || true), Ok(Some(code)));
                assert_eq!(mapping.event(code, 0, &shortcuts, || true), Ok(None));
            }
            drop(mapping);
            assert_eq!(
                events,
                [(key, 12, flag), (key, 12, 0), (key, 12, flag), (key, 12, 0)]
            );
        }
    }

    #[cfg(feature = "local-voice-logs")]
    #[test]
    fn voice_trace_records_anonymous_hold_and_cleanup_once() {
        let settings = VoiceShortcuts::default().settings();
        let mut mapping = Mapping::new(|_, _, _| true);
        mapping
            .event(MARK, 1, &settings.shortcuts, || true)
            .unwrap();
        let released = mapping.held[0].trace;
        mapping
            .event(MARK, 2, &settings.shortcuts, || true)
            .unwrap();
        mapping
            .event(MARK, 1, &settings.shortcuts, || true)
            .unwrap();
        mapping
            .event(MARK, 0, &settings.shortcuts, || true)
            .unwrap();
        mapping
            .event(MARK, 0, &settings.shortcuts, || true)
            .unwrap();
        mapping
            .event(MARK, 1, &settings.shortcuts, || true)
            .unwrap();
        let cleanup = mapping.held[0].trace;
        drop(mapping);
        assert_eq!(
            crate::voice_log::events(released),
            [
                ("shortcut_press", "hold"),
                ("shortcut_dispatch", "pressed"),
                ("shortcut_release", "released"),
            ]
        );
        assert_eq!(
            crate::voice_log::events(cleanup),
            [
                ("shortcut_press", "hold"),
                ("shortcut_dispatch", "pressed"),
                ("shortcut_release", "cleanup_released"),
            ]
        );
    }

    #[cfg(feature = "local-voice-logs")]
    #[test]
    fn stream_loss_is_distinct_from_explicit_cleanup() {
        let settings = VoiceShortcuts::default().settings();
        for cancelled in [false, true] {
            let mut mapping = Mapping::new(|_, _, _| true);
            mapping
                .event(MARK, 1, &settings.shortcuts, || true)
                .unwrap();
            let held = mapping.held[0].trace;
            mapping.stream_ended(cancelled);
            drop(mapping);
            let events = crate::voice_log::events(held);
            assert_eq!(
                events.contains(&("shortcut_stream", "disconnected")),
                !cancelled
            );
            assert_eq!(
                events.last(),
                Some(&("shortcut_release", "cleanup_released"))
            );
        }
    }

    #[test]
    fn physical_edges_hold_shortcuts_without_any_audio_state() {
        let events = RefCell::new(Vec::new());
        let mut mapping = Mapping::new(|key, pressed, flags| {
            events.borrow_mut().push((key, pressed, flags));
            true
        });
        let settings = VoiceShortcuts::default().settings();
        let ctrl = modifier_flag(62).unwrap();
        let both = ctrl | modifier_flag(55).unwrap();
        let tap = [
            (62, true, ctrl),
            (55, true, both),
            (9, true, both),
            (9, false, both),
            (55, false, ctrl),
            (62, false, 0),
        ];

        for (code, value, last) in [
            (5, 1, Some(5)),
            (4, 0, None),
            (4, 1, Some(4)),
            (4, 1, None),
            (4, 2, None),
            (4, 0, None),
            (6, 1, Some(6)),
            (4, 1, Some(4)),
            (4, 0, None),
        ] {
            assert_eq!(
                mapping
                    .event(code, value, &settings.shortcuts, || true)
                    .unwrap(),
                last
            );
        }
        assert_eq!(&*events.borrow(), &[tap, tap].concat());
        events.borrow_mut().clear();

        assert_eq!(
            mapping.event(2, 1, &settings.shortcuts, || true).unwrap(),
            Some(2)
        );
        assert_eq!(
            mapping.event(2, 2, &settings.shortcuts, || true).unwrap(),
            None
        );
        assert_eq!(
            mapping.event(2, 1, &settings.shortcuts, || true).unwrap(),
            None
        );
        assert_eq!(&*events.borrow(), &[(63, true, 1 << 23)]);
        let mut updated = settings.shortcuts;
        updated.insert(2, chord(61, &[]));
        assert_eq!(mapping.event(2, 0, &updated, || true).unwrap(), None);
        assert_eq!(mapping.event(2, 0, &updated, || true).unwrap(), None);
        assert_eq!(&*events.borrow(), &[(63, true, 1 << 23), (63, false, 0)]);

        mapping.event(2, 1, &updated, || true).unwrap();
        drop(mapping); // Closing, sleep, or losing the device while MARK is held.
        assert_eq!(
            &events.borrow()[2..],
            &[(61, true, modifier_flag(61).unwrap()), (61, false, 0)]
        );
    }

    #[test]
    fn stop_fn_follows_physical_edges_and_releases_on_disconnect() {
        let mut shortcuts = VoiceShortcuts {
            hold: chord(36, &[]),
            stop: chord(63, &[]),
            ..VoiceShortcuts::default()
        }
        .settings()
        .shortcuts;
        let events = RefCell::new(Vec::new());
        let mut mapping = Mapping::new(|key, down, flags| {
            events.borrow_mut().push((key, down, flags));
            true
        });
        for value in [1, 2, 1] {
            mapping.event(STOP, value, &shortcuts, || true).unwrap();
        }
        assert_eq!(&*events.borrow(), &[(63, true, FN_FLAG)]);
        shortcuts.insert(STOP, chord(122, &[]));
        mapping.event(STOP, 0, &shortcuts, || false).unwrap();
        mapping.event(STOP, 0, &shortcuts, || false).unwrap();
        assert_eq!(&*events.borrow(), &[(63, true, FN_FLAG), (63, false, 0)]);
        shortcuts.insert(STOP, chord(63, &[]));
        mapping.event(STOP, 1, &shortcuts, || true).unwrap();
        drop(mapping);
        assert_eq!(
            &events.borrow()[2..],
            &[(63, true, FN_FLAG), (63, false, 0)]
        );
    }

    #[test]
    fn return_can_be_assigned_to_each_button_and_stop_uses_its_own_mapping() {
        for code in [RECORD, MARK, STOP] {
            let mut config = VoiceShortcuts {
                stop: chord(122, &[]),
                ..VoiceShortcuts::default()
            };
            match code {
                RECORD => config.toggle = chord(36, &[]),
                MARK => config.hold = chord(36, &[]),
                STOP => config.stop = chord(36, &[]),
                _ => unreachable!(),
            }
            assert!(config.validate().is_ok());
            let settings = config.settings();
            let events = RefCell::new(Vec::new());
            let mut mapping = Mapping::new(|key, pressed, flags| {
                events.borrow_mut().push((key, pressed, flags));
                true
            });
            mapping
                .event(code, 1, &settings.shortcuts, || true)
                .unwrap();
            assert_eq!(&*events.borrow(), &[(36, true, 0)], "physical key {code}");
            for value in [1, 2, 0, 0, 1, 0] {
                mapping
                    .event(code, value, &settings.shortcuts, || true)
                    .unwrap();
            }
            assert_eq!(
                &*events.borrow(),
                &[(36, true, 0), (36, false, 0), (36, true, 0), (36, false, 0)]
            );

            if code != STOP {
                events.borrow_mut().clear();
                mapping
                    .event(STOP, 1, &settings.shortcuts, || true)
                    .unwrap();
                assert_eq!(&*events.borrow(), &[(122, true, 0)]);
                mapping
                    .event(STOP, 0, &settings.shortcuts, || true)
                    .unwrap();
                assert_eq!(&*events.borrow(), &[(122, true, 0), (122, false, 0)]);
            }
        }
    }

    #[test]
    fn stop_rejects_shortcut_conflicts_with_either_existing_button() {
        let defaults = VoiceShortcuts::default();
        for stop in [defaults.toggle, defaults.hold] {
            assert!(VoiceShortcuts {
                stop,
                ..VoiceShortcuts::default()
            }
            .validate()
            .is_err());
        }
    }

    #[test]
    fn failed_press_undoes_successful_events_and_release_retries_only_the_failed_key() {
        let events = RefCell::new(Vec::new());
        let mut failed_release = false;
        let mut mapping = Mapping::new(|key, pressed, flags| {
            events.borrow_mut().push((key, pressed, flags));
            match (key, pressed) {
                (9, true) => false,
                (55, false) if !failed_release => {
                    failed_release = true;
                    false
                }
                _ => true,
            }
        });
        let settings = VoiceShortcuts::default().settings();
        assert!(mapping.event(4, 1, &settings.shortcuts, || true).is_err());
        let ctrl = modifier_flag(62).unwrap();
        let both = ctrl | modifier_flag(55).unwrap();
        assert_eq!(
            &*events.borrow(),
            &[
                (62, true, ctrl),
                (55, true, both),
                (9, true, both),
                (55, false, ctrl),
                (55, false, ctrl),
                (62, false, 0)
            ]
        );
        events.borrow_mut().clear();
        assert!(mapping.event(2, 1, &settings.shortcuts, || false).is_err());
        assert!(events.borrow().is_empty());
    }

    #[test]
    fn toggle_respects_modifiers_already_held_by_mark() {
        let events = RefCell::new(Vec::new());
        let mut mapping = Mapping::new(|key, pressed, flags| {
            events.borrow_mut().push((key, pressed, flags));
            true
        });
        let settings = VoiceShortcuts {
            toggle: chord(9, &[62, 55]),
            hold: chord(4, &[62]),
            ..VoiceShortcuts::default()
        }
        .settings();
        mapping.event(2, 1, &settings.shortcuts, || true).unwrap();
        mapping.event(4, 1, &settings.shortcuts, || true).unwrap();
        mapping.event(2, 0, &settings.shortcuts, || false).unwrap();
        mapping.event(4, 0, &settings.shortcuts, || false).unwrap();

        let ctrl = modifier_flag(62).unwrap();
        let both = ctrl | modifier_flag(55).unwrap();
        assert_eq!(
            &*events.borrow(),
            &[
                (62, true, ctrl),
                (4, true, ctrl),
                (55, true, both),
                (9, true, both),
                (4, false, both),
                (9, false, both),
                (55, false, ctrl),
                (62, false, 0)
            ]
        );
    }
}
