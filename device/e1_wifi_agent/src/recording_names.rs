use std::path::Path;

// The title changes only the exported name, never the path opened on the device.
pub fn export_filename(title: &str, source: &str) -> String {
    let title = title.trim();
    if title.is_empty() {
        return source.to_owned();
    }
    let extension = Path::new(source)
        .extension()
        .and_then(|value| value.to_str())
        .filter(|value| value.len() <= 16 && value.chars().all(|c| c.is_ascii_alphanumeric()))
        .map(|value| format!(".{value}"))
        .unwrap_or_default();
    let stem = if !extension.is_empty() && title.to_lowercase().ends_with(&extension.to_lowercase())
    {
        &title[..title.len() - extension.len()]
    } else {
        title
    };
    let mut safe = String::new();
    for character in stem.chars() {
        let character = if character.is_control() || "<>:\"/\\|?*".contains(character) {
            '_'
        } else {
            character
        };
        // Leave room for the extension and archive collision suffixes.
        if safe.len() + character.len_utf8() > 180 {
            break;
        }
        safe.push(character);
    }
    let mut safe = safe.trim_end_matches(['.', ' ']).to_owned();
    if safe.is_empty() {
        return source.to_owned();
    }
    let base = safe.split('.').next().unwrap_or("").to_ascii_uppercase();
    if ["CON", "PRN", "AUX", "NUL"].contains(&base.as_str())
        || (base.len() == 4
            && (base.starts_with("COM") || base.starts_with("LPT"))
            && matches!(base.as_bytes()[3], b'1'..=b'9'))
    {
        safe.insert(0, '_');
    }
    format!("{safe}{extension}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn device_title_preserves_audio_extension() {
        assert_eq!(export_filename("项目讨论", "20250101.mp3"), "项目讨论.mp3");
        assert_eq!(
            export_filename("项目讨论.MP3", "20250101.mp3"),
            "项目讨论.mp3"
        );
        assert_eq!(export_filename("讨论.wav", "20250101.mp3"), "讨论.wav.mp3");
    }

    #[test]
    fn missing_title_retains_original_name() {
        for title in ["", "  ", "..."] {
            assert_eq!(export_filename(title, "original.mp3"), "original.mp3");
        }
    }

    #[test]
    fn titles_cannot_create_paths_or_windows_reserved_names() {
        assert_eq!(export_filename("../会议:一?\n", "r.mp3"), ".._会议_一_.mp3");
        assert_eq!(export_filename("CON", "r.mp3"), "_CON.mp3");
        assert_eq!(export_filename("lpt1.notes", "r.mp3"), "_lpt1.notes.mp3");
        assert_eq!(export_filename("会议. ", "r.mp3"), "会议.mp3");
    }

    #[test]
    fn long_unicode_titles_leave_room_for_collision_suffix() {
        let name = export_filename(&"会".repeat(100), "r.mp3");
        assert_eq!(name.len(), 184);
        assert!(name.ends_with(".mp3"));
    }
}
