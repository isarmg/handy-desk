#!/usr/bin/env python3
from email.message import Message
import hashlib
import importlib.util
import io
from pathlib import Path
import tempfile
import unittest
from unittest import mock
from urllib.error import HTTPError

import pinned_asset_download


spec = importlib.util.spec_from_file_location(
    'android_toolchain', Path(__file__).with_name('prepare-gpui-android-toolchain.py'))
toolchain = importlib.util.module_from_spec(spec)
spec.loader.exec_module(toolchain)


class AndroidToolchainTests(unittest.TestCase):
    artifact = 'central/example/tool/1/tool-1.pom'
    contents = b'verified Maven artifact'

    def setUp(self):
        root = Path(self.enterContext(tempfile.TemporaryDirectory()))
        self.destination = root / 'maven'
        manifest = root / 'manifest'
        digest = hashlib.sha256(self.contents).hexdigest()
        manifest.write_text(f'{digest}  {self.artifact}\n', encoding='ascii')
        self.enterContext(mock.patch.object(toolchain, 'MANIFEST', manifest))
        self.sleep = self.enterContext(mock.patch.object(toolchain.time, 'sleep'))

    def test_retries_rate_limit_and_stages_verified_bytes(self):
        headers = Message()
        headers['Retry-After'] = '12'
        rate_limited = HTTPError('https://repo.maven.apache.org/maven2/example/tool/1/tool-1.pom',
                                 429, 'Too Many Requests', headers, None)
        with mock.patch.object(pinned_asset_download, '_open',
                               side_effect=[rate_limited, io.BytesIO(self.contents)]) as download:
            toolchain.prepare(self.destination)
        self.assertEqual(download.call_count, 2)
        self.sleep.assert_called_once_with(12)
        self.assertEqual((self.destination / self.artifact).read_bytes(), self.contents)

    def test_digest_mismatch_fails_without_retry_or_publication(self):
        with mock.patch.object(pinned_asset_download, '_open',
                               return_value=io.BytesIO(b'invalid artifact')) as download:
            with self.assertRaisesRegex(ValueError, 'mandatory SHA256 pin'):
                toolchain.prepare(self.destination)
        download.assert_called_once()
        self.sleep.assert_not_called()
        self.assertFalse((self.destination / self.artifact).exists())


if __name__ == '__main__':
    unittest.main()
