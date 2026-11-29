#!/usr/bin/env python3
"""Keep active product automation native and local workflow references valid."""
from pathlib import Path
import json
import re
import tomllib

ROOT = Path(__file__).resolve().parents[2]
WORKFLOWS = ROOT / '.github/workflows'
REQUIRED = (
    'gpui-windows-beta.yml', 'gpui-unix-beta.yml', 'gpui-android-smoke.yml',
    'gpui-ios-management.yml', 'gpui-windows-surface.yml', 'management.yml',
    'gpui-release.yml',
)
RETIRED = (
    'bridge.yml', 'flutter-build.yml', 'flutter-ci.yml', 'flutter-nightly.yml',
    'flutter-tag.yml', 'mobile-beta.yml', 'ios-beta.yml', 'playground.yml', 'fdroid.yml',
)
RETIRED_ENTRYPOINTS = ('build.py', 'res/osx-dist.sh', 'res/bump.sh')
SDK = re.compile(
    r'flutter-action|flutter_rust_bridge_codegen|(?-i:flutter/)|'
    r'\bflutter\s+(?:pub|build|test|analyze)\b|--flutter\b', re.I,
)


def check_native_ports():
    manifest = json.loads((ROOT / 'vcpkg.json').read_text())
    configuration = manifest['vcpkg-configuration']
    if configuration.get('default-registry', 'builtin') is not None:
        raise ValueError('Native dependencies must resolve from the repository ports')
    ports = {p.parent.name: p.parent for overlay in configuration['overlay-ports']
             for p in (ROOT / overlay).glob('*/vcpkg.json')}
    dependencies = list(manifest['dependencies'])
    for feature in manifest.get('features', {}).values():
        dependencies.extend(feature.get('dependencies', ()))
    loaded = set()
    while dependencies:
        dependency = dependencies.pop()
        name = dependency if isinstance(dependency, str) else dependency['name']
        if name in loaded:
            continue
        port = ports.get(name)
        if port is None:
            raise ValueError(f'Missing repository native port: {name}')
        loaded.add(name)
        recipe = (port / 'portfile.cmake').read_text()
        if re.search(r'vcpkg_from_(?:git|github)\s*\(', recipe):
            raise ValueError(f'Native port retrieves its source from a registry: {name}')
        if 'vcpkg_download_distfile(' in recipe and name != 'vcpkg-make':
            raise ValueError(f'Native port downloads its source: {name}')
        for archive in re.findall(r'ARCHIVE "\$\{CURRENT_PORT_DIR\}/([^"]+)"', recipe):
            if not (port / archive).is_file():
                raise ValueError(f'Missing repository source archive: {name}/{archive}')
        metadata = json.loads((port / 'vcpkg.json').read_text())
        dependencies.extend(metadata.get('dependencies', ()))
        for feature in metadata.get('features', {}).values():
            dependencies.extend(feature.get('dependencies', ()))


def check():
    check_native_ports()
    manifest = tomllib.loads((ROOT / 'Cargo.toml').read_text())
    for product in ('apps/desktop', 'apps/mobile'):
        if (product not in manifest['workspace']['members']
                or 'workspace' in tomllib.loads((ROOT / product / 'Cargo.toml').read_text())
                or (ROOT / product / 'Cargo.lock').exists()):
            raise ValueError(f'Product must share the core workspace and Cargo.lock: {product}')
    features = manifest['features']
    pending, enabled = list(features.get('default', ())), set()
    while pending:
        feature = pending.pop()
        if feature in enabled:
            continue
        enabled.add(feature)
        dependency = feature.removeprefix('dep:').split('/', 1)[0].rstrip('?')
        if dependency in {'flutter', 'flutter_rust_bridge', 'flutter_rust_bridge_macros', 'dart-sys'}:
            raise ValueError(f'Legacy UI enabled by Cargo defaults: {feature}')
        pending.extend(features.get(feature, ()))
    if 'gpui-session' not in enabled:
        raise ValueError('Cargo defaults must select the native GPUI session')
    if 'udp-media' not in enabled or 'experimental-quic' in enabled:
        raise ValueError('Product defaults must use TCP control and UDP media without QUIC')
    for entrypoint in RETIRED_ENTRYPOINTS:
        if (ROOT / entrypoint).exists():
            raise ValueError(f'Retired build entrypoint is present: {entrypoint}')
    for name in REQUIRED:
        if not (WORKFLOWS / name).is_file():
            raise ValueError(f'Missing native product workflow: {name}')
    for name in RETIRED:
        if (WORKFLOWS / name).exists():
            raise ValueError(f'Retired UI workflow is active: {name}')
    for path in sorted((*WORKFLOWS.glob('*.yml'), *WORKFLOWS.glob('*.yaml'))):
        text = path.read_text()
        if SDK.search(text):
            raise ValueError(f'Legacy UI toolchain in active workflow: {path.name}')
        for reference in re.findall(r'uses:\s*(\./[^\s#]+)', text):
            target = ROOT / reference
            if not (target.is_file() or (target / 'action.yml').is_file()
                    or (target / 'action.yaml').is_file()):
                raise ValueError(f'Missing local workflow/action: {path.name}: {reference}')
    print('Native GPUI workflows and local references validated.')


if __name__ == '__main__':
    check()
