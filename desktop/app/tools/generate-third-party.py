#!/usr/bin/env python3
"""Offline evidence index, not a license chooser, SBOM or bundler (Python 3.11+)."""
import argparse
from collections import defaultdict, deque
import hashlib
import json
from pathlib import Path
import re
import subprocess
import tarfile
from pathlib import PurePosixPath
import tomllib

TARGET = 'aarch64-apple-darwin'
FEATURES = ['tauri/custom-protocol']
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
            texts.append({**text, 'repositoryPath': 'desktop/app/third-party/supplemental/' + text['path']})
        if not texts:
            raise SourceMismatch('Empty supplemental material mapping')
        guidance_only = all(text['kind'] == 'upstream-license-guidance' for text in texts)
        result[identity] = {'supplementalStatus': 'exact-source-guidance-verified' if guidance_only else 'exact-source-text-verified',
                            'supplementalVcs': {'commit': entry['vcsCommit'], 'pathInVcs': entry['pathInVcs']},
                            'supplementalTexts': texts, 'supplementalPending': entry['pending']}
    return result


def add_supplemental(record, mapping):
    # Do not remove archive gaps or blend repository evidence into archive texts.
    if record['id'] in mapping:
        record.update(mapping[record['id']])


def generate(metadata, lock_data, output, repo):
    output.mkdir(parents=True, exist_ok=False)
    locked = {(p['name'], p['version'], p.get('source')): p.get('checksum') for p in lock_data['package']}
    packages = {p['id']: p for p in metadata['packages']}
    nodes = {n['id']: n for n in metadata['resolve']['nodes']}
    roles = classify(metadata)
    supplemental = validate_supplemental(metadata, locked, repo / 'desktop/app/third-party/supplemental')
    records = []
    for package in sorted(packages.values(), key=lambda p: package_key(p)):
        package_roles = sorted(roles.get(package['id'], set()))
        if not package_roles:
            continue
        record = {'id': package_key(package), 'name': package['name'], 'version': package['version'],
                  'source': package.get('source'), 'repository': package.get('repository'),
                  'licenseExpression': package.get('license'), 'roles': package_roles,
                  'resolvedFeatures': nodes[package['id']]['features'],
                  'targets': sorted({kind for target in package['targets'] for kind in target['kind']}),
                  'hasBuildScript': any('custom-build' in target['kind'] for target in package['targets']),
                  'edges': [{'package': package_key(packages[edge['pkg']]), 'kinds': edge['dep_kinds']}
                            for edge in sorted(nodes[package['id']]['deps'], key=lambda e: package_key(packages[e['pkg']]))],
                  'texts': [], 'gaps': []}
        if (package.get('source') or '').startswith('registry+'):
            record['lockChecksum'] = locked.get((package['name'], package['version'], package['source']))
            record['archiveUrl'] = f"https://static.crates.io/crates/{package['name']}/{package['name']}-{package['version']}.crate"
            record['texts'], record['gaps'] = collect_texts(package, locked, output)
        elif package.get('source'):
            record['gaps'].append('unsupported-non-registry-source')
        else:
            record['gaps'].append('project-license-decision-outside-this-index')
        add_supplemental(record, supplemental)
        records.append(record)
    release = repo / 'desktop/app/src-tauri/target/release'
    evidence = []
    for name in ['e1-local-desktop', 'tauri', 'ring', 'unicode-ident']:
        target = ('bin-' if name == 'e1-local-desktop' else 'lib-') + name.replace('-', '_') + '.json'
        if name == 'e1-local-desktop':
            target = 'bin-e1-local-desktop.json'
        for path in sorted((release / '.fingerprint').glob(name + '-*/' + target)):
            fingerprint = json.loads(path.read_text())
            evidence.append({'package': name, 'features': json.loads(fingerprint['features'])})
    executable = release / 'bundle/macos/E1 Local.app/Contents/MacOS/e1-local-desktop'
    artifact = {'path': executable.relative_to(repo).as_posix(), 'sha256': sha256(executable.read_bytes())} if executable.is_file() else None
    index = {'schemaVersion': 2, 'target': TARGET, 'metadataFeatures': FEATURES,
             'root': package_key(packages[metadata['resolve']['root']]),
             'cargoLockSha256': sha256((repo / 'desktop/app/src-tauri/Cargo.lock').read_bytes()),
             'metadataCommand': ['cargo', 'metadata', '--manifest-path', 'desktop/app/src-tauri/Cargo.toml', '--locked', '--offline', '--filter-platform', TARGET, '--features', ','.join(FEATURES), '--format-version', '1'],
             'releaseArtifactObserved': artifact, 'releaseFingerprintFeaturesObserved': evidence,
             'supplementalManifest': {'repositoryPath': 'desktop/app/third-party/supplemental/manifest.json',
                                      'sha256': sha256((repo / 'desktop/app/third-party/supplemental/manifest.json').read_bytes())}
                                     if (repo / 'desktop/app/third-party/supplemental/manifest.json').is_file() else None,
             'limitations': [
                 'Cargo metadata includes unified features and test dependencies: conservative candidate graph, not a proven final binary closure.',
                 'runtime-candidate follows normal edges excluding proc-macro; host-build follows build/proc-macro paths; dev follows only root dev edges and their normal/build paths. Roles can overlap.',
                 'Roles are package-edge reachability, not compilation-unit roles. A runtime-candidate package may also contain a host build script (hasBuildScript); dev includes its host work.',
                 'Generated code, static libraries, Rust std/compiler-builtins, embedded ARM helper binaries and npm tooling are not proven covered by Cargo text collection.',
                 'Named files are conservatively collected recursively; nested/data/SPDX metadata may have narrower scope. Presence does not establish that every applicable license/attribution was found.',
                 'SPDX expressions are preserved verbatim. No OR branch is selected; AND obligations are not collapsed. No legal compliance or redistribution conclusion.',
                 'Text integrity uses the matching Cargo checksum manifest or verifies the exact cached .crate archive SHA-256 against Cargo.lock; no new download or independent remote provenance validation.',
                 'Not bundled, not a complete THIRD-PARTY-NOTICES/SBOM, not Windows/ARM acceptance; selectors and all listed gaps require separate review.'
             ], 'packages': records}
    (output / 'index.json').write_text(json.dumps(index, indent=2, ensure_ascii=False) + '\n')
    gaps = [{'package': r['id'], 'roles': r['roles'], 'gaps': r['gaps'],
             'supplementalStatus': r.get('supplementalStatus'),
             'supplementalPending': r.get('supplementalPending', [])} for r in records if r['gaps']]
    (output / 'gaps.json').write_text(json.dumps({'gaps': gaps, 'unresolvedScope': index['limitations']}, indent=2) + '\n')
    return index


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--output', type=Path, required=True, help='New directory only; never overwrites evidence')
    args = parser.parse_args()
    repo = Path(__file__).resolve().parents[3]
    lock = repo / 'desktop/app/src-tauri/Cargo.lock'
    before = lock.read_bytes()
    result = subprocess.run(['cargo', 'metadata', '--manifest-path', str(lock.with_name('Cargo.toml')), '--locked', '--offline', '--filter-platform', TARGET, '--features', ','.join(FEATURES), '--format-version', '1'], check=True, capture_output=True, text=True)
    metadata = json.loads(result.stdout)
    index = generate(metadata, tomllib.loads(before.decode()), args.output, repo)
    if lock.read_bytes() != before:
        raise SourceMismatch('Cargo lock changed during generation')
    third_party = [p for p in index['packages'] if p['source']]
    print(json.dumps({'packages': len(index['packages']), 'thirdPartyPackages': len(third_party),
                      'textFiles': sum(len(p['texts']) for p in third_party),
                      'missingTexts': [p['id'] for p in third_party if p['gaps']],
                      'roleCounts': {role: sum(role in p['roles'] for p in third_party) for role in ['runtime-candidate', 'host-build', 'dev']}}))


if __name__ == '__main__':
    main()
