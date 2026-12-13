use super::*;
use crate::{Lifecycle, TransportMode};
use std::{fs, path::PathBuf, process::Command};

const MP3: &[u8] = b"verified mp3 sample";
const WAVE: &[u8] = b"associated waveform";
const TARGET: &str = "/sdcard/user/2026.12/spoken.mp3";
const WAVE_TARGET: &str = "/sdcard/user/2026.12/wave-info.wav";

fn sql(cfg: &Config, sql: &str) -> String {
    let output = Command::new("/usr/bin/sqlite3")
        .args(["-batch", "-bail", "-init", "/dev/null"])
        .arg(&cfg.database)
        .arg(sql)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap()
}
fn fixture(with_wave: bool) -> (tempfile::TempDir, Config, PathBuf, PathBuf, String) {
    let temp = tempfile::tempdir().unwrap();
    let temp_root = temp.path().canonicalize().unwrap();
    let cfg = Config {
        bind: "127.0.0.1:0".into(),
        token_file: temp_root.join("token"),
        database: temp_root.join("record.db"),
        recording_root: temp_root.join("sdcard"),
        arecord: PathBuf::new(),
        mic_device: "".into(),
        lifecycle: Lifecycle::Temporary,
        interface: None,
        transport: TransportMode::Tls,
        tls_cert: None,
        tls_key: None,
    };
    let parent = cfg.recording_root.join("user/2026.12");
    fs::create_dir_all(&parent).unwrap();
    let mp3 = parent.join("spoken.mp3");
    let wav = parent.join("wave-info.wav");
    fs::write(&mp3, MP3).unwrap();
    if with_wave {
        fs::write(&wav, WAVE).unwrap();
    }
    let wave = if with_wave { WAVE_TARGET } else { "" };
    sql(&cfg, &format!(
        "{} INSERT INTO record_table(id,userId,createTime,titleName,playbackPath,waveFormPath,waveFormDuration,storageType,newState)
          VALUES(1,'user','2026-12-01','测试''标题','{TARGET}','{wave}',3,0,1);",
        fixture_schema(),
    ));
    let digest = crate::sha256(&mp3).unwrap();
    (temp, cfg, mp3, wav, digest)
}
#[test]
fn moves_only_matching_mp3_and_associated_wave_and_allows_repeat() {
    for with_wave in [false, true] {
        let (_temp, cfg, mp3, wav, digest) = fixture(with_wave);
        move_recording(&cfg, 1, MP3.len() as u64, &digest).unwrap();
        assert_eq!(sql(&cfg, "SELECT count(*) FROM record_table"), "0\n");
        assert!(!mp3.exists());
        assert!(!wav.exists());
        let archive = cfg.recording_root.join(AREA).join(format!("1-{digest}"));
        assert_eq!(fs::read(archive.join("record.mp3")).unwrap(), MP3);
        if with_wave {
            assert_eq!(fs::read(archive.join("wave.wav")).unwrap(), WAVE);
        }
        assert!(archive.join("row.sql").exists());
        move_recording(&cfg, 1, MP3.len() as u64, &digest).unwrap();
    }
}
#[test]
fn version_mismatch_keeps_recording_and_row() {
    let (_temp, cfg, mp3, wav, digest) = fixture(true);
    assert!(move_recording(&cfg, 1, MP3.len() as u64 + 1, &digest).is_err());
    assert_eq!(sql(&cfg, "SELECT count(*) FROM record_table"), "1\n");
    assert_eq!(fs::read(mp3).unwrap(), MP3);
    assert_eq!(fs::read(wav).unwrap(), WAVE);
}

fn stage_fixture(cfg: &Config, digest: &str, committed: bool) -> (Trash, Plan) {
    let area = Trash::open(&cfg.recording_root).unwrap();
    let mut index = Index::open(cfg).unwrap();
    let entries = [
        area.entry(TARGET, AudioKind::Recording).unwrap(),
        area.entry(WAVE_TARGET, AudioKind::Wave).unwrap(),
    ];
    let ids = entries
        .iter()
        .map(|entry| file_identity(&entry.dir.file(&entry.name).unwrap()).unwrap())
        .collect::<Vec<_>>();
    let row = index.row_image(1).unwrap();
    let plan = Plan {
        id: 1,
        bytes: MP3.len() as u64,
        digest: digest.into(),
        row_digest: hash_bytes(row.as_bytes()),
        files: entries
            .iter()
            .zip(&ids)
            .map(|(entry, id)| ArchivedFile {
                path: entry.raw.clone(),
                dev: id.dev,
                inode: id.inode,
            })
            .collect(),
    };
    area.stage(&plan, &row, &entries, &ids).unwrap();
    index.delete(1).unwrap();
    if committed {
        index.commit().unwrap();
    }
    drop(index);
    (area, plan)
}

#[test]
fn recovers_interruption_before_sqlite_commit_without_losing_originals() {
    let (_temp, cfg, mp3, wav, digest) = fixture(true);
    let (area, _) = stage_fixture(&cfg, &digest, false);
    assert_eq!(fs::metadata(&mp3).unwrap().nlink(), 2);
    area.recover(&cfg).unwrap();
    assert_eq!(sql(&cfg, "SELECT count(*) FROM record_table"), "1\n");
    assert_eq!(fs::read(&mp3).unwrap(), MP3);
    assert_eq!(fs::read(&wav).unwrap(), WAVE);
    assert_eq!(fs::metadata(&mp3).unwrap().nlink(), 1);
    assert_eq!(fs::metadata(&wav).unwrap().nlink(), 1);
    assert!(!cfg.recording_root.join(AREA).join(PENDING).exists());
    drop(area);
    move_recording(&cfg, 1, MP3.len() as u64, &digest).unwrap();
}

#[test]
fn recovers_commit_interruption_between_mp3_move_and_wave_move() {
    let (_temp, cfg, mp3, wav, digest) = fixture(true);
    let (area, plan) = stage_fixture(&cfg, &digest, true);
    let pending = area.storage.dir(PENDING).unwrap();
    let entry = area.entry(TARGET, AudioKind::Recording).unwrap();
    // Simulate the original path already renamed, but a crash before removing
    // its temporary link. The wave still has its original path.
    entry
        .dir
        .rename(&entry.name, &pending, entry.kind.moved())
        .unwrap();
    entry.dir.sync().unwrap();
    pending.sync().unwrap();
    assert!(!mp3.exists() && wav.exists());
    assert_eq!(sql(&cfg, "SELECT count(*) FROM record_table"), "0\n");
    area.recover(&cfg).unwrap();
    assert!(!mp3.exists() && !wav.exists());
    let saved = area.storage.dir(&format!("1-{digest}")).unwrap();
    let recovered = read_plan(&saved).unwrap();
    assert_eq!(recovered.encode(), plan.encode());
    assert_eq!(
        verify_archive(&saved, &recovered)
            .unwrap()
            .iter()
            .map(|id| id.links)
            .collect::<Vec<_>>(),
        [1, 1]
    );
}

#[test]
fn refuses_outside_paths_symlinks_hardlinks_references_busy_rows_and_unknown_schema() {
    use std::os::unix::fs::symlink;
    for variant in 0..8 {
        let (_temp, cfg, mp3, wav, digest) = fixture(true);
        let neighbor = cfg.recording_root.join("neighbor.mp3");
        fs::write(&neighbor, b"outside known audio layout").unwrap();
        match variant {
            0 => {
                sql(
                    &cfg,
                    "UPDATE record_table SET playbackPath='/sdcard/user/2026.12/../../neighbor.mp3'",
                );
            }
            1 => {
                fs::remove_file(&mp3).unwrap();
                symlink(&neighbor, &mp3).unwrap();
            }
            2 => {
                fs::hard_link(&wav, cfg.recording_root.join("shared-wave.wav")).unwrap();
            }
            3 => {
                sql(
                    &cfg,
                    "INSERT INTO record_table(id,playbackPath) VALUES(2,'/sdcard//user/2026.12/wave-info.wav')",
                );
            }
            4 => {
                sql(
                    &cfg,
                    "INSERT INTO result_table(sessionId,userId) VALUES(1,'user')",
                );
            }
            5 => {
                sql(&cfg, "UPDATE record_table SET newState=0");
            }
            6 => {
                sql(&cfg, "ALTER TABLE record_table ADD COLUMN futureField TEXT");
            }
            7 => {
                sql(
                    &cfg,
                    "CREATE TRIGGER unknownDelete AFTER DELETE ON record_table BEGIN DELETE FROM result_table; END;",
                );
            }
            _ => unreachable!(),
        }
        assert!(
            move_recording(&cfg, 1, MP3.len() as u64, &digest).is_err(),
            "variant {variant}"
        );
        assert_eq!(
            sql(&cfg, "SELECT count(*) FROM record_table WHERE id=1"),
            "1\n"
        );
        assert!(mp3.exists() && wav.exists());
        assert_eq!(fs::read(&neighbor).unwrap(), b"outside known audio layout");
        assert_eq!(fs::read(&wav).unwrap(), WAVE);
    }
}

#[test]
fn protected_area_has_single_writer_and_refuses_alias() {
    use std::os::unix::fs::symlink;
    let (_temp, cfg, _, _, digest) = fixture(false);
    let area = Trash::open(&cfg.recording_root).unwrap();
    assert_eq!(
        move_recording(&cfg, 1, MP3.len() as u64, &digest),
        Err("another recording trash is running".into())
    );
    assert_eq!(sql(&cfg, "SELECT count(*) FROM record_table"), "1\n");
    drop(area);
    let (_temp, cfg, _, _, digest) = fixture(false);
    let alias = cfg.recording_root.join("user");
    symlink(&alias, cfg.recording_root.join(AREA)).unwrap();
    assert!(move_recording(&cfg, 1, MP3.len() as u64, &digest).is_err());
    assert!(!alias.join(".lock").exists());
    assert_eq!(sql(&cfg, "SELECT count(*) FROM record_table"), "1\n");
}

#[test]
fn interrupted_commit_never_moves_a_replacement_file() {
    let (_temp, cfg, mp3, wav, digest) = fixture(true);
    let (area, plan) = stage_fixture(&cfg, &digest, true);
    // Replace the original name before the recovered cleanup. The private
    // hard link still holds the audio of the committed target.
    fs::remove_file(&mp3).unwrap();
    fs::write(&mp3, b"subsequent recording").unwrap();
    assert!(area.recover(&cfg).is_err());
    assert_eq!(fs::read(&mp3).unwrap(), b"subsequent recording");
    assert_eq!(fs::read(&wav).unwrap(), WAVE);
    let pending = area.storage.dir(PENDING).unwrap();
    assert!(verify_archive(&pending, &plan).is_ok());
}

#[test]
fn archived_row_restores_binary_and_text_metadata_in_an_independent_index() {
    let (_temp, cfg, _, _, digest) = fixture(false);
    sql(
        &cfg,
        "UPDATE record_table SET titleName=CAST(X'610062' AS TEXT), aiTagData=X'00FF1818', memoResult='text''; DROP TABLE result_table;'",
    );
    let before = sql(
        &cfg,
        "SELECT typeof(titleName),hex(titleName),typeof(aiTagData),hex(aiTagData),hex(memoResult) FROM record_table",
    );
    move_recording(&cfg, 1, MP3.len() as u64, &digest).unwrap();
    let archived = fs::read_to_string(
        cfg.recording_root
            .join(AREA)
            .join(format!("1-{digest}"))
            .join(ROW_IMAGE),
    )
    .unwrap();
    // Recovery here deliberately uses a separate synthetic database. The app
    // never executes archived SQL or inserts rows during normal operation.
    let restored = Config {
        database: cfg.database.with_file_name("restored.db"),
        ..cfg
    };
    sql(&restored, &(fixture_schema() + &archived));
    assert_eq!(
        sql(
            &restored,
            "SELECT typeof(titleName),hex(titleName),typeof(aiTagData),hex(aiTagData),hex(memoResult) FROM record_table"
        ),
        before
    );
    assert_eq!(sql(&restored, "SELECT count(*) FROM result_table"), "0\n");
}

#[cfg(target_os = "linux")]
#[test]
fn open_audio_is_left_untouched() {
    let (_temp, cfg, mp3, _, digest) = fixture(false);
    let _playing = File::open(&mp3).unwrap();
    assert_eq!(
        move_recording(&cfg, 1, MP3.len() as u64, &digest),
        Err("recording audio is in use on E1".into())
    );
    assert_eq!(fs::read(&mp3).unwrap(), MP3);
    assert_eq!(sql(&cfg, "SELECT count(*) FROM record_table"), "1\n");
}

#[test]
fn known_preflight_refusals_keep_the_recording_and_associated_files() {
    for (sql_change, response) in [
        (
            "INSERT INTO result_table (sessionId, text) VALUES(1,'transcript')",
            "TRASH_REJECTED LINKED_TRANSCRIPT",
        ),
        (
            "ALTER TABLE record_table ADD COLUMN firmware_extension",
            "TRASH_REJECTED UNSUPPORTED_INDEX",
        ),
        (
            "UPDATE record_table SET waveFormPath='/sdcard/other/2026.12/wav-file.wav' WHERE id=1",
            "TRASH_REJECTED UNSUPPORTED_STORAGE",
        ),
    ] {
        let (_temp, cfg, mp3, wav, digest) = fixture(true);
        sql(&cfg, sql_change);
        let transcript = sql(&cfg, "SELECT text FROM result_table WHERE sessionId=1");
        assert_eq!(
            move_recording_with_outcome(&cfg, 1, MP3.len() as u64, &digest),
            Err(response)
        );
        assert_eq!(fs::read(mp3).unwrap(), MP3);
        assert_eq!(fs::read(wav).unwrap(), WAVE);
        assert_eq!(sql(&cfg, "SELECT count(*) FROM record_table"), "1\n");
        assert_eq!(
            sql(&cfg, "SELECT text FROM result_table WHERE sessionId=1"),
            transcript
        );
    }
}

#[test]
fn recovery_after_a_commit_does_not_claim_there_was_no_change() {
    let (_temp, cfg, mp3, wav, digest) = fixture(true);
    let (area, plan) = stage_fixture(&cfg, &digest, true);
    fs::remove_file(&mp3).unwrap();
    fs::write(&mp3, b"replacement recording").unwrap();
    drop(area);
    assert_eq!(
        move_recording_with_outcome(&cfg, 1, MP3.len() as u64, &digest),
        Err("TRASH_UNCONFIRMED")
    );
    let area = Trash::open(&cfg.recording_root).unwrap();
    assert!(verify_archive(&area.storage.dir(PENDING).unwrap(), &plan).is_ok());
    assert_eq!(fs::read(mp3).unwrap(), b"replacement recording");
    assert_eq!(fs::read(wav).unwrap(), WAVE);
}
