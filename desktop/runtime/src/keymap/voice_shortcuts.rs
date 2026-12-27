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
const VOLUME_UP: u16 = 5;
const VOLUME_DOWN: u16 = 6;
const RETURN: u16 = 36;
const FN_FLAG: u64 = 1 << 23;
const INDEPENDENT_MODIFIERS: u64 = 0x1e0000;

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub(super) struct VoiceShortcuts {
    pub(super) toggle: Shortcut,
    pub(super) hold: Shortcut,
    #[serde(default = "default_stop_shortcut")]
    pub(super) stop: Shortcut,
    #[serde(default, skip_serializing)]
    pub(super) volume_up: Option<Shortcut>,
    #[serde(default, skip_serializing)]
    pub(super) volume_down: Option<Shortcut>,
}

// Previous builds reject unknown fields in the shared three-button profile.
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct VolumeShortcuts {
    volume_up: Option<Shortcut>,
    volume_down: Option<Shortcut>,
}

fn read_profile<T: serde::de::DeserializeOwned>(path: &Path) -> Option<T> {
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
    if bytes.len() > 4096 {
        return None;
    }
    serde_json::from_slice(&bytes).ok()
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
            volume_up: None,
            volume_down: None,
        }
    }
}
impl VoiceShortcuts {
    pub(super) fn load(path: Option<&Path>) -> Self {
        let Some(path) = path else {
            return Self::default();
        };
        let Some(mut profile) = read_profile::<Self>(path).filter(|p| p.validate().is_ok()) else {
            return Self::default();
        };
        if let Some(volume) =
            read_profile::<VolumeShortcuts>(&path.with_file_name("volume-shortcuts.json"))
        {
            // An older build can change a base key to a previously unused chord.
            // Preserve its edit and drop only the conflicting extra mapping.
            profile.volume_up = volume.volume_up;
            if profile.validate().is_err() {
                profile.volume_up = None;
            }
            profile.volume_down = volume.volume_down;
            if profile.validate().is_err() {
                profile.volume_down = None;
            }
        }
        profile
    }

    pub(super) fn settings(self) -> Settings {
        let mut settings = Settings::default();
        settings.bindings.insert(MARK, Action::Shortcut);
        settings.bindings.insert(RECORD, Action::Shortcut);
        settings.bindings.insert(STOP, Action::Shortcut);
        settings.shortcuts.insert(MARK, self.hold);
        settings.shortcuts.insert(RECORD, self.toggle);
        settings.shortcuts.insert(STOP, self.stop);
        for (code, shortcut) in [(VOLUME_UP, self.volume_up), (VOLUME_DOWN, self.volume_down)] {
            if let Some(shortcut) = shortcut {
                settings.bindings.insert(code, Action::Shortcut);
                settings.shortcuts.insert(code, shortcut);
            }
        }
        settings
    }

    fn validate(&self) -> Result<(), &'static str> {
        let mut used = BTreeSet::new();
        for shortcut in [
            Some(&self.toggle),
            Some(&self.hold),
            Some(&self.stop),
            self.volume_up.as_ref(),
            self.volume_down.as_ref(),
        ]
        .into_iter()
        .flatten()
        {
            if !valid(shortcut) {
                return Err(
                    "快捷键无效。请选择受支持的单键，或用修饰键搭配字母、数字、空格或 F1–F12。",
                );
            }
            if !used.insert((shortcut.key, modifier_groups(shortcut))) {
                return Err("不同实体按键需要不同的快捷键。");
            }
        }
        Ok(())
    }

    pub(super) fn save(&self, path: &Path) -> Result<(), String> {
        self.validate()?;
        let bytes = serde_json::to_vec(self).map_err(|_| "无法处理按键映射配置。")?;
        let error = "无法保存按键映射。";
        let parent = path.parent().ok_or(error)?;
        prepare_private_directory(parent).map_err(|_| error)?;
        let volume_path = path.with_file_name("volume-shortcuts.json");
        let volume = VolumeShortcuts {
            volume_up: self.volume_up.clone(),
            volume_down: self.volume_down.clone(),
        };
        let staged = stage_profile(path, &bytes)?;
        if volume.volume_up.is_some()
            || volume.volume_down.is_some()
            || volume_path.symlink_metadata().is_ok()
        {
            let staged_volume = stage_profile(
                &volume_path,
                &serde_json::to_vec(&volume).map_err(|_| error)?,
            )?;
            std::fs::rename(&staged_volume.0, volume_path).map_err(|_| error)?;
        }
        std::fs::rename(&staged.0, path).map_err(|_| error.into())
    }
}

struct StagedProfile(PathBuf);
impl Drop for StagedProfile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

fn stage_profile(path: &Path, bytes: &[u8]) -> Result<StagedProfile, String> {
    let error = "无法保存按键映射。";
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
    let staged = StagedProfile(temp);
    file.write_all(bytes)
        .and_then(|_| file.sync_all())
        .map_err(|_| error)?;
    Ok(staged)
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
    #[cfg(voice_logs)]
    trace: crate::voice_log::Trace,
}

#[cfg(windows)]
const PRESS_FAILURE: &str =
    "无法发送快捷键。请松开冲突的按键，并确认目标应用没有以管理员身份运行。";
#[cfg(not(windows))]
const PRESS_FAILURE: &str = "发送快捷键失败，请检查辅助功能权限。";
const RELEASE_FAILURE: &str = if cfg!(windows) {
    "未能释放快捷键，请手动按下并松开相应按键。"
} else {
    "释放快捷键失败，请检查辅助功能权限。"
};

pub(super) struct Mapping<Emit: FnMut(u16, bool, u64) -> bool> {
    down: BTreeSet<u16>,
    // Keep the actual keys pressed, even if settings change before key-up.
    held: Vec<Stroke>,
    pending_release: Vec<u16>,
    emit: Emit,
}

impl<Emit: FnMut(u16, bool, u64) -> bool> Mapping<Emit> {
    pub(super) fn new(emit: Emit) -> Self {
        Self {
            down: BTreeSet::new(),
            held: Vec::new(),
            pending_release: Vec::new(),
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
        // Optional side keys still report their physical press when unbound.
        if !matches!(code, MARK | RECORD | STOP | VOLUME_UP | VOLUME_DOWN)
            || (matches!(code, VOLUME_UP | VOLUME_DOWN) && !shortcuts.contains_key(&code))
        {
            return Ok(Some(code));
        }
        #[cfg(voice_logs)]
        let trace = {
            let trace = crate::voice_log::Trace::new();
            trace.emit("shortcut_press", "hold");
            trace
        };
        #[cfg(voice_logs)]
        let dispatch = |detail| trace.emit("shortcut_dispatch", detail);
        if !allowed() {
            #[cfg(voice_logs)]
            dispatch("permission_denied");
            return Err(PRESS_FAILURE);
        }
        let Some(shortcut) = shortcuts.get(&code) else {
            #[cfg(voice_logs)]
            dispatch("missing_mapping");
            return Err("该按键的快捷键尚未配置。");
        };
        let index = self.held.len();
        self.held.push(Stroke {
            code,
            keys: Vec::with_capacity(shortcut.modifiers.len() + 1),
            #[cfg(voice_logs)]
            trace,
        });
        for key in shortcut.modifiers.iter().copied().chain([shortcut.key]) {
            let shared = self.is_held(key);
            self.held[index].keys.push(key);
            if !shared {
                let flags = self.flags();
                if !(self.emit)(key, true, flags) {
                    self.held[index].keys.pop();
                    #[cfg(voice_logs)]
                    dispatch("press_failed");
                    let _ = self.release(index, true);
                    return Err(PRESS_FAILURE);
                }
            }
        }
        #[cfg(voice_logs)]
        dispatch("pressed");
        Ok(Some(code))
    }

    #[cfg(voice_logs)]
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
                    self.pending_release.push(key);
                }
            }
        }
        let _stroke = self.held.remove(index);
        #[cfg(voice_logs)]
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
            return Err(RELEASE_FAILURE);
        }
        Ok(())
    }

    pub(super) fn finish(&mut self) -> Result<(), &'static str> {
        while !self.held.is_empty() {
            let _ = self.release(self.held.len() - 1, true);
        }
        // A failed up event is retried once more after all other keys are up.
        let mut result = Ok(());
        for key in std::mem::take(&mut self.pending_release) {
            if !(self.emit)(key, false, 0) {
                result = Err(RELEASE_FAILURE);
            }
        }
        result
    }
}
impl<Emit: FnMut(u16, bool, u64) -> bool> Drop for Mapping<Emit> {
    fn drop(&mut self) {
        let _ = self.finish();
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
            ..VoiceShortcuts::default()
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
            let conflict = Err("不同实体按键需要不同的快捷键。");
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

    #[cfg(voice_logs)]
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

    #[cfg(voice_logs)]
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
    fn volume_keys_are_optional_and_survive_save_without_changing_legacy_bindings() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("voice-shortcuts.json");
        let old = VoiceShortcuts::default().settings();
        assert!(!old.shortcuts.contains_key(&5) && !old.shortcuts.contains_key(&6));
        let config: VoiceShortcuts = serde_json::from_str(
            r#"{"toggle":{"key":9,"modifiers":[62,55]},"hold":{"key":63,"modifiers":[]},
                "volumeUp":{"key":111,"modifiers":[]},"volumeDown":{"key":103,"modifiers":[]}}"#,
        )
        .unwrap();
        config.save(&path).unwrap();
        let new = VoiceShortcuts::load(Some(&path)).settings();
        for code in [2, 3, 4] {
            assert_eq!(old.shortcuts[&code], new.shortcuts[&code]);
        }
        assert_eq!(new.shortcuts[&5], chord(111, &[]));
        assert_eq!(new.shortcuts[&6], chord(103, &[]));
        assert_eq!(new.bindings[&5], Action::Shortcut);
        assert_eq!(new.bindings[&6], Action::Shortcut);
        for extra in [
            r#""volumeUp":{"key":36,"modifiers":[]}"#,
            r#""volumeDown":{"key":9,"modifiers":[54,59]}"#,
            r#""volumeDown":{"key":53,"modifiers":[]}"#,
            r#""volumeUp":{"key":111,"modifiers":[]},"volumeDown":{"key":111,"modifiers":[]}"#,
        ] {
            let input = format!(
                r#"{{"toggle":{{"key":9,"modifiers":[62,55]}},"hold":{{"key":63,"modifiers":[]}}, {extra}}}"#
            );
            let invalid: VoiceShortcuts = serde_json::from_str(&input).unwrap();
            assert!(invalid.save(&path).is_err());
        }
        assert_eq!(
            VoiceShortcuts::load(Some(&path)).settings().shortcuts,
            new.shortcuts
        );
    }

    #[test]
    fn volume_keys_keep_the_previous_builds_strict_profile_readable() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("voice-shortcuts.json");
        let config = VoiceShortcuts {
            hold: chord(61, &[]),
            volume_up: Some(chord(111, &[])),
            volume_down: Some(chord(103, &[])),
            ..VoiceShortcuts::default()
        };
        config.save(&path).unwrap();
        let mut old: BTreeMap<String, Shortcut> =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(old.len(), 3);
        assert_eq!(old["hold"], config.hold);
        assert_eq!(old["toggle"], config.toggle);
        assert_eq!(old["stop"], config.stop);
        // Saving in the previous build must leave the extra bindings intact.
        old.insert("hold".into(), chord(58, &[]));
        std::fs::write(&path, serde_json::to_vec(&old).unwrap()).unwrap();
        let restored = VoiceShortcuts::load(Some(&path));
        assert_eq!(restored.hold, old["hold"]);
        assert_eq!(restored.volume_up, config.volume_up);
        assert_eq!(restored.volume_down, config.volume_down);

        old.insert("hold".into(), chord(111, &[]));
        std::fs::write(&path, serde_json::to_vec(&old).unwrap()).unwrap();
        let restored = VoiceShortcuts::load(Some(&path));
        assert_eq!(restored.hold, old["hold"]);
        assert_eq!(restored.volume_up, None);
        assert_eq!(restored.volume_down, config.volume_down);
        VoiceShortcuts::default().save(&path).unwrap();
        assert!(VoiceShortcuts::load(Some(&path)).volume_down.is_none());
    }

    #[test]
    fn volume_keys_reject_unsafe_extension_without_changing_base_profile() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("voice-shortcuts.json");
        let previous = VoiceShortcuts::default();
        previous.save(&path).unwrap();
        let volume = dir.path().join("volume-shortcuts.json");
        std::fs::create_dir(&volume).unwrap();
        let changed = VoiceShortcuts {
            hold: chord(61, &[]),
            volume_up: Some(chord(111, &[])),
            ..VoiceShortcuts::default()
        };
        assert!(changed.save(&path).is_err());
        assert_eq!(VoiceShortcuts::load(Some(&path)).hold, previous.hold);
        assert!(volume.is_dir());
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 2);
    }

    #[test]
    fn volume_keys_ignore_repeats_and_release_on_disconnect_or_live_remap() {
        let events = RefCell::new(Vec::new());
        let mut mappings = VoiceShortcuts::default().settings().shortcuts;
        let mut handler = Mapping::new(|key, down, _| {
            events.borrow_mut().push((key, down));
            true
        });
        handler.event(5, 1, &mappings, || false).unwrap();
        handler.event(5, 0, &mappings, || false).unwrap();
        assert!(events.borrow().is_empty());
        mappings.insert(5, chord(111, &[]));
        mappings.insert(6, chord(103, &[]));
        for value in [1, 1, 2] {
            handler.event(5, value, &mappings, || true).unwrap();
        }
        mappings.remove(&5);
        handler.event(5, 0, &mappings, || false).unwrap();
        handler.event(6, 1, &mappings, || true).unwrap();
        drop(handler);
        assert_eq!(
            *events.borrow(),
            [(111, true), (111, false), (103, true), (103, false)]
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
