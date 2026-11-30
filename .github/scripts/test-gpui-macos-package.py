import importlib.util
from pathlib import Path
import plistlib
import unittest

SPEC = importlib.util.spec_from_file_location(
    "package_gpui_macos",
    Path(__file__).resolve().parents[2] / "packaging/gpui-macos/package.py",
)
PACKAGE = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(PACKAGE)

LOAD = """Load command 1
      cmd LC_BUILD_VERSION
  cmdsize 32
 platform 1
    minos 26.0
      sdk 26.0
   ntools 1
     tool LD
  version 1230.1
Load command 2
      cmd LC_LOAD_DYLIB
"""
DEPS = "xscc:\n\t/System/Library/Frameworks/AppKit.framework/Versions/C/AppKit (compatibility version 45.0.0, current version 1.0.0)\n\t/usr/lib/libSystem.B.dylib (compatibility version 1.0.0, current version 1.0.0)\n"


class MacOSPackageTests(unittest.TestCase):
    def test_bundle_contains_controller_and_host_permissions(self):
        desktop = PACKAGE.bundle_info("0.1.0-beta.1")
        self.assertEqual(desktop["CFBundleIdentifier"], "org.sarmg.handydesk.desktop")
        self.assertEqual(desktop["CFBundleExecutable"], "handy-desk")
        self.assertEqual(desktop["LSMinimumSystemVersion"], "26.0")
        self.assertEqual(desktop["LSArchitecturePriority"], ["arm64"])
        self.assertIn("NSLocalNetworkUsageDescription", desktop)
        self.assertIn("NSMicrophoneUsageDescription", desktop)
        self.assertIn("NSAudioCaptureUsageDescription", desktop)
        self.assertEqual(plistlib.loads(plistlib.dumps(desktop)), desktop)
        with self.assertRaises(ValueError):
            PACKAGE.bundle_info("../bad")

    def test_only_native_arm64_macos26_executables_are_packaged(self):
        PACKAGE.validate_native_output("arm64\n", "ARM64 EXECUTE", LOAD, DEPS)
        for arch, header, load in (("x86_64", "EXECUTE", LOAD), ("arm64", "DYLIB", LOAD),
                                  ("arm64", "EXECUTE", LOAD.replace("minos 26.0", "minos 14.0")),
                                  ("arm64", "EXECUTE", LOAD.replace("platform 1", "platform 2"))):
            with self.assertRaises(ValueError):
                PACKAGE.validate_native_output(arch, header, load, DEPS)

    def test_deployment_version_formats_and_linker_version_are_distinct(self):
        for minimum in ("26", "26.0", "26.0.0"):
            with self.subTest(minimum=minimum):
                PACKAGE.validate_native_output("arm64", "EXECUTE", LOAD.replace("minos 26.0", f"minos {minimum}"), DEPS)
                legacy = f"Load command 1\n cmd LC_VERSION_MIN_MACOSX\n cmdsize 16\n version {minimum}\n sdk 26.0\n"
                PACKAGE.validate_native_output("arm64", "EXECUTE", legacy, DEPS)
        for minimum in ("14.0", "26.1", "26.0.1", "27", "invalid"):
            with self.subTest(minimum=minimum), self.assertRaises(ValueError) as raised:
                PACKAGE.validate_native_output("arm64", "EXECUTE", LOAD.replace("minos 26.0", f"minos {minimum}"), DEPS)
            self.assertIn(f"minos=['{minimum}']", str(raised.exception))
            self.assertIn("version 1230.1", str(raised.exception))

    def test_unbundled_native_libraries_fail_before_packaging(self):
        for path in ("/opt/homebrew/lib/libvpx.dylib", "@rpath/libavcodec.dylib", "@executable_path/libopus.dylib"):
            with self.assertRaisesRegex(ValueError, "Unbundled native dependency"):
                PACKAGE.validate_native_output("arm64", "EXECUTE", LOAD, DEPS + f"\t{path} (compatibility version 1.0.0)\n")


if __name__ == "__main__":
    unittest.main()
