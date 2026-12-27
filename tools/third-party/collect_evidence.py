"""Collect and verify license evidence from locked Cargo sources."""
from collections import defaultdict, deque
import hashlib
import json
import re
import tarfile
from pathlib import Path, PurePosixPath

TEXT_PREFIX = re.compile(r'^(LICENSE|LICENCE|COPYING|COPYRIGHT|NOTICE)(?:$|[._-])', re.I)


class SourceMismatch(ValueError):
    pass


def sha256(data):
    return hashlib.sha256(data).hexdigest()


def classify(metadata):
    """Conservative reachability roles; root dev only, macros execute on host."""
    packages = {p['id']: p for p in metadata['packages']}
    nodes = {n['id']: n for n in metadata['resolve']['nodes']}
    root = metadata['resolve']['root']
    roles = defaultdict(set)
    pending = deque([(root, 'runtime-candidate')])
    while pending:
        package_id, role = pending.popleft()
        if role in roles[package_id]:
            continue
        roles[package_id].add(role)
        for edge in nodes.get(package_id, {}).get('deps', []):
            for kind in edge['dep_kinds']:
                dependency_kind = kind['kind']
                if dependency_kind == 'dev':
                    if package_id == root and role == 'runtime-candidate':
                        pending.append((edge['pkg'], 'dev'))
                    continue
                macro = any('proc-macro' in target['kind'] for target in packages[edge['pkg']]['targets'])
                next_role = role
                if role == 'runtime-candidate' and (dependency_kind == 'build' or macro):
                    next_role = 'host-build'
                pending.append((edge['pkg'], next_role))
    return dict(roles)


def collect_texts(package, lock, output):
    """Copy every named upstream text, including nested/vendored notices."""
    key = (package['name'], package['version'], package['source'])
    expected = lock.get(key)
    root = Path(package['manifest_path']).parent
    if not expected or root.name != f"{package['name']}-{package['version']}":
        raise SourceMismatch('Registry name/version/source does not match lock')
    checksum_file = root / '.cargo-checksum.json'
    originals = []
    verification = 'cargo-file-checksum-manifest'
    if checksum_file.is_file():
        checksums = json.loads(checksum_file.read_text())
        if checksums.get('package') != expected:
            raise SourceMismatch('Registry package checksum does not match lock')
        for source in sorted(root.rglob('*')):
            if not TEXT_PREFIX.match(source.name):
                continue
            if source.is_symlink():
                raise SourceMismatch('Refusing symlink license/notice')
            if not source.is_file():
                continue
            relative = source.relative_to(root).as_posix()
            data = source.read_bytes()
            if checksums.get('files', {}).get(relative) != sha256(data):
                raise SourceMismatch('Upstream text checksum mismatch: ' + relative)
            originals.append((relative, data))
    else:
        archive = root.parents[2] / 'cache' / root.parent.name / (root.name + '.crate')
        if not archive.is_file():
            return [], ['no-checksum-manifest-or-cached-archive']
        if archive.is_symlink() or sha256(archive.read_bytes()) != expected:
            raise SourceMismatch('Cached archive checksum does not match lock')
        verification = 'locked-cached-archive-sha256'
        with tarfile.open(archive, 'r:gz') as stream:
            seen = set()
            for member in stream:
                parts = PurePosixPath(member.name).parts
                if not parts or parts[0] != root.name or '..' in parts or member.name.startswith('/') or member.issym() or member.islnk():
                    raise SourceMismatch('Unsafe archive member')
                if not member.isfile() or not TEXT_PREFIX.match(parts[-1]):
                    continue
                relative = PurePosixPath(*parts[1:]).as_posix()
                if relative in seen:
                    raise SourceMismatch('Duplicate archive text path')
                seen.add(relative)
                data = stream.extractfile(member).read()
                cached_text = root / relative
                if cached_text.is_symlink() or (cached_text.is_file() and cached_text.read_bytes() != data):
                    raise SourceMismatch('Cached text differs from locked archive')
                originals.append((relative, data))
    files = []
    for relative, data in sorted(originals):
        destination = Path('texts') / f"{package['name']}-{package['version']}" / relative
        path = output / destination
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(data)
        files.append({'upstreamPath': relative, 'path': destination.as_posix(),
                      'bytes': len(data), 'sha256': sha256(data), 'verifiedBy': verification,
                      'kind': 'license-metadata' if Path(relative).suffix.lower() == '.spdx' else 'upstream-text'})
    gaps = [] if any(f['kind'] == 'upstream-text' for f in files) else ['no-license-or-notice-named-file']
    return files, gaps


def package_key(package):
    prefix = 'registry' if package.get('source') else 'project'
    return f"{prefix}:{package['name']}@{package['version']}"


def validate_supplemental(metadata, locked, root):
    """Validate only frozen local linkage/material; URLs are reviewed evidence."""
    manifest_path = root / 'manifest.json'
    if not manifest_path.is_file():
        return {}
    manifest = json.loads(manifest_path.read_text())
    if manifest.get('schemaVersion') != 1:
        raise SourceMismatch('Unsupported supplemental manifest')
    packages = {package_key(p): p for p in metadata['packages']}
    result = {}
    for entry in manifest['entries']:
        identity = entry['package']
        if identity not in packages or identity in result:
            raise SourceMismatch('Supplemental exact package missing or duplicated')
        package = packages[identity]
        expected = locked.get((package['name'], package['version'], package.get('source')))
        if not expected or entry['lockChecksum'] != expected:
            raise SourceMismatch('Supplemental lock checksum mismatch')
        if entry.get('licenseExpression', package.get('license')) != package.get('license'):
            raise SourceMismatch('Supplemental license expression mismatch')
        package_root = Path(package['manifest_path']).parent
        archive = package_root.parents[2] / 'cache' / package_root.parent.name / (package_root.name + '.crate')
        if archive.is_symlink() or not archive.is_file() or sha256(archive.read_bytes()) != expected:
            raise SourceMismatch('Supplemental cached archive mismatch')
        with tarfile.open(archive, 'r:gz') as stream:
            member = stream.getmember(package_root.name + '/.cargo_vcs_info.json')
            if not member.isfile():
                raise SourceMismatch('Supplemental archive VCS is not a file')
            vcs = json.loads(stream.extractfile(member).read())
        if vcs['git']['sha1'] != entry['vcsCommit'] or vcs.get('path_in_vcs', '') != entry['pathInVcs']:
            raise SourceMismatch('Supplemental archive VCS mismatch')
        texts = []
        for text in entry['texts']:
            relative = PurePosixPath(text['path'])
            source = root / text['path']
            if relative.is_absolute() or '..' in relative.parts or source.is_symlink() or not source.resolve().is_relative_to(root.resolve()):
                raise SourceMismatch('Unsafe supplemental text path')
            if text['kind'] not in ('upstream-license-guidance', 'upstream-license-text', 'upstream-license-notice'):
                raise SourceMismatch('Unsupported supplemental material kind')
            data = source.read_bytes()
            if len(data) != text['bytes'] or sha256(data) != text['sha256']:
                raise SourceMismatch('Supplemental text hash mismatch')
            texts.append({**text, 'repositoryPath': 'docs/legal/supplemental/' + text['path']})
        if not texts:
            raise SourceMismatch('Empty supplemental material mapping')
        guidance_only = all(text['kind'] == 'upstream-license-guidance' for text in texts)
        result[identity] = {'supplementalStatus': 'exact-source-guidance-verified' if guidance_only else 'exact-source-text-verified',
                            'supplementalVcs': {'commit': entry['vcsCommit'], 'pathInVcs': entry['pathInVcs']},
                            'supplementalTexts': texts, 'supplementalPending': entry['pending']}
    return result
