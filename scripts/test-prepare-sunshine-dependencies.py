#!/usr/bin/env python3
"""Exercise the pinned Sunshine setup without downloading build inputs."""

import hashlib
import io
from pathlib import Path
import runpy
import subprocess
import tarfile
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import patch


script = runpy.run_path(str(Path(__file__).with_name('prepare-sunshine-dependencies.py')))
prepare_ffmpeg = script['prepare_ffmpeg']
native_platform = script['native_platform']
publish = script['publish']


class SunshineDependenciesTest(unittest.TestCase):
    def test_native_platform_tracks_supported_desktop_hosts(self):
        self.assertEqual(native_platform('Linux', 'x86_64'), 'linux-x86_64')
        self.assertEqual(native_platform('Windows', 'AMD64'), 'windows-amd64')
        self.assertEqual(native_platform('Darwin', 'arm64'), 'macos-arm64')
        self.assertIsNone(native_platform('Darwin', 'x86_64'))
        self.assertIsNone(native_platform('Linux', 'aarch64'))

    def test_pinned_offline_archive_prepares_once_without_network(self):
        target = 'linux-x86_64'
        with TemporaryDirectory() as directory:
            root = Path(directory)
            archive = root / 'pinned.tar.gz'
            with tarfile.open(archive, 'w:gz') as tar:
                for name in script['FFMPEG_REQUIRED']:
                    entry = tarfile.TarInfo('ffmpeg/' + name)
                    entry.size = len(name)
                    tar.addfile(entry, io.BytesIO(name.encode('ascii')))

            data = archive.read_bytes()
            asset = ('Linux-x86_64', len(data), hashlib.sha256(data).hexdigest())
            destination = root / 'prepared'
            with patch.dict(script['FFMPEG'], {target: asset}):
                prepare_ffmpeg(target, destination, archive)
                archive.unlink()
                with patch.dict(prepare_ffmpeg.__globals__, {'download_asset': None}):
                    prepare_ffmpeg(target, destination)
                self.assertEqual((destination / 'lib/libcbs.a').read_bytes(), b'lib/libcbs.a')

    def test_invalid_checksum_leaves_destination_empty(self):
        target = 'linux-x86_64'
        with TemporaryDirectory() as directory:
            root = Path(directory)
            archive = root / 'invalid.tar.gz'
            archive.write_bytes(b'invalid')
            destination = root / 'prepared'
            with patch.dict(script['FFMPEG'], {target: ('Linux-x86_64', 7, '0' * 64)}):
                with self.assertRaisesRegex(ValueError, 'pinned FFmpeg asset'):
                    prepare_ffmpeg(target, destination, archive)
            self.assertFalse(destination.exists())

    def test_exports_pinned_source_with_windows_argument_handling(self):
        with TemporaryDirectory() as directory:
            root = Path(directory)
            repo = root / 'repo'
            subprocess.run(['git', 'init', '--quiet', str(repo)], check=True)
            git = ['git', '-C', str(repo)]
            (repo / 'CMakeLists.txt').write_bytes(b'# pinned fixture\n')
            subprocess.run(git + ['add', 'CMakeLists.txt'], check=True)
            subprocess.run(git + ['-c', 'user.name=Fixture', '-c', 'user.email=fixture@example.invalid',
                                  'commit', '--quiet', '-m', 'Commit fixture'], check=True)
            revision = subprocess.check_output(git + ['rev-parse', 'HEAD'], text=True).strip()
            real_run = subprocess.run

            def run_git(args, **kwargs):
                if 'fetch' in args:
                    args = [*args[:-2], str(repo), args[-1]]
                args = [arg.replace('{', '').replace('}', '') if arg.startswith('FETCH_HEAD') else arg
                        for arg in args]
                return real_run(args, **kwargs)

            with patch.object(subprocess, 'run', side_effect=run_git):
                script['export_source'](script['Source']('fixture', 'unused/repo', revision), root / 'export')
            self.assertEqual((root / 'export/CMakeLists.txt').read_bytes(), b'# pinned fixture\n')
            self.assertEqual((root / 'export/.xscc-source-pin').read_text().strip(), revision)

    def test_publish_populates_empty_gitlink_and_preserves_others(self):
        with TemporaryDirectory() as directory:
            root = Path(directory)
            tree, destination = root / 'export', root / 'child'
            tree.mkdir()
            destination.mkdir()
            (tree / 'CMakeLists.txt').write_text('repo file', encoding='ascii')
            publish(tree, destination, 'pin', ('CMakeLists.txt',))
            self.assertTrue((destination / 'CMakeLists.txt').is_file())

            tree.mkdir()
            (tree / 'CMakeLists.txt').write_text('new repo file', encoding='ascii')
            with self.assertRaisesRegex(ValueError, 'Refusing to replace existing files'):
                publish(tree, destination, 'other pin', ('CMakeLists.txt',))
            self.assertEqual((destination / 'CMakeLists.txt').read_text(encoding='ascii'), 'repo file')


if __name__ == '__main__':
    unittest.main()
