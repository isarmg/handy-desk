#!/usr/bin/env python3
"""Capability/package regression checks without starting a listener."""
import hashlib
import importlib.util
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import tarfile
import unittest
from unittest.mock import patch

SCRIPTS = Path(__file__).resolve().parent
PACKAGING = SCRIPTS.parents[1] / 'packaging'
LINUX = PACKAGING / 'gpui-linux/package.sh'


def load(name, path):
    spec = importlib.util.spec_from_file_location(name, path)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


GATE = load('check_gpui_package_mode', SCRIPTS / 'check-gpui-package-mode.py')
MACOS = load('package_gpui_macos', PACKAGING / 'gpui-macos/package.py')


class PackageModeTests(unittest.TestCase):
    def test_managed_host_binary_reports_sunshine(self):
        with patch.object(GATE.subprocess, 'run', return_value=subprocess.CompletedProcess(
                [], 0, 'XSCC_MANAGED_SUNSHINE_V1=1\n', '')):
            metadata = GATE.check(Path('binary'))
        self.assertEqual(metadata['mode'], 'managed')
        self.assertEqual(metadata['streaming_backend'], 'sunshine')

    def test_missing_malformed_and_failed_capability_are_rejected(self):
        for status, output in ((0, ''), (0, 'XSCC_MANAGED_SUNSHINE_V1=0'),
                               (0, 'XSCC_MANAGED_SUNSHINE_V1=1\nextra'),
                               (1, 'XSCC_MANAGED_SUNSHINE_V1=1')):
            with self.subTest(status=status, output=output), patch.object(
                    GATE.subprocess, 'run', return_value=subprocess.CompletedProcess([], status, output, '')):
                with self.assertRaises(ValueError):
                    GATE.check(Path('binary'))

    def test_legacy_builds_cannot_be_packaged_as_managed_sunshine(self):
        for output in ('XSCC_TEST_LAN_DIRECT=0',
                       'XSCC_TEST_LAN_DIRECT=1\ntest_ip_scope=any-reachable-ipv4-or-ipv6'):
            with self.subTest(output=output), patch.object(
                    GATE.subprocess, 'run', return_value=subprocess.CompletedProcess([], 0, output, '')):
                with self.assertRaises(ValueError):
                    GATE.check(Path('binary'))

    def test_managed_release_versions_preserve_bundle_identity(self):
        with patch.dict(os.environ, GITHUB_RUN_NUMBER='10000'):
            stable = MACOS.bundle_info('1.0.0')
            beta = MACOS.bundle_info('0.1.0-beta.22')
        self.assertEqual(stable['CFBundleShortVersionString'], '1.0.0')
        self.assertEqual(stable['CFBundleVersion'], '10000')
        self.assertEqual(stable['CFBundleIdentifier'], beta['CFBundleIdentifier'])

    @unittest.skipUnless(sys.platform.startswith('linux'), 'Linux packager')
    def test_failed_archive_can_be_packaged_again(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            tools = root / 'tools'
            tools.mkdir()
            binary = root / 'xscc-desktop'
            for path, script in (
                (binary, 'printf "XSCC_MANAGED_SUNSHINE_V1=1\\n"'),
                (tools / 'file', 'printf "ELF 64-bit LSB executable, x86-64\\n"'),
                (tools / 'tar', 'printf "interrupted archive" > "$2"\nexit 1'),
            ):
                path.write_text('#!/bin/sh\n' + script + '\n')
                path.chmod(0o755)
            output = root / 'out'
            sunshine = root / 'sunshine'
            shaders = sunshine / 'assets/shaders/opengl'
            shaders.mkdir(parents=True)
            (shaders / 'Scene.frag').write_text('capture shader')
            (sunshine / 'sunshine').write_bytes(b'staged ELF')
            (sunshine / 'sunshine').chmod(0o755)
            command = ['bash', str(LINUX), '1.0.0', str(binary), str(output)]
            environment = dict(os.environ, PATH=f'{tools}{os.pathsep}{os.environ["PATH"]}',
                               XSCC_SUNSHINE_STAGE=str(sunshine))
            result = subprocess.run(command, env=environment, capture_output=True, check=False)
            self.assertNotEqual(result.returncode, 0)
            self.assertEqual(list(output.iterdir()), [])

            (tools / 'tar').unlink()
            subprocess.run(command, env=environment, capture_output=True, check=True)
            archive = output / 'xscc-desktop-1.0.0-linux-x86_64.tar.gz'
            digest = hashlib.sha256(archive.read_bytes()).hexdigest()
            self.assertEqual(archive.with_suffix('.gz.sha256').read_text().split(), [digest, archive.name])
            with tarfile.open(archive) as packaged:
                capabilities = 'xscc-desktop-1.0.0-linux-x86_64/build-capabilities.json'
                with packaged.extractfile(capabilities) as stream:
                    self.assertEqual(json.load(stream)['streaming_backend'], 'sunshine')
                self.assertIn('xscc-desktop-1.0.0-linux-x86_64/sunshine/sunshine', packaged.getnames())
                self.assertIn('xscc-desktop-1.0.0-linux-x86_64/sunshine/assets/shaders/opengl/Scene.frag',
                              packaged.getnames())


if __name__ == '__main__':
    unittest.main()
