#!/usr/bin/env python3
"""Install and launch the management-only app in an existing iOS 26 runtime."""
import argparse
import json
import os
from pathlib import Path
import plistlib
import re
import shutil
import subprocess
import time


def run(*args, timeout=60):
    print('$', ' '.join(map(str, args)), flush=True)
    started = time.monotonic()
    try:
        result = subprocess.run(args, capture_output=True, text=True, timeout=timeout)
    except subprocess.TimeoutExpired as error:
        for partial in (error.stdout, error.stderr):
            if partial:
                print(partial.decode(errors='replace') if isinstance(partial, bytes) else partial,
                      flush=True)
        print(f'Timed out after {time.monotonic() - started:.1f}s (budget {timeout}s)', flush=True)
        raise
    print(result.stdout, result.stderr, f'Elapsed: {time.monotonic() - started:.1f}s', flush=True)
    result.check_returncode()
    return result.stdout.strip()


def select_runtime(runtimes):
    eligible = [r for r in runtimes if r.get('isAvailable')
                and r.get('version', '').split('.')[0] == '26'
                and '.iOS-' in r.get('identifier', '')]
    if not eligible:
        raise ValueError('No installed available iOS 26 runtime; no download attempted')
    return max(eligible, key=lambda r: tuple(map(int, r['version'].split('.'))))['identifier']


def simulator_metadata(info):
    info = dict(info)
    if not info.get('UIApplicationSceneManifest') or info.get('MinimumOSVersion') != '26.0':
        raise ValueError('Missing scene configuration or iOS 26 minimum')
    info['CFBundleSupportedPlatforms'] = ['iPhoneSimulator']
    return info


def wait_for_installed_app(udid, bundle_id, executable, timeout=20):
    # An install returning success can precede app registration in the simulator.
    deadline = time.monotonic() + timeout
    last_error = None
    while (remaining := deadline - time.monotonic()) > 0:
        try:
            container = Path(run('xcrun', 'simctl', 'get_app_container', udid, bundle_id, 'app',
                                 timeout=min(3, remaining)))
        except (subprocess.CalledProcessError, subprocess.TimeoutExpired) as error:
            last_error = error
        else:
            if (container.is_absolute() and container.suffix == '.app'
                    and (container / executable).is_file()):
                return
            last_error = ValueError('The reported app container has no installed executable')
        time.sleep(max(0, min(0.5, deadline - time.monotonic())))
    raise TimeoutError('Simulator did not report the installed app registration before launch') from last_error


def launch_app(udid, bundle_id, phase, output, report):
    def launch(prefix, retry=False):
        args = ['xcrun', 'simctl', 'launch']
        if retry:
            args.append('--terminate-running-process')
        return run(*args, f'--stdout={output / (prefix + ".stdout.log")}',
                   f'--stderr={output / (prefix + ".stderr.log")}', udid, bundle_id)

    try:
        return launch(phase), phase
    except subprocess.TimeoutExpired as error:
        partial = '\n'.join(value.decode(errors='replace') if isinstance(value, bytes) else value
                            for value in (error.stdout, error.stderr) if value)
        app_output = any((output / (phase + suffix)).exists()
                         and (output / (phase + suffix)).stat().st_size
                         for suffix in ('.stdout.log', '.stderr.log'))
        # Only retry a first launch with no PID or app output, never an app failure.
        if (phase != 'first-launch' or re.search(r':\s*\d+\s*$', partial, re.MULTILINE)
                or 'NATIVE_APP_' in partial or app_output):
            raise
        report['first_attempt_timed_out'] = True
        report['retried'] = True
        report['first_attempt_timeout_seconds'] = error.timeout
        prefix = phase + '-retry'
        return launch(prefix, retry=True), prefix


def smoke(binary, output, text_input_binary=None):
    output.mkdir(parents=True, exist_ok=True)
    udid = None
    report = {'scope': 'Management-only Simulator smoke; no codec/session or touch automation',
              'result': 'failed', 'not_verified': ['physical device', 'remote streaming', 'touch interaction',
                                                  'visual correctness (inspect screenshots)']}
    try:
        build = run('xcrun', 'vtool', '-show-build', str(binary))
        if not re.search(r'platform\s+IOSSIMULATOR\s', build + '\n') or not re.search(r'minos\s+26\.0(?:\.0)?\s', build + '\n'):
            raise ValueError('Expected iOS Simulator minimum 26.0 executable')
        if run('xcrun', 'lipo', '-archs', str(binary)) != 'arm64':
            raise ValueError('Expected ARM64 simulator executable')
        template = Path(__file__).resolve().parents[2] / 'packaging/gpui-ios/Info.plist'
        info = simulator_metadata(plistlib.loads(template.read_bytes()))
        app = output / 'HandyDeskSimulator.app'
        app.mkdir()
        shutil.copy2(binary, app / info['CFBundleExecutable'])
        (app / 'Info.plist').write_bytes(plistlib.dumps(info))
        run('codesign', '--force', '--sign', '-', str(app))
        runtimes = json.loads(run('xcrun', 'simctl', 'list', 'runtimes', '-j'))
        runtime = select_runtime(runtimes['runtimes'])
        types = json.loads(run('xcrun', 'simctl', 'list', 'devicetypes', '-j'))['devicetypes']
        iphones = [d for d in types if d['name'].startswith('iPhone')]
        device = next((d for d in iphones if d['name'] == 'iPhone 16'), iphones[-1])
        udid = run('xcrun', 'simctl', 'create', 'Handy Desk management smoke', device['identifier'], runtime)
        report.update(runtime=runtime, device=device['name'], udid=udid)
        run('xcrun', 'simctl', 'boot', udid)
        run('xcrun', 'simctl', 'bootstatus', udid, '-b', timeout=600)
        run('xcrun', 'simctl', 'install', udid, str(app), timeout=120)
        wait_for_installed_app(udid, info['CFBundleIdentifier'], info['CFBundleExecutable'])
        for phase in ('first-launch', 'relaunch'):
            launch, log_prefix = launch_app(udid, info['CFBundleIdentifier'], phase, output, report)
            pid = int(launch.rsplit(':', 1)[1].strip())
            time.sleep(8)
            run('xcrun', 'simctl', 'io', udid, 'screenshot', str(output / (phase + '.png')))
            os.kill(pid, 0)
            stderr = (output / (log_prefix + '.stderr.log')).read_text()
            for marker in ('NATIVE_APP_LAUNCH_CALLBACK_REACHED', 'NATIVE_APP_WINDOW_CREATED'):
                if marker not in stderr:
                    raise ValueError(f'{phase}: missing lifecycle marker {marker}')
            report[phase] = {'pid': pid, 'alive_after_seconds': 8, 'screenshot': phase + '.png',
                             'log_prefix': log_prefix}
            run('xcrun', 'simctl', 'terminate', udid, info['CFBundleIdentifier'])
        if text_input_binary is not None:
            report['native_text_input'] = {'result': 'failed', 'executable': text_input_binary.name}
            build = run('xcrun', 'vtool', '-show-build', str(text_input_binary))
            if not re.search(r'platform\s+IOSSIMULATOR\s', build + '\n') or not re.search(r'minos\s+26\.0(?:\.0)?\s', build + '\n'):
                raise ValueError('Expected iOS Simulator minimum 26.0 UIKit test executable')
            if run('xcrun', 'lipo', '-archs', str(text_input_binary)) != 'arm64':
                raise ValueError('Expected ARM64 UIKit test executable')
            run('codesign', '--force', '--sign', '-', str(text_input_binary))
            text = run('xcrun', 'simctl', 'spawn', udid, str(text_input_binary), timeout=120)
            marker = 'UIKit text input native protocol smoke test passed'
            if marker not in text.splitlines():
                raise ValueError('Native UIKit text input test did not report successful execution')
            report['native_text_input'].update(result='passed', success_marker=marker)
        report['result'] = 'installed_and_launched_twice; screenshots_require_review'
    except Exception as error:
        if isinstance(error, subprocess.TimeoutExpired):
            report['timeout_command'] = list(error.cmd)
            report['timeout_budget_seconds'] = error.timeout
        report['error'] = str(error)
        raise
    finally:
        cleanup_errors = {}
        if udid:
            for args in [('io', udid, 'screenshot', str(output / 'final-state.png')),
                         ('spawn', udid, 'log', 'show', '--last', '15m', '--style', 'compact',
                          '--predicate', 'process == "handy-desk-mobile" OR process == "SpringBoard" OR process == "backboardd" OR process == "launchd_sim"'),
                         ('shutdown', udid), ('delete', udid)]:
                try:
                    text = run('xcrun', 'simctl', *args)
                    if args[0] == 'spawn':
                        (output / 'process-system.log').write_text(text)
                except Exception as error:
                    print('Diagnostic/cleanup:', error, flush=True)
                    if args[0] in ('shutdown', 'delete'):
                        cleanup_errors[args[0]] = str(error)
        report['cleanup_errors'] = cleanup_errors
        if 'delete' in cleanup_errors:
            report['result'] = 'failed_temporary_simulator_cleanup'
        (output / 'smoke-result.json').write_text(json.dumps(report, indent=2) + '\n')
        # Only diagnostics/screenshots are artifacts, never a simulator installation package.
        shutil.rmtree(output / 'HandyDeskSimulator.app', ignore_errors=True)
        if 'delete' in cleanup_errors:
            raise RuntimeError('Could not delete the temporary simulator: ' + udid)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('simulator_executable', type=Path)
    parser.add_argument('output_directory', type=Path)
    parser.add_argument('--text-input-executable', type=Path)
    args = parser.parse_args()
    smoke(args.simulator_executable.resolve(), args.output_directory.resolve(),
          args.text_input_executable.resolve() if args.text_input_executable else None)
