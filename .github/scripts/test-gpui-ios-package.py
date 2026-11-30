#!/usr/bin/env python3
import importlib.util
from pathlib import Path
import plistlib
import subprocess
import unittest
from unittest.mock import patch

spec = importlib.util.spec_from_file_location('package_gpui_ios', Path(__file__).with_name('package-gpui-ios.py'))
package = importlib.util.module_from_spec(spec)
spec.loader.exec_module(package)
smoke_spec = importlib.util.spec_from_file_location(
    'smoke_gpui_ios', Path(__file__).with_name('smoke-gpui-ios-simulator.py'))
simulator = importlib.util.module_from_spec(smoke_spec)
smoke_spec.loader.exec_module(simulator)


class DevicePreviewTests(unittest.TestCase):
    def test_view_only_capabilities(self):
        self.assertFalse(package.preview_capabilities(False)['software_video_preview'])
        self.assertEqual(package.preview_capabilities(True), {
            'management': True, 'software_video_preview': True,
            'audio': False, 'microphone': False, 'remote_input': False, 'remote_pointer': False,
            'remote_keyboard': False, 'clipboard': False,
        })

    def test_interactive_preview_enables_playback_but_not_microphone_or_clipboard(self):
        capabilities = package.preview_capabilities(False, playback_preview=True)
        self.assertTrue(capabilities['software_video_preview'])
        self.assertTrue(capabilities['remote_pointer'])
        self.assertTrue(capabilities['remote_keyboard'])
        self.assertTrue(capabilities['audio'])
        for name in ('microphone', 'clipboard'):
            self.assertFalse(capabilities[name])

    def test_candidate_versions_keep_a_numeric_ios_bundle_version(self):
        for version in ('1.0.2', '1.0.2-beta.3'):
            self.assertEqual(package.bundle_short_version(version), '1.0.2')
        for version in ('1.0.2-rc.1', '1.0.2\u0661'):
            with self.assertRaises(ValueError):
                package.bundle_short_version(version)

    def test_device_metadata(self):
        info = plistlib.loads((Path(__file__).resolve().parents[2] / 'packaging/gpui-ios/Info.plist').read_bytes())
        package.validate_metadata(info)
        for key, value in [('CFBundleSupportedPlatforms', ['iPhoneSimulator']),
                           ('MinimumOSVersion', '26.5'), ('UIDeviceFamily', [1]),
                           ('UIApplicationSceneManifest', {})]:
            with self.subTest(key=key), self.assertRaises(ValueError):
                package.validate_metadata({**info, key: value})

    def test_iphone_promotion_frame_rates_are_unlocked(self):
        info = plistlib.loads((Path(__file__).resolve().parents[2] / 'packaging/gpui-ios/Info.plist').read_bytes())
        self.assertIs(info.get('CADisableMinimumFrameDurationOnPhone'), True)

    def test_device_executable(self):
        with patch.object(package, 'command', side_effect=[
            'arm64', 'MH_MAGIC_64 ARM64 EXECUTE', 'platform IOS\nminos 26.0\nsdk 26.5',
            'app:\n /usr/lib/libSystem.B.dylib (compatibility version 1.0.0)',
        ]):
            package.validate_binary(Path('app'))

    def test_reject_wrong_platform_and_unbundled_library(self):
        for build, library in [('platform MACOS\nminos 26.0', '/usr/lib/libSystem.B.dylib'),
                               ('platform IOS\nminos 26.0', '@rpath/missing.dylib')]:
            with self.subTest(build=build, library=library), patch.object(package, 'command', side_effect=[
                'arm64', 'MH_MAGIC_64 ARM64 EXECUTE', build, f'app:\n {library}',
            ]), self.assertRaises(ValueError):
                package.validate_binary(Path('app'))


class SimulatorInstallTests(unittest.TestCase):
    class Clock:
        now = 0.0

        def monotonic(self):
            return self.now

        def sleep(self, seconds):
            self.now += seconds

    def test_waits_until_the_installed_bundle_has_its_executable(self):
        clock = self.Clock()
        path = '/fixture/HandyDeskSimulator.app'
        with patch.object(simulator, 'time', clock), patch.object(
                simulator, 'run', side_effect=[subprocess.CalledProcessError(1, 'simctl'), path, path]
        ) as run, patch.object(Path, 'is_file', side_effect=[False, True]):
            simulator.wait_for_installed_app('fixture', 'org.example.fixture', 'handy-desk-mobile')
        self.assertEqual(run.call_count, 3)
        self.assertEqual(clock.now, 1.0)
        for actual in run.call_args_list:
            self.assertEqual(actual.args, ('xcrun', 'simctl', 'get_app_container', 'fixture',
                                           'org.example.fixture', 'app'))

    def test_missing_registration_does_not_fall_through_after_the_budget(self):
        clock = self.Clock()
        with patch.object(simulator, 'time', clock), patch.object(
                simulator, 'run', side_effect=subprocess.TimeoutExpired('simctl', 0.5)
        ) as run, self.assertRaisesRegex(TimeoutError, 'before launch'):
            simulator.wait_for_installed_app('fixture', 'org.example.fixture', 'handy-desk-mobile', timeout=1)
        self.assertEqual(clock.now, 1.0)
        self.assertEqual([actual.kwargs['timeout'] for actual in run.call_args_list], [1.0, 0.5])


if __name__ == '__main__':
    unittest.main()
