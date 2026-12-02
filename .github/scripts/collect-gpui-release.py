#!/usr/bin/env python3
"""Collect successful native candidates for one immutable source revision."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import tempfile
import zipfile


def api(endpoint, **parameters):
    arguments = ['gh', 'api', '--method', 'GET', endpoint]
    for key, value in parameters.items():
        arguments += ['-f', f'{key}={value}']
    return json.loads(subprocess.check_output(arguments, text=True))


def sha256_file(path):
    with path.open('rb') as stream:
        return hashlib.file_digest(stream, 'sha256').hexdigest()


def expected_artifacts(version, sha):
    return {
        'gpui-windows-beta.yml': {
            f'handy-desk-{version}-windows11-x86_64-managed-unsigned': 'windows'
        },
        'gpui-unix-beta.yml': {
            f'handy-desk-{version}-{platform}-managed-unsigned': 'unix'
            for platform in ('linux-x86_64', 'macos-arm64')
        },
        'gpui-android-smoke.yml': {f'handy-desk-android-management-{sha}': 'android'},
        'gpui-ios-management.yml': {
            f'handy-desk-interactive-playback-preview-ios26-arm64-unsigned-{sha}': 'ios'
        },
    }



def required_native_jobs(workflow):
    if workflow == 'gpui-windows-beta.yml':
        return {
            'sunshine': ('Build vendored Windows Sunshine host',),
            'app': ('Build standalone executable',),
            'desktop-lint': ('Test desktop package capability gate', 'Check formatting',
                             'Lint Windows preview'),
            'desktop-tests': ('Test Windows preview',),
            'core-tests': (
                'Test native session and host regression coverage',
                'Test encrypted management handshake and connection-close errors',
                'Test TCP control and encrypted UDP streaming',
                'Test high-refresh session FPS transport and adaptation',
                'Test configurable virtual display mode preservation',
                'Test capture release and Windows display handling',
                'Test managed IPC peer authorization',
                'Test host management authorization policy',
                'Test native codec probe parser and failure handling',
            ),
            'crate-tests': (
                'Test FFmpeg RAM codec with native bindings',
                'Test same-codec VRAM initialization fallback parameters',
                'Test virtual display protocol and pipelined DXGI readback',
                'Test framed transport wire compatibility and blocked-write isolation',
                'Test frame-rate-aware codec budget and timestamp duration',
                'Test Enigo parse error formatting',
                'Compile optional Windows VRAM reconfiguration path',
            ),
            'candidate': (
                'Prepare and verify final application manifest',
                'Verify existing elevated runner token for host CLI',
                'Smoke test release CLI and bounded hardware codec probe',
                'Assemble unsigned packages and integrity manifest',
                'Smoke test host service install and uninstall on disposable runner',
            ),
        }
    if workflow == 'gpui-unix-beta.yml':
        lint = ('Test desktop package capability gate', 'Validate candidate label',
                'Lint native desktop')
        return {
            'linux-lint': lint + ('Verify Linux native prerequisites',),
            'linux-tests': ('Test native desktop',
                            'Test mobile audio queue and mute lifecycle',
                            'Test TCP control and UDP streaming integration',
                            'Test Wayland capture frame handling'),
            'linux-platform-tests': ('Test encrypted UDP media and TCP session binding',
                                     'Test mobile management header touch actions',
                                     'Compile optional Linux DRM capture and wake paths'),
            'linux-app': ('Build and smoke-test native desktop executable',),
            'linux-sunshine': ('Build vendored Linux Sunshine host',),
            'linux': ('Package and smoke-test unpacked Linux executable',
                      'Record candidate provenance and validation limits'),
            'macos-lint': lint + ('Verify native Apple Silicon and macOS 26 SDK',
                                  'Test macOS packaging validation',
                                  'Build vendored macOS Sunshine host bundle'),
            'macos-tests': ('Test native desktop',),
            'macos-app': ('Build and smoke-test native desktop executable',),
            'macos': ('Package and smoke-test unpacked macOS application',
                      'Record candidate provenance and validation limits'),
        }
    if workflow == 'gpui-android-smoke.yml':
        common = ('Check source and package validation tests',
                  'Test GPUI Android geometry on the host',
                  'Test account login validation and the device enrollment contract',
                  'Cross-compile the selected GPUI library',
                  'Test Java IME generation and single-line editor actions on the host',
                  'Assemble optimized release APK', 'Verify actual APK and package evidence')
        # GitHub truncates the default matrix job names to 100 characters.
        return {
            'Android (smoke)': common,
            'Android (management)': common + (
                'Build Android native codec dependencies', 'Prepare stable management-preview signature'),
        }
    return {
        'device-preview (interactive-playback-preview, mobile-session, --playback-preview)': (
            'Verify source and device SDK', 'Build native codec dependencies',
            'Check and build native device application', 'Validate and package unsigned preview'),
        'host-regressions': ('Check formatting and host management and keyboard tests',
                             'Run GPUI raw touch regression tests'),
        'simulator-smoke': ('Build native UIKit editing regression executable',
                            'Build management-only Simulator application',
                            'Install, launch, capture and relaunch in Simulator'),
    }


def verify_native_jobs(repo, workflow, run, sha):
    records = api(f'repos/{repo}/actions/runs/{run["id"]}/jobs', filter='latest', per_page=100)
    jobs = records['jobs']
    required = required_native_jobs(workflow)
    if (records['total_count'] != len(jobs) or len(jobs) != len(required)
            or {job['name'] for job in jobs} != set(required)):
        raise ValueError(f'Incomplete native job matrix for {workflow}')
    for job in jobs:
        if (job['run_id'] != run['id'] or job['head_sha'] != sha
                or job['status'] != 'completed' or job['conclusion'] != 'success'):
            raise ValueError(f'Native job has not passed for the requested source: {job["name"]}')
        for name in required[job['name']]:
            steps = [step for step in job['steps'] if step['name'] == name]
            if len(steps) != 1 or steps[0]['status'] != 'completed' or steps[0]['conclusion'] != 'success':
                raise ValueError(f'Full native validation required: {job["name"]}: {name}')
    return [job['id'] for job in jobs]


def verify_metadata(directory, kind, sha, version):
    if kind == 'windows':
        records = list(directory.glob('*-build-info.json'))
        if len(records) != 1:
            raise ValueError('Missing unique Windows build metadata')
        info = json.loads(records[0].read_text())
        valid = (info.get('source_sha') == sha and info.get('package_version') == version
                 and info.get('package_mode') == 'managed' and info.get('streaming_backend') == 'sunshine')
    elif kind == 'ios':
        info = json.loads((directory / 'build-info.json').read_text())
        valid = (info['source_commit'] == sha and info['test_lan_direct'] is False
                 and info.get('package_version') == version)
    else:
        file = 'build-manifest.txt' if kind == 'unix' else 'BUILD-INFO.txt'
        info = dict(line.split('=', 1) for line in (directory / file).read_text().splitlines() if '=' in line)
        if kind == 'unix':
            valid = (info.get('source') == sha and info.get('version') == version
                     and info.get('package_mode') == 'managed' and info.get('streaming_backend') == 'sunshine')
        else:
            badging = (directory / 'manifest-badging.txt').read_text()
            package = re.search(r"^package: .*\bversionName='([^']+)'", badging, re.M)
            valid = (info.get('commit') == sha and info.get('test_lan_direct') == 'false'
                     and package is not None and package[1] == version)
    if not valid:
        raise ValueError(f'Wrong source revision, package version, or capabilities in {kind} candidate')


def verify_checksums(directory, *, required=()):
    manifests = [file for file in directory.iterdir() if file.name.endswith(('.sha256', 'SHA256SUMS.txt')) or file.name == 'SHA256SUMS']
    if not manifests:
        raise ValueError('Candidate has no checksum manifest')
    missing = set(required)
    for manifest in manifests:
        for line in manifest.read_text().splitlines():
            match = re.fullmatch(r'([0-9a-fA-F]{64})\s+\*?(.+)', line)
            if not match:
                raise ValueError(f'Invalid checksum record in {manifest.name}')
            name = match[2]
            file = directory / name
            if Path(name).name != name or not file.is_file():
                raise ValueError(f'Invalid checksum target: {name}')
            if sha256_file(file) != match[1].lower():
                raise ValueError(f'Checksum mismatch: {name}')
            missing.discard(name)
    if missing:
        raise ValueError(f'Missing required candidate checksums: {", ".join(sorted(missing))}')


def extract(archive, output):
    with zipfile.ZipFile(archive) as zipped:
        for entry in zipped.infolist():
            name = Path(entry.filename)
            if name.is_absolute() or '..' in name.parts or '\\' in entry.filename:
                raise ValueError('Invalid artifact archive path')
        zipped.extractall(output)


def collect(repo, sha, version, output):
    output.mkdir(parents=True, exist_ok=False)
    provenance = []
    for workflow, expected in expected_artifacts(version, sha).items():
        runs = api(f'repos/{repo}/actions/workflows/{workflow}/runs', head_sha=sha, per_page=100)['workflow_runs']
        runs = [run for run in runs if run['head_sha'] == sha
                and run['event'] in ('push', 'workflow_dispatch')
                and run['head_branch'] in ('main', 'feat/management-prep')]
        if not runs:
            raise ValueError(f'No source-matched build for {workflow}')
        run = max(runs, key=lambda run: run['id'])
        if run['status'] != 'completed' or run['conclusion'] != 'success':
            raise ValueError(f'{workflow} has not passed: {run["html_url"]}')
        native_jobs = verify_native_jobs(repo, workflow, run, sha)
        artifacts = api(f'repos/{repo}/actions/runs/{run["id"]}/artifacts', per_page=100)['artifacts']
        for name, kind in expected.items():
            matches = [artifact for artifact in artifacts if artifact['name'] == name and not artifact['expired']]
            if len(matches) != 1:
                raise ValueError(f'Missing unique release artifact: {name}')
            artifact = matches[0]
            with tempfile.TemporaryDirectory() as temporary:
                temporary = Path(temporary)
                archive = temporary / 'artifact.zip'
                with archive.open('wb') as stream:
                    subprocess.run(['gh', 'api', f'repos/{repo}/actions/artifacts/{artifact["id"]}/zip'], stdout=stream, check=True)
                digest = 'sha256:' + sha256_file(archive)
                if artifact.get('digest') != digest:
                    raise ValueError(f'Artifact archive digest mismatch: {name}')
                directory = temporary / 'files'
                extract(archive, directory)
                verify_metadata(directory, kind, sha, version)
                required = (f'handy-desk-{version}-windows11-x86_64-unsigned-setup.msi',) if kind == 'windows' else ()
                verify_checksums(directory, required=required)
                for file in directory.iterdir():
                    if not file.is_file():
                        raise ValueError(f'Unexpected nested release payload: {name}')
                    destination = file.name if file.name.startswith('handy-desk-') else f'{name}--{file.name}'
                    if (output / destination).exists():
                        raise ValueError(f'Release filename collision: {destination}')
                    shutil.copy2(file, output / destination)
            provenance.append({'artifact': name, 'id': artifact['id'], 'digest': digest, 'run': run['html_url'], 'source_sha': sha, 'native_job_ids': native_jobs})
    (output / 'release-provenance.json').write_text(json.dumps({'source_sha': sha, 'version': version, 'artifacts': provenance}, indent=2) + '\n')
    files = sorted(output.iterdir())
    (output / 'SHA256SUMS').write_text(''.join(f'{sha256_file(file)}  {file.name}\n' for file in files))
    print(f'Collected {len(provenance)} source-matched native candidates, {len(files) + 1} release assets')


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--sha', required=True)
    parser.add_argument('--version', required=True)
    parser.add_argument('--output', type=Path, required=True)
    args = parser.parse_args()
    if not re.fullmatch('[0-9a-f]{40}', args.sha) or not re.fullmatch(r'\d+\.\d+\.\d+(?:-beta\.\d+)?', args.version):
        parser.error('Expected a complete commit SHA and a release or beta package version')
    collect(os.environ['GITHUB_REPOSITORY'], args.sha, args.version, args.output)
