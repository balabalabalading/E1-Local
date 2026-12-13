use e1_desktop_core::RecordingStat;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::fs::{self, File, Metadata, OpenOptions};
use std::io::{self, Read};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

/// Identity captured from the selected copy when requesting confirmation.
/// These values and the file contents are checked against the currently
/// configured archive directory and the open file on the Mac.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct LocalBackup {
    pub(super) directory: PathBuf,
    pub(super) filename: String,
    pub(super) device: u64,
    pub(super) directory_inode: u64,
    pub(super) file_inode: u64,
    pub(super) volume_id: Option<String>,
}

impl LocalBackup {
    pub(super) fn path(&self, archive: &Path) -> Option<PathBuf> {
        let leaf = Path::new(&self.filename);
        if !archive.is_absolute()
            || self.directory != archive
            || leaf.file_name() != Some(leaf.as_os_str())
            || leaf.components().count() != 1
            || !self.directory_current()
        {
            return None;
        }
        Some(archive.join(leaf))
    }

    fn directory_current(&self) -> bool {
        !e1_transfer::volume_missing(&self.directory)
            && fs::symlink_metadata(&self.directory).is_ok_and(|info| {
                info.is_dir() && info.dev() == self.device && info.ino() == self.directory_inode
            })
    }

    fn file_current(&self, info: &Metadata, size: u64) -> bool {
        info.is_file()
            && info.dev() == self.device
            && info.ino() == self.file_inode
            && info.len() == size
    }

    pub(super) fn verify(
        &self,
        archive: &Path,
        expected: &RecordingStat,
        cancelled: &dyn Fn() -> bool,
    ) -> io::Result<VerifiedBackup<'_>> {
        let path = self.path(archive).ok_or_else(changed)?;
        let mut file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(&path)?;
        let before = file.metadata()?;
        if !self.file_current(&before, expected.size)
            || self.volume_id.as_ref().is_some_and(|id| {
                volume_id(&file).is_none_or(|actual| !id.eq_ignore_ascii_case(&actual))
            })
        {
            return Err(changed());
        }
        let mut hash = Sha256::new();
        let mut remaining = expected.size;
        let mut buffer = vec![0_u8; 256 * 1024];
        while remaining > 0 {
            if cancelled() {
                return Err(io::ErrorKind::Interrupted.into());
            }
            let count = remaining.min(buffer.len() as u64) as usize;
            file.read_exact(&mut buffer[..count])?;
            hash.update(&buffer[..count]);
            remaining -= count as u64;
        }

        let verified = VerifiedBackup {
            descriptor: file,
            initial: before,
            proof: self,
            path,
        };
        if format!("{:x}", hash.finalize()) != expected.sha256 || !verified.still_current() {
            return Err(changed());
        }
        Ok(verified)
    }
}

pub(super) struct VerifiedBackup<'a> {
    descriptor: File,
    initial: Metadata,
    proof: &'a LocalBackup,
    path: PathBuf,
}

impl VerifiedBackup<'_> {
    // The descriptor keeps the checked file and volume in use. The path
    // comparison detects forced detach, rename or replacement and the
    // timestamps detect writes after the digest check.
    pub(super) fn still_current(&self) -> bool {
        let same_version = |now: Metadata| {
            self.proof.file_current(&now, self.initial.len())
                && now.mtime() == self.initial.mtime()
                && now.mtime_nsec() == self.initial.mtime_nsec()
                && now.ctime() == self.initial.ctime()
                && now.ctime_nsec() == self.initial.ctime_nsec()
        };
        self.proof.directory_current()
            && self.descriptor.metadata().is_ok_and(same_version)
            && fs::symlink_metadata(&self.path).is_ok_and(same_version)
    }
}

fn changed() -> io::Error {
    io::ErrorKind::InvalidData.into()
}

#[cfg(target_os = "macos")]
fn volume_id(file: &File) -> Option<String> {
    use std::os::fd::AsRawFd;

    #[repr(C)]
    struct Volume {
        len: u32,
        uuid: [u8; 16],
    }
    let mut attrs = libc::attrlist {
        bitmapcount: libc::ATTR_BIT_MAP_COUNT,
        reserved: 0,
        commonattr: 0,
        volattr: libc::ATTR_VOL_INFO | libc::ATTR_VOL_UUID,
        dirattr: 0,
        fileattr: 0,
        forkattr: 0,
    };
    let mut output = Volume {
        len: 0,
        uuid: [0; 16],
    };
    // Both buffers are valid for the duration of fgetattrlist, which fills
    // the volume UUID for this file descriptor.
    let status = unsafe {
        libc::fgetattrlist(
            file.as_raw_fd(),
            std::ptr::from_mut(&mut attrs).cast(),
            std::ptr::from_mut(&mut output).cast(),
            std::mem::size_of::<Volume>(),
            0,
        )
    };
    if status != 0 || (output.len as usize) < std::mem::size_of::<Volume>() {
        return None;
    }
    let mut result = String::with_capacity(36);
    use std::fmt::Write;
    for (index, byte) in output.uuid.into_iter().enumerate() {
        if matches!(index, 4 | 6 | 8 | 10) {
            result.push('-');
        }
        write!(result, "{byte:02x}").expect("format UUID");
    }
    Some(result)
}

#[cfg(not(target_os = "macos"))]
fn volume_id(_: &File) -> Option<String> {
    None
}
