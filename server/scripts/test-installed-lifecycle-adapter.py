#!/usr/bin/env python3
"""Adapter contract regressions, not substitutes for the real installed CI gate."""
import importlib.util
import json
from pathlib import Path
import unittest
import tempfile

spec = importlib.util.spec_from_file_location('adapter', Path(__file__).with_name('installed-lifecycle-adapter.py'))
adapter = importlib.util.module_from_spec(spec)
spec.loader.exec_module(adapter)


def require(condition, message):
    if not condition:
        raise RuntimeError(message)


class AdapterContract(unittest.TestCase):
    def test_retained_files_match_product_database_and_secrets(self):
        self.assertEqual(adapter.RETAINED_FILES, ('state/management.sqlite3', 'state/secrets.json'))
        source = Path(__file__).resolve().parents[1] / 'crates/server/src'
        self.assertIn('.join(crate::database_definition::DATABASE_FILE)', (source / 'config.rs').read_text())
        self.assertIn('DATABASE_FILE: &str = "management.sqlite3"', (source / 'database_definition.rs').read_text())
        self.assertIn('data_file("secrets.json")', (source / 'installation_definition.rs').read_text())
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / 'state').mkdir()
            for relative in adapter.RETAINED_FILES:
                (root / relative).write_bytes(b'private test data')
            adapter.retained(root, root, {}, require)
            (root / 'state/secrets.json').unlink()
            with self.assertRaisesRegex(RuntimeError, 'database and instance secrets'):
                adapter.retained(root, root, {}, require)

    def test_production_configuration(self):
        config = {'development': True}
        adapter.configure(config, Path('/root'), Path('/shared'), 12345)
        self.assertEqual(config, {'development': False, 'bind': '127.0.0.1:12345'})

    def test_business_and_persisted_session_contract(self):
        user = {
            'account_id': 'id-1', 'username': 'lifecycle.user@example.test',
            'created_at': '2026-01-01T00:00:00Z',
        }
        user_credentials = {}
        device = {'device_id': 'id-2', 'manager_id': 'manager-id'}
        enrolled = {}
        calls = []
        session = {'csrf_token': 'csrf', 'authenticated': True, 'user_id': 'admin-id'}

        def request(path, method, body, headers, *, client=False):
            self.assertEqual(client, path.startswith('/device-management/'))
            calls.append((path, method))
            data = None if body is None else json.loads(body)
            if path == '/api/v1/auth/session':
                result = session
            elif (path, method) == ('/api/v1/users', 'POST'):
                self.assertEqual(headers['X-CSRF-Token'], session['csrf_token'])
                self.assertEqual(data['username'], user['username'])
                self.assertGreaterEqual(len(data['password']), 12)
                user_credentials.update(data)
                return 201, json.dumps(user).encode()
            elif (path, method) == ('/api/v1/users', 'GET'):
                result = [user]
            elif (path, method) == ('/device-management/v4/account/enroll', 'POST'):
                self.assertNotIn('X-CSRF-Token', headers)
                self.assertEqual({key: data[key] for key in user_credentials}, user_credentials)
                self.assertEqual(data['role'], 'controller')
                self.assertRegex(data['credential'], '^[0-9a-f]{64}$')
                enrolled.update(data)
                device['installation_id'] = data['installation_id']
                result = device
            elif (path, method) == ('/device-management/v4/identity', 'GET'):
                self.assertEqual(headers['Authorization'], 'Bearer ' + enrolled['credential'])
                result = device
            else:
                self.fail(f'Unexpected request {method} {path}')
            return 200, json.dumps(result).encode()

        sensitive = []
        state = adapter.exercise(request, session, sensitive, require)
        adapter.persisted(request, session, state, require)
        self.assertEqual(sensitive, [user_credentials['password'], enrolled['credential']])
        self.assertEqual(calls.count(('/device-management/v4/identity', 'GET')), 2)
        self.assertEqual(calls.count(('/api/v1/users', 'GET')), 2)
        session['authenticated'] = False
        with self.assertRaisesRegex(RuntimeError, 'session did not survive'):
            adapter.persisted(request, session, state, require)


if __name__ == '__main__':
    unittest.main()
