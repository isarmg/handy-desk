"""Source-contract gates; these do not replace device login/streaming tests."""
import pathlib
import tomllib
import unittest

ROOT = pathlib.Path(__file__).resolve().parents[2]


class MobileManagedLoginContract(unittest.TestCase):
    def test_managed_mobile_login_returns_before_legacy_password_handling(self):
        source = (ROOT / 'src/client.rs').read_text()
        function = source.split('pub async fn handle_hash(', 1)[1].split(
            'fn try_get_password_from_personal_ab(', 1)[0]
        guard = '''#[cfg(any(
        feature = "gpui-session",
        all(feature = "managed", any(target_os = "android", target_os = "ios")),
    ))]'''
        managed = function.split(guard, 1)[1].split(
            'lc.write().unwrap().hash = hash.clone();', 1)[0]
        self.assertIn('if lc.read().unwrap().id.starts_with("managed:")', managed)
        self.assertIn('send_login(lc.clone(), String::new(), String::new(), Vec::new(), peer).await;', managed)
        self.assertIn('return true;', managed)
        self.assertNotIn('input-password', managed)
        self.assertNotIn('password.clone()', managed)
        self.assertIn('interface.msgbox("input-password"', function)

    def test_android_candidate_keeps_managed_without_lan_test_feature(self):
        cargo = tomllib.loads((ROOT / 'Cargo.toml').read_text())
        features = cargo['features']
        self.assertIn('gpui-mobile-session', features['default'])
        self.assertIn('gpui-session', features['gpui-mobile-session'])
        self.assertIn('managed', features['gpui-session'])
        workflow = (ROOT / '.github/workflows/gpui-android-smoke.yml').read_text()
        self.assertIn('FEATURES=(--no-default-features --features mobile-management,mobile-session)', workflow)

    def test_mobile_sign_in_registers_a_controller(self):
        mobile = (ROOT / 'apps/mobile/src/management.rs').read_text()
        self.assertIn('role: device_management::protocol::InstanceRole::Controller', mobile)
        self.assertIn('manager.sign_in(&server, &username, password, name, Vec::new())', mobile)


if __name__ == '__main__':
    unittest.main()
