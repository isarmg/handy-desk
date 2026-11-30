#!/usr/bin/env python3
"""Build and stage the vendored Sunshine engine for a native Handy Desk desktop package."""

import argparse
import os
from pathlib import Path
import plistlib
import shutil
import subprocess
import sys
import tempfile


ROOT = Path(__file__).resolve().parents[2]
SOURCE = ROOT / 'vendor/sunshine'


def run(*args, **kwargs):
    subprocess.run(args, check=True, **kwargs)


def copy_licenses(directory):
    shutil.copy2(SOURCE / 'LICENSE', directory / 'SUNSHINE-LICENSE.txt')
    shutil.copy2(SOURCE / 'NOTICE', directory / 'SUNSHINE-NOTICE.txt')
    shutil.copy2(SOURCE / 'SOURCE.md', directory / 'SUNSHINE-SOURCE.md')
    shutil.copy2(ROOT / 'crates/moonlight-client/upstream/moonlight-common-c/LICENSE.txt',
                 directory / 'MOONLIGHT-LICENSE.txt')


def stage(build, output, platform, runtime=None):
    if output.exists() or output.is_symlink():
        raise ValueError(f'Sunshine output must be new: {output}')
    output.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix='sunshine-stage-', dir=output.parent) as directory:
        staged = Path(directory) / 'payload'
        staged.mkdir()
        if platform == 'macos-arm64':
            # The vendored install rule fixes up all non-system dylibs in the nested app.
            run('cmake', '--install', str(build), '--prefix', staged.as_posix())
            app = staged / 'Sunshine.app'
            info_path = app / 'Contents/Info.plist'
            info = plistlib.loads(info_path.read_bytes())
            info.update(CFBundleIdentifier='org.sarmg.handydesk.streaming-host',
                        CFBundleDisplayName='Handy Desk Streaming Host')
            info_path.write_bytes(plistlib.dumps(info))
            resources = app / 'Contents/Resources'
            copy_licenses(resources)
            run('bash', str(ROOT / '.github/scripts/sign-macos-app.sh'), str(app), '-',
                str(SOURCE / 'src_assets/macos/entitlements.plist'))
        else:
            executable = 'sunshine.exe' if platform == 'windows-amd64' else 'sunshine'
            shutil.copy2(build / executable, staged / executable)
            shutil.copytree(build / 'assets/shaders', staged / 'assets/shaders')
            copy_licenses(staged)
            if platform == 'windows-amd64':
                # OpenSSL loads zlib dynamically even with static libcrypto.
                shutil.copy2(runtime / 'zlib1.dll', staged / 'zlib1.dll')
            else:
                for filename in ('60-sunshine.rules', '60-sunshine.conf'):
                    shutil.copy2(SOURCE / 'src_assets/linux/misc' / filename, staged)
        staged.rename(output)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--platform', required=True,
                        choices=('linux-x86_64', 'macos-arm64', 'windows-amd64'))
    parser.add_argument('--build', type=Path, required=True)
    parser.add_argument('--output', type=Path, required=True)
    parser.add_argument('--windows-runtime', type=Path)
    parser.add_argument('--cmake-arg', action='append', default=[])
    args = parser.parse_args()
    if args.platform == 'windows-amd64' and args.windows_runtime is None:
        parser.error('--windows-runtime is required on Windows')
    build = args.build.resolve()
    ffmpeg = build.with_name(build.name + '-ffmpeg')
    try:
        run(sys.executable, str(ROOT / 'scripts/prepare-sunshine-dependencies.py'),
            '--platform', args.platform, '--ffmpeg-dir', str(ffmpeg))
        os.environ.pop('GH_TOKEN', None)
        config = [
            '-DCMAKE_BUILD_TYPE=Release', '-DBUILD_TESTS=OFF', '-DCUDA_FAIL_ON_MISSING=OFF',
            '-DSUNSHINE_PUBLISHER_NAME=Handy Desk', '-DSUNSHINE_PUBLISHER_WEBSITE=https://github.com/isarmg/handy-desk',
            '-DSUNSHINE_PUBLISHER_ISSUE_URL=https://github.com/isarmg/handy-desk/issues',
            f'-DFFMPEG_PREPARED_BINARIES={ffmpeg.as_posix()}',
        ]
        run('cmake', '-S', SOURCE.as_posix(), '-B', build.as_posix(), '-G', 'Ninja',
            *config, *args.cmake_arg)
        run('cmake', '--build', build.as_posix(), '--target', 'sunshine',
            '--parallel', os.environ.get('CMAKE_BUILD_PARALLEL_LEVEL', '2'))
        stage(build, args.output.absolute(), args.platform, args.windows_runtime)
    except (ValueError, OSError, subprocess.CalledProcessError) as error:
        parser.exit(1, f'Sunshine packaging failed: {error}\n')


if __name__ == '__main__':
    main()
