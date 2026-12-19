"""Collect offline redistribution notices for the native Mac host and E1 agent.
Python 3.11+. No downloads; cargo metadata and text verification use the lockfiles.
"""
import argparse
import hashlib
import json
import runpy
import shutil
import subprocess
import tomllib
from pathlib import Path

repo = Path(__file__).resolve().parents[3]
tools = runpy.run_path(str(repo / 'desktop/app/tools/generate-third-party.py'))


def collect(folder, target, output):
    path = repo / folder
    lock = tomllib.loads((path / 'Cargo.lock').read_text())
    locked = {(p['name'], p['version'], p.get('source')): p.get('checksum') for p in lock['package']}
    data = json.loads(subprocess.check_output([
        'cargo', 'metadata', '--format-version', '1', '--locked', '--offline',
        '--manifest-path', str(path / 'Cargo.toml'), '--filter-platform', target
    ]))
    roles = tools['classify'](data)
    candidates = {tools['package_key'](p) for p in data['packages']
                  if 'runtime-candidate' in roles.get(p['id'], ())}
    src = repo / 'desktop/app/third-party/supplemental'
    manifest = json.loads((src / 'manifest.json').read_text())
    entries = [e for e in manifest['entries'] if e['package'] in candidates]
    subset = output / 'supplemental' / target
    subset.mkdir(parents=True)
    for entry in entries:
        for text in entry['texts']:
            path = Path(text['path'])
            origin = src / path
            if (path.is_absolute() or '..' in path.parts or origin.is_symlink()
                    or not origin.resolve().is_relative_to(src.resolve())):
                raise ValueError('Invalid supplemental path')
            (subset / path).parent.mkdir(parents=True, exist_ok=True)
            shutil.copyfile(origin, subset / path)
    manifest['entries'] = entries
    (subset / 'manifest.json').write_text(json.dumps(manifest, indent=2) + '\n')
    verified = tools['validate_supplemental'](data, locked, subset)
    result = []
    for p in sorted(data['packages'], key=tools['package_key']):
        if 'runtime-candidate' not in roles.get(p['id'], ()) or not p['source']:
            continue
        files, gaps = tools['collect_texts'](p, locked, output)
        name = f"{p['name']}-{p['version']}"
        checksum = locked[(p['name'], p['version'], p['source'])]
        package = dict(name=p['name'], version=p['version'], repository=p['repository'],
                       license=p['license'], sha256=checksum, texts=files, gaps=gaps,
                       upstream=f"https://static.crates.io/crates/{p['name']}/{name}.crate",
                       supplemental=verified.get(tools['package_key'](p)))
        if not p['license'] or not checksum:
            raise ValueError(f'Missing license or checksum for {name}')
        if 'MPL-' in p['license']:
            # Ship the corresponding unmodified source, even when offline.
            crate = Path(p['manifest_path']).parent
            source = crate.parents[2] / 'cache' / crate.parent.name / (name + '.crate')
            if source.is_symlink() or hashlib.sha256(source.read_bytes()).hexdigest() != checksum:
                raise ValueError(f'Locked MPL source mismatch for {name}')
            package['sourceArchive'] = f'sources/{name}.crate'
            (output / 'sources').mkdir(exist_ok=True)
            shutil.copyfile(source, output / package['sourceArchive'])
        result.append(package)
    return result


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('output', type=Path, help='New directory for notices')
    parser.add_argument('--host', default='aarch64-apple-darwin',
                        choices=('aarch64-apple-darwin', 'x86_64-apple-darwin'))
    args = parser.parse_args()
    args.output.mkdir(parents=True, exist_ok=False)
    table = {}
    for target, path in [(args.host, 'desktop/runtime'),
                         ('aarch64-unknown-linux-musl', 'device/e1_wifi_agent')]:
        table[target] = collect(path, target, args.output)
        missing = [p['name'] for p in table[target] if p['gaps'] and not p['supplemental']]
        print(target, len(table[target]), 'candidates. Unresolved sources:', missing)
        if missing:
            raise SystemExit('Missing upstream material. Inspect the locked dependencies.')
    (args.output / 'index.json').write_text(json.dumps(table, indent=2) + '\n')
    root = Path(subprocess.check_output(['rustc', '--print', 'sysroot'], text=True).strip())
    standard = root / 'share/doc/rust/COPYRIGHT-library.html'
    if not standard.is_file():
        raise SystemExit('Install rust-docs for the active toolchain to include Rust library notices.')
    material = repo / 'desktop/macos/ThirdParty'
    musl = material / 'musl-COPYRIGHT'
    if tools['sha256'](musl.read_bytes()) != 'f9bc4423732350eb0b3f7ed7e91d530298476f8fec0c6c427a1c04ade22655af':
        raise ValueError('musl notice mismatch')
    for source, path in [(standard, 'rust/COPYRIGHT-library.html'),
                         (musl, 'musl/COPYRIGHT'), (material / 'objc2-MIT.txt', 'objc2/MIT.txt')]:
        (args.output / path).parent.mkdir(exist_ok=True)
        shutil.copyfile(source, args.output / path)
    compiler = subprocess.check_output(['rustc', '--version'], text=True).strip()
    summary = [
        'E1 Local — third-party notices', '',
        'The project license applies only to original E1 Local code.',
        'This inventory conservatively covers normal dependencies of the two',
        'locked target graphs. Some optional code may be absent after linking.',
        'Paths below are relative to Contents/Resources/ThirdParty.',
        'Full texts, upstream NOTICE files and copyright statements are preserved.',
        'index.json records archive checksums, repository URLs and file digests.',
        'The source audit retains the original archive gaps and review metadata.',
        'Supplemental texts accompany the exact versions in supplemental/.', '',
        f'Rust standard library ({compiler}) — rust/COPYRIGHT-library.html',
        'musl 1.2.5 (E1 static runtime) — musl/COPYRIGHT',
        'objc2 family — objc2/MIT.txt plus the upstream license guidance below.',
        'For objc2-family crates with a license choice, we use the MIT option.',
        'For dasp_sample and yasna we use the supplied MIT text.',
        'For conjunctive licenses all relevant texts are supplied, including ring.',
        'Apple system frameworks, third-party voice input software and BlackHole are not distributed here.',
        'MPL-2.0: the unmodified corresponding source archive is provided below',
        'in .crate (tar.gz) format. Its contents remain available under MPL-2.0.',
    ]
    for target, packages in table.items():
        summary += ['', target, '']
        for package in packages:
            summary += [f"{package['name']} {package['version']}   {package['license']}",
                        '  ' + package['upstream']]
            for text in package['texts']:
                summary.append('  ' + text['path'])
            extra = package['supplemental'] or {}
            for text in extra.get('supplementalTexts', []):
                summary.append(f"  supplemental/{target}/{text['path']}")
            if 'sourceArchive' in package:
                summary.append('  Source: ' + package['sourceArchive'])
    (args.output / 'README.txt').write_text('\n'.join(summary) + '\n')


if __name__ == '__main__':
    main()
