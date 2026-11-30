#!/usr/bin/env python3
"""Check that mobile packaging rejects the retired unauthenticated transport."""
import importlib.util
from pathlib import Path
import tempfile
import unittest
from gpui_mobile_test_gate import MARKER, LEGACY_MARKER, reject_unauthenticated_artifact


class MobileTestGateTests(unittest.TestCase):
    def test_managed_binary_is_allowed(self):
        reject_unauthenticated_artifact(b'ordinary managed application')

    def test_retired_capability_markers_are_rejected(self):
        for marker in (MARKER, LEGACY_MARKER):
            with self.subTest(marker=marker), self.assertRaises(ValueError):
                reject_unauthenticated_artifact(b'native code' + marker)

    def test_application_workflows_only_produce_managed_candidates(self):
        root = Path(__file__).resolve().parents[2]
        android = (root / '.github/workflows/gpui-android-smoke.yml').read_text()
        ios = (root / '.github/workflows/gpui-ios-management.yml').read_text()
        self.assertIn('flavor: management', android)
        self.assertNotIn('landirect', android)
        self.assertNotIn('test-lan-direct', android)
        self.assertNotIn('TEST-IP-direct', ios)
        self.assertNotIn('test-lan-direct', ios)

    def test_ios_packager_rejects_mislabeled_binary_before_native_tools(self):
        spec = importlib.util.spec_from_file_location('ios_package', Path(__file__).with_name('package-gpui-ios.py'))
        module = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(module)
        with tempfile.TemporaryDirectory() as directory:
            binary = Path(directory) / 'binary'
            for marker in (MARKER, LEGACY_MARKER):
                binary.write_bytes(marker)
                with self.subTest(marker=marker), self.assertRaisesRegex(ValueError, 'unauthenticated'):
                    module.package(binary, Path(directory) / 'output', playback_preview=True)


if __name__ == '__main__':
    unittest.main()
