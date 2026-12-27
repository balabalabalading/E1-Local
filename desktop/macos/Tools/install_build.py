"""Install a verified bundle on the same volume and retain one rollback copy."""
from pathlib import Path
import fcntl
import os
import shutil
import sys
import tempfile


def install(source: Path, destination: Path):
    # Independent worktrees may target the same local installation.
    fd = os.open(destination.parent, os.O_RDONLY | os.O_DIRECTORY)
    try:
        fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
        _replace(source, destination)
    finally:
        os.close(fd)


def _replace(source: Path, destination: Path):
    backup = destination.with_name(f'.{destination.name}.previous')
    marker = '.e1-build-backup'
    if destination.is_symlink() or (destination.exists() and not destination.is_dir()):
        raise FileExistsError(destination)
    if os.path.lexists(backup) and (
        backup.is_symlink() or not backup.is_dir() or
        set(os.listdir(backup)) != {marker, 'previous.bundle-backup'} or
        (backup / marker).is_symlink() or (backup / marker).read_text() != destination.name
    ):
        raise FileExistsError(backup)
    if not destination.exists():
        source.rename(destination)
        return
    # Never discard the old bundle until its replacement is in place.
    hold = Path(tempfile.mkdtemp(prefix='.e1-rollback.', dir=destination.parent))
    previous = hold / 'previous.bundle-backup'
    (hold / marker).write_text(destination.name)
    destination.rename(previous)
    try:
        source.rename(destination)
    except BaseException:
        previous.rename(destination)
        shutil.rmtree(hold)
        raise
    if backup.exists():
        shutil.rmtree(backup)
    hold.rename(backup)


if __name__ == '__main__':
    install(Path(sys.argv[1]), Path(sys.argv[2]))
