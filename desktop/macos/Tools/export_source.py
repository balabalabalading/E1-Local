#!/usr/bin/env python3
"""Export a native-only source zip from a committed tree. Never publishes anything."""
import argparse
import hashlib
from pathlib import Path, PurePosixPath
import posixpath
import re
import subprocess
import zipfile

ROOT = Path(__file__).resolve().parents[3]
AGENT = 'device/service/vendor/e1-wifi-agent-tls-linux-aarch64'
AGENT_HASH = '4af9ed56a3af3e4640feba59665902678888176f0ecfc8a06f6bc43b8ec48244'
VIDEO = 'desktop/macos/Resources/usb-guide.mp4'
VIDEO_HASH = '28c8cd8414407bf7697f854263322023fbef211287bc9df4317b254e9725f07e'
BUG_TEMPLATES = {'.github/ISSUE_TEMPLATE/bug_report.yml', '.github/ISSUE_TEMPLATE/bug_report.md'}
WINDOWS_BUILD = {'.gitattributes', '.github/workflows/native-windows.yml', 'global.json'}
WINDOWS_SOURCE = {'docs/development/native-windows.md'} | {
    'desktop/windows/Host/' + name for name in (
        'E1Local.csproj', 'app.manifest', 'App.xaml', 'App.xaml.cs', 'MainWindow.xaml',
        'MainWindow.xaml.cs', 'Native.cs', 'Diagnostics.cs', 'Desktop.cs',
        'Delivery.cs', 'Workspace.cs', 'Shortcuts.cs',
    )
} | {
    'desktop/windows/Tests/' + name for name in (
        'Contract.cs', 'Contract.csproj', 'Smoke.cs', 'Smoke.csproj', 'test_windows_source.py',
    )
}
DOCUMENTS = {
    'desktop/macos/Tools/Installer/Package.resolved', 'desktop/macos/Tools/Installer/THIRD-PARTY.md',
    VIDEO,
    'README.md', 'docs/README.md', 'docs/validation/udp-diagnostic.md', 'LICENSE', 'CONTRIBUTING.md', 'CHANGELOG.md', 'SECURITY.md', '.gitignore',
    '.github/ISSUE_TEMPLATE/feature_request.md',
    '.github/workflows/native-macos.yml', 'docs/development/native-macos.md', 'docs/validation/native-validation.md',
    'docs/legal/third-party-native.md', 'docs/images/menu.png', 'docs/images/guide-connect.png', 'docs/images/guide-files.png',
    'docs/images/guide-voice.png', 'docs/images/permissions.png', 'desktop/macos/GettingStarted.txt',
    'desktop/macos/ThirdParty/objc2-MIT.txt', 'desktop/macos/ThirdParty/musl-COPYRIGHT',
    'tools/third-party/collect_evidence.py', 'docs/legal/supplemental/manifest.json',
}
MODULES = ('desktop/audio/', 'desktop/core/', 'desktop/macos/', 'desktop/microphone/',
           'desktop/runtime/', 'desktop/service/', 'desktop/transfer/', 'desktop/usb/',
           'device/e1_wifi_agent/', 'device/service/', 'shared/pairing/', 'shared/tls/', 'shared/voice/')
SUPPLEMENTS = 'docs/legal/supplemental/texts/'
LINK = re.compile(r"""(?:\]\(|\bsrc=["'])([^"')\s]+)""")
PRIVATE = re.compile(rb"/" rb"""Users/[^/\s'"<>]+/|-----BEGIN (?:[A-Z ]+ )?PRIVATE KEY-----|github_pat_[A-Za-z0-9_]{64,}""")


def selected(name):
    path = PurePosixPath(name)
    if path.is_absolute() or '..' in path.parts or str(path) != name:
        return False
    if name in WINDOWS_BUILD or name in WINDOWS_SOURCE:
        return True
    if name in DOCUMENTS or name in BUG_TEMPLATES or name in (AGENT, 'desktop/voice-profile.rs'):
        return True
    if any(part.startswith('.') or part in {'target', 'node_modules'} for part in path.parts):
        return False
    if name.startswith(SUPPLEMENTS):
        return path.name.startswith(('LICENSE', 'NOTICE', 'COPYING'))
    if not name.startswith(MODULES):
        return False
    return path.name in ('Cargo.toml', 'Cargo.lock', 'README.md') or path.suffix in {
        '.swift', '.rs', '.c', '.h', '.plist', '.sh', '.in', '.py', '.md',
    }


def validate(name, mode, data):
    if not selected(name) or mode not in {'100644', '100755'}:
        raise ValueError(f'Invalid source entry: {name}')
    if name == AGENT:
        if hashlib.sha256(data).hexdigest() != AGENT_HASH:
            raise ValueError('Unexpected E1 binary. Review its source before updating the allowlist.')
    elif name.endswith(('.sh', '.sh.in')) and b'\r' in data:
        raise ValueError(f'Expected LF line endings in {name}')
    elif name == VIDEO:
        if hashlib.sha256(data).hexdigest() != VIDEO_HASH:
            raise ValueError('Unexpected onboarding clip. Only the reviewed redacted export can be included.')
    elif name.endswith('.png'):
        if not data.startswith(b'\x89PNG\r\n\x1a\n'):
            raise ValueError(f'Invalid screenshot: {name}')
    elif b'\0' in data or PRIVATE.search(data):
        raise ValueError(f'Non-text source or private material in {name}')
    else:
        data.decode('utf-8')


def check_links(files):
    for path, data in files.items():
        if not path.endswith('.md') or path.startswith(SUPPLEMENTS):
            continue
        for link in LINK.findall(data.decode()):
            link = link.split('#')[0]
            if not link or link.startswith(('https://', 'http://', 'mailto:')):
                continue
            dest = posixpath.normpath(posixpath.join(posixpath.dirname(path), link))
            if dest not in files and not any(name.startswith(dest + '/') for name in files):
                raise ValueError(f'Broken link from {path} to {link}')


def git(*args):
    return subprocess.check_output(['git', '--no-optional-locks', *args], cwd=ROOT)


def read_commit(revision):
    commit = git('rev-parse', '--verify', '--end-of-options', revision + '^{commit}').decode().strip()
    files = {}
    modes = {}
    for row in git('ls-tree', '-rz', commit).split(b'\0'):
        if not row:
            continue
        info, name = row.decode().split('\t', 1)
        if selected(name):
            mode, _, oid = info.split()
            data = git('cat-file', 'blob', oid)
            validate(name, mode, data)
            files[name] = data
            modes[name] = int(mode, 8)
    missing = (DOCUMENTS | {AGENT, 'desktop/macos/Sources/App.swift', 'desktop/runtime/Cargo.lock'}) - set(files)
    if WINDOWS_BUILD.intersection(files):
        missing.update(WINDOWS_BUILD.difference(files))
    if WINDOWS_SOURCE.intersection(files):
        missing.update((WINDOWS_BUILD | WINDOWS_SOURCE).difference(files))
    for crate in ('microphone', 'runtime'):
        manifest = files.get(f'desktop/{crate}/Cargo.toml', b'')
        if b'../voice-profile.rs' in manifest and 'desktop/voice-profile.rs' not in files:
            missing.add('desktop/voice-profile.rs')
    if missing:
        raise ValueError(f'Missing source files: {sorted(missing)}')
    if not BUG_TEMPLATES.intersection(files):
        raise ValueError('Missing bug report template')
    check_links(files)
    return commit, files, modes


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('output', type=Path)
    parser.add_argument('--commit', default='HEAD')
    args = parser.parse_args()
    commit, files, modes = read_commit(args.commit)
    with zipfile.ZipFile(args.output, 'x', compression=zipfile.ZIP_DEFLATED) as archive:
        for name, data in sorted(files.items()):
            info = zipfile.ZipInfo('E1-Local/' + name, (2026, 1, 1, 0, 0, 0))
            info.create_system = 3
            info.external_attr = modes[name] << 16
            archive.writestr(info, data, compress_type=zipfile.ZIP_DEFLATED, compresslevel=9)
    print(f'{commit}  {len(files)} files  {hashlib.sha256(args.output.read_bytes()).hexdigest()}')


if __name__ == '__main__':
    main()
