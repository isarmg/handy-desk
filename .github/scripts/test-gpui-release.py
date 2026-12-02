#!/usr/bin/env python3
import copy
import hashlib
import importlib.util
import json
import re
from pathlib import Path
import tempfile
import unittest
from unittest import mock

spec = importlib.util.spec_from_file_location('release', Path(__file__).with_name('collect-gpui-release.py'))
release = importlib.util.module_from_spec(spec)
spec.loader.exec_module(release)


class ReleaseTests(unittest.TestCase):
    def test_all_five_platforms_use_one_artifact_per_platform(self):
        groups = release.expected_artifacts('0.1.0-beta.2', 'a' * 40)
        names = [name for group in groups.values() for name in group]
        self.assertEqual(len(names), 5)
        for platform in ('windows11-x86_64', 'linux-x86_64', 'macos-arm64'):
            self.assertIn(f'handy-desk-0.1.0-beta.2-{platform}-managed-unsigned', names)
        self.assertFalse(any('test-lan-direct' in name for name in names))

    @staticmethod
    def native_jobs(workflow, sha):
        jobs = [dict(id=index, name=name, run_id=17, head_sha=sha,
                     status='completed', conclusion='success',
                     steps=[dict(name=step, status='completed', conclusion='success') for step in steps])
                for index, (name, steps) in enumerate(release.required_native_jobs(workflow).items(), 1)]
        return dict(total_count=len(jobs), jobs=jobs)

    def test_collect_accepts_main_and_feature_only_for_the_exact_successful_source(self):
        sha = 'a' * 40
        cases = [(workflow, 'workflow_dispatch', 'main', sha, 'success', True)
                 for workflow in release.expected_artifacts('0.1.0-beta.2', sha)]
        cases += [('gpui-windows-beta.yml', event, branch, source, conclusion, accepted)
                  for event, branch, source, conclusion, accepted in (
                      ('push', 'main', sha, 'success', True),
                      ('push', 'feat/management-prep', sha, 'success', True),
                      ('push', 'unreviewed', sha, 'success', False),
                      ('push', 'main', 'b' * 40, 'success', False),
                      ('push', 'main', sha, 'failure', False),
                      ('pull_request', 'main', sha, 'success', False),
                  )]
        for workflow, event, branch, source, conclusion, accepted in cases:
            with self.subTest(workflow=workflow, event=event, branch=branch, source=source, conclusion=conclusion), tempfile.TemporaryDirectory() as temporary:
                output = Path(temporary) / 'release'
                run = dict(id=17, head_sha=source, head_branch=branch, event=event,
                           status='completed', conclusion=conclusion, html_url='https://example.invalid/run/17')
                def api(endpoint, **parameters):
                    if endpoint.endswith('/' + workflow + '/runs'):
                        self.assertEqual(parameters, {'head_sha': sha, 'per_page': 100})
                        return {'workflow_runs': [run]}
                    if endpoint.endswith('/runs/17/jobs'):
                        self.assertEqual(parameters, {'filter': 'latest', 'per_page': 100})
                        return self.native_jobs(workflow, sha)
                    self.assertEqual(endpoint, 'repos/isarmg/handy-desk/actions/runs/17/artifacts')
                    return {'artifacts': []}
                with mock.patch.object(release, 'expected_artifacts', return_value={workflow: {}}), mock.patch.object(release, 'api', side_effect=api):
                    if accepted:
                        release.collect('isarmg/handy-desk', sha, '0.1.0-beta.4', output)
                        self.assertEqual(json.loads((output / 'release-provenance.json').read_text())['source_sha'], sha)
                    else:
                        with self.assertRaises(ValueError):
                            release.collect('isarmg/handy-desk', sha, '0.1.0-beta.4', output)

    def test_collect_rejects_build_only_partial_or_foreign_native_validation(self):
        sha = 'a' * 40
        for workflow, damage in (
            ('gpui-windows-beta.yml', 'build-only'),
            ('gpui-android-smoke.yml', 'build-only'),
            ('gpui-unix-beta.yml', 'missing-role'),
            ('gpui-ios-management.yml', 'missing-role'),
            ('gpui-unix-beta.yml', 'foreign-source'),
            ('gpui-ios-management.yml', 'failed-job'),
            ('gpui-windows-beta.yml', 'missing-step'),
            ('gpui-android-smoke.yml', 'incomplete-page'),
        ):
            with self.subTest(workflow=workflow, damage=damage), tempfile.TemporaryDirectory() as temporary:
                records = copy.deepcopy(self.native_jobs(workflow, sha))
                if damage == 'build-only':
                    for job in records['jobs']:
                        job['steps'][0]['conclusion'] = 'skipped'
                elif damage == 'missing-role':
                    records['jobs'].pop()
                    records['total_count'] -= 1
                elif damage == 'foreign-source':
                    records['jobs'][0]['head_sha'] = 'b' * 40
                elif damage == 'failed-job':
                    records['jobs'][0]['conclusion'] = 'failure'
                elif damage == 'missing-step':
                    records['jobs'][0]['steps'].pop()
                else:
                    records['total_count'] += 1
                run = dict(id=17, head_sha=sha, head_branch='main', event='workflow_dispatch',
                           status='completed', conclusion='success', html_url='https://example.invalid/run/17')
                def api(endpoint, **parameters):
                    if endpoint.endswith('/runs'):
                        return {'workflow_runs': [run]}
                    self.assertTrue(endpoint.endswith('/runs/17/jobs'))
                    return records
                with mock.patch.object(release, 'expected_artifacts', return_value={workflow: {}}), mock.patch.object(release, 'api', side_effect=api):
                    with self.assertRaises(ValueError):
                        release.collect('isarmg/handy-desk', sha, '0.1.0-beta.4', Path(temporary) / 'release')

    def test_android_native_jobs_match_explicit_workflow_labels(self):
        workflow = 'gpui-android-smoke.yml'
        sha = 'a' * 40
        records = self.native_jobs(workflow, sha)
        smoke, management = records['jobs']
        # The explicit producer name avoids truncated, auto-generated matrix labels.
        definitions = Path(__file__).resolve().parents[1] / 'workflows' / workflow
        self.assertIn('    name: Android (${{ matrix.flavor }})', definitions.read_text())
        smoke['name'] = 'Android (smoke)'
        management['name'] = 'Android (management)'
        run = {'id': 17}
        with mock.patch.object(release, 'api', return_value=records) as api:
            self.assertEqual(release.verify_native_jobs('isarmg/handy-desk', workflow, run, sha),
                             [smoke['id'], management['id']])
        api.assert_called_once_with('repos/isarmg/handy-desk/actions/runs/17/jobs',
                                    filter='latest', per_page=100)

        for condition in ('shorter-label', 'foreign-source', 'skipped-signature', 'missing-platform-job'):
            with self.subTest(condition=condition):
                invalid = copy.deepcopy(records)
                job = invalid['jobs'][1]
                if condition == 'shorter-label':
                    job['name'] = 'android (management, Management, apps/mobile, android_client...'
                elif condition == 'foreign-source':
                    job['head_sha'] = 'b' * 40
                elif condition == 'skipped-signature':
                    step = next(step for step in job['steps']
                                if step['name'] == 'Prepare stable management-preview signature')
                    step['conclusion'] = 'skipped'
                else:
                    invalid['jobs'].pop()
                    invalid['total_count'] -= 1
                with mock.patch.object(release, 'api', return_value=invalid), self.assertRaises(ValueError):
                    release.verify_native_jobs('isarmg/handy-desk', workflow, run, sha)

    def test_required_validation_names_match_current_native_producers(self):
        workflows = Path(__file__).resolve().parents[1] / 'workflows'
        for workflow in release.expected_artifacts('0.1.0-beta.2', 'a' * 40):
            declared = set(re.findall(r'^\s+- name: (.+)$', (workflows / workflow).read_text(), re.MULTILINE))
            for job, steps in release.required_native_jobs(workflow).items():
                with self.subTest(workflow=workflow, job=job):
                    self.assertTrue(set(steps) <= declared, set(steps) - declared)

    def test_metadata_rejects_wrong_revision_and_test_candidates(self):
        with tempfile.TemporaryDirectory() as temporary:
            directory = Path(temporary)
            file = directory / 'host-build-info.json'
            info = {'source_sha': 'a' * 40, 'package_version': '0.1.0-beta.2',
                    'package_mode': 'managed', 'streaming_backend': 'sunshine'}
            file.write_text(json.dumps(info))
            release.verify_metadata(directory, 'windows', 'a' * 40, '0.1.0-beta.2')
            with self.assertRaises(ValueError):
                release.verify_metadata(directory, 'windows', 'b' * 40, '0.1.0-beta.2')
            info['package_mode'] = 'test-lan-direct'
            file.write_text(json.dumps(info))
            with self.assertRaises(ValueError):
                release.verify_metadata(directory, 'windows', 'a' * 40, '0.1.0-beta.2')
            info['package_mode'] = 'managed'
            del info['streaming_backend']
            file.write_text(json.dumps(info))
            with self.assertRaises(ValueError):
                release.verify_metadata(directory, 'windows', 'a' * 40, '0.1.0-beta.2')

    def test_stable_metadata_rejects_other_package_versions(self):
        sha = 'a' * 40
        for kind in ('unix', 'ios', 'android'):
            with self.subTest(kind=kind), tempfile.TemporaryDirectory() as temporary:
                directory = Path(temporary)
                if kind == 'unix':
                    (directory / 'build-manifest.txt').write_text(
                        f'source={sha}\npackage_mode=managed\nstreaming_backend=sunshine\nversion=1.0.0\n')
                elif kind == 'ios':
                    (directory / 'build-info.json').write_text(json.dumps({
                        'source_commit': sha, 'test_lan_direct': False, 'package_version': '1.0.0'}))
                else:
                    (directory / 'BUILD-INFO.txt').write_text(f'commit={sha}\ntest_lan_direct=false\n')
                    (directory / 'manifest-badging.txt').write_text(
                        "package: name='org.sarmg.handydesk.preview' versionCode='10000' versionName='1.0.0'\n")
                release.verify_metadata(directory, kind, sha, '1.0.0')
                with self.assertRaises(ValueError):
                    release.verify_metadata(directory, kind, sha, '0.1.0-beta.22')

    def test_corrupt_or_incomplete_assets_fail_checksum_validation(self):
        with tempfile.TemporaryDirectory() as temporary:
            directory = Path(temporary)
            file = directory / 'client.zip'
            file.write_bytes(b'candidate')
            digest = hashlib.sha256(file.read_bytes()).hexdigest()
            (directory / 'SHA256SUMS').write_text(f'{digest}  client.zip\n')
            release.verify_checksums(directory, required=(file.name,))
            installer = directory / 'handy-desk-1.0.0-windows11-x86_64-unsigned-setup.msi'
            installer.write_bytes(b'msi candidate')
            with self.assertRaisesRegex(ValueError, 'Missing required candidate checksums'):
                release.verify_checksums(directory, required=(installer.name,))
            installer.unlink()
            file.write_bytes(b'corrupted')
            with self.assertRaises(ValueError):
                release.verify_checksums(directory)
            file.unlink()
            with self.assertRaises(ValueError):
                release.verify_checksums(directory)


if __name__ == '__main__':
    unittest.main()
