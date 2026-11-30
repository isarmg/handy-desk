#!/usr/bin/env python3
"""Prepare pinned Sunshine build dependencies for an Handy Desk desktop host."""

import argparse
from dataclasses import dataclass
import hashlib
from pathlib import Path
import platform
import shutil
import subprocess
import sys
import tarfile
from tempfile import TemporaryDirectory


ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / '.github/scripts'))
from pinned_asset_download import DownloadError, download_asset


@dataclass(frozen=True)
class Source:
    path: str
    repository: str
    revision: str
    required: str = 'CMakeLists.txt'
    members: tuple[str, ...] = ()


COMMON = (
    Source('libdisplaydevice', 'LizardByte/libdisplaydevice',
           '6e9722f89103320c948dc1199066c9e17a69e88a'),
    Source('libvirtualhid', 'LizardByte/libvirtualhid',
           '53e1a949fc0784af716b782ddfa6c647cafd1f05'),
    Source('lizardbyte-common', 'LizardByte/lizardbyte-common',
           'f9d91e1d29b7473f58e43acde4579da4e56c4abe'),
    Source('moonlight-common-c', 'moonlight-stream/moonlight-common-c',
           '62e066388f1a1b133e0bee947b9a374311a3354b', 'src/Input.h'),
    Source('moonlight-common-c/enet', 'cgutman/enet',
           'aca87840b57f045a1f7f9299e4b1b9b8e2a5e2f1'),
    Source('moonlight-common-c/nanors', 'sleepybishop/nanors',
           'b1e3c22ca0cdc0bb83e3cd6ed1a2fc77869ed99a', 'rs.c'),
)
TESTS = Source('lizardbyte-common/third-party/googletest', 'google/googletest',
               'f8d7d77c06936315286eb55f8de22cd23c188571')
NVENC_13_1 = Source('nv-codec-headers-13.1', 'FFmpeg/nv-codec-headers',
                    '0a6fba9a2820628b8103464f4c8753ee05838baa', 'include/ffnvcodec/nvEncodeAPI.h')

PLATFORMS = {
    'linux-x86_64': (
        Source('glad', 'Dav1dde/glad', '73db193f853e2ee079bf3ca8a64aa2eaf6459043',
               'cmake/CMakeLists.txt'),
        Source('wayland-protocols', 'LizardByte-infrastructure/wayland-protocols',
               'ee78491a237eaff9389a0ccf8680521d074407d3',
               'unstable/xdg-output/xdg-output-unstable-v1.xml'),
        Source('wlr-protocols', 'LizardByte-infrastructure/wlr-protocols',
               'bf4fc79abc359eea5a0edec0ac6d4a2b2955f82a',
               'unstable/wlr-screencopy-unstable-v1.xml'),
        Source('plasma-wayland-protocols', 'KDE/plasma-wayland-protocols',
               '382dfabda886d3f2f5c067b22e5a22376685ba78',
               'src/protocols/zkde-screencast-unstable-v1.xml'),
        Source('build-deps/third-party/FFmpeg/Vulkan-Headers', 'KhronosGroup/Vulkan-Headers',
               'ee2ec5fd83dafce291024683b50dc89219333076', 'include/vulkan/vulkan.h',
               ('include', 'LICENSE.md', 'LICENSES')),
        NVENC_13_1,
    ),
    'windows-amd64': (
        Source('libvirtualhid/third-party/lizardbyte-common', 'LizardByte/lizardbyte-common',
               'f9d91e1d29b7473f58e43acde4579da4e56c4abe', 'src/common/env.cpp'),
        Source('nvapi', 'NVIDIA/nvapi', 'cd6918f60b3c9a0476fdfe7e89bb32330602049d', 'nvapi.h'),
        Source('ViGEmClient', 'LizardByte/Virtual-Gamepad-Emulation-Client',
               '8d71f6740ffff4671cdadbca255ce528e3cd3fef', 'src/ViGEmClient.cpp'),
        Source('nv-codec-headers-11', 'FFmpeg/nv-codec-headers',
               '625b3199e94db49e3bb0dc797fc4cffbf7115d81', 'include/ffnvcodec/nvEncodeAPI.h'),
        Source('nv-codec-headers-12', 'FFmpeg/nv-codec-headers',
               '956b49b0d3a19465e8eb997b7e39c548ad9dd4b2', 'include/ffnvcodec/nvEncodeAPI.h'),
        Source('nv-codec-headers-13', 'FFmpeg/nv-codec-headers',
               '88fee5c37318c991a8762d423530f91681e32e3a', 'include/ffnvcodec/nvEncodeAPI.h'),
        NVENC_13_1,
    ),
    'macos-arm64': (
        Source('TPCircularBuffer', 'michaeltyson/TPCircularBuffer',
               'cc520397504bb72bc6df79ff03eb72988a6dc50d', 'TPCircularBuffer.c'),
    ),
}

FFMPEG_RELEASE = 'v2026.910.121303'
FFMPEG = {
    'linux-x86_64': ('Linux-x86_64', 20199968,
                     '496d2bbb674d01e6033e31b9dfc15cbc9dc1494e882a4505f6ab1e03f75b385c'),
    'windows-amd64': ('Windows-AMD64', 18709925,
                      'ee79a7a295e8fbd24305a3f4ec94a06f550e0b52f49cb1c4535f649e2dd8b234'),
    'macos-arm64': ('Darwin-arm64', 12163440,
                   'dac277b307498011e747019941e794514b2824ef73a574fec33f0cf85fbcd291'),
}
FFMPEG_REQUIRED = (
    'include/libavcodec/avcodec.h', 'lib/libavcodec.a', 'lib/libswscale.a', 'lib/libavutil.a',
    'lib/libcbs.a', 'lib/libSvtAv1Enc.a', 'lib/libx264.a', 'lib/libx265.a',
)
PIN_FILE = '.xscc-source-pin'


def native_platform(system, machine):
    machine = machine.lower()
    if machine in ('amd64', 'x86_64'):
        return {'Linux': 'linux-x86_64', 'Windows': 'windows-amd64'}.get(system)
    if system == 'Darwin' and machine in ('arm64', 'aarch64'):
        return 'macos-arm64'
    return None


def already_prepared(path, pin, required):
    marker = path / PIN_FILE
    if path.is_symlink():
        raise ValueError(f'Refusing to write through a symbolic link at {path}')
    if marker.is_file() and marker.read_text(encoding='ascii').strip() == pin:
        if not all((path / name).is_file() for name in required):
            raise ValueError(f'Incomplete prepared dependency at {path}. Move it aside and rerun.')
        return True
    if path.exists() and (not path.is_dir() or any(path.iterdir())):
        raise ValueError(f'Refusing to replace existing files at {path}. Move them aside and rerun.')
    return False


def publish(tree, path, pin, required):
    if not all((tree / name).is_file() for name in required):
        raise ValueError(f'Expected build files are missing from the dependency for {path}')
    (tree / PIN_FILE).write_text(pin + '\n', encoding='ascii')
    if already_prepared(path, pin, required):
        return
    try:
        if path.exists():
            path.rmdir()  # The parent archive may contain an empty Gitlink directory.
        tree.rename(path)
    except OSError:
        if not already_prepared(path, pin, required):
            raise


def extract(archive, destination):
    with tarfile.open(archive) as source:
        source.extractall(destination, filter='data')


def export_source(source, path):
    required = (source.required,)
    if already_prepared(path, source.revision, required):
        return
    path.parent.mkdir(parents=True, exist_ok=True)
    print(f'Preparing {source.path} at {source.revision}', flush=True)
    with TemporaryDirectory(dir=path.parent) as temporary:
        temp = Path(temporary)
        git = ['git', '--git-dir', str(temp / 'git')]
        subprocess.run(git + ['init', '--bare', '--quiet'], check=True)
        subprocess.run(git + ['fetch', '--quiet', '--depth=1', '--no-tags',
                              f'https://github.com/{source.repository}.git', source.revision],
                       check=True)
        fetched = subprocess.check_output(git + ['rev-parse', '--verify', 'FETCH_HEAD'], text=True).strip()
        if fetched != source.revision:
            raise ValueError(f'Fetched revision does not match the pin for {source.path}')
        kind = subprocess.check_output(git + ['cat-file', '-t', fetched], text=True).strip()
        if kind != 'commit':
            raise ValueError(f'Fetched revision is not a commit for {source.path}')
        archive = temp / 'source.tar'
        subprocess.run(git + ['archive', '--format=tar', f'--output={archive}', fetched,
                              '--', *source.members], check=True)
        tree = temp / 'source'
        extract(archive, tree)
        publish(tree, path, source.revision, required)


def prepare_ffmpeg(target, path, archive=None):
    name, size, digest = FFMPEG[target]
    if already_prepared(path, digest, FFMPEG_REQUIRED):
        return
    path.parent.mkdir(parents=True, exist_ok=True)
    print(f'Preparing {name} FFmpeg from build-deps {FFMPEG_RELEASE}', flush=True)
    with TemporaryDirectory(dir=path.parent) as temporary:
        temp = Path(temporary)
        local_archive = temp / 'ffmpeg.tar.gz'
        if archive is None:
            url = (f'https://github.com/LizardByte/build-deps/releases/download/{FFMPEG_RELEASE}/'
                   f'{name}-ffmpeg.tar.gz')
            download_asset(url, local_archive, digest, algorithm='sha256', expected_size=size)
        else:
            if archive.stat().st_size != size:
                raise ValueError(f'{archive} does not match the pinned FFmpeg asset size')
            shutil.copyfile(archive, local_archive)
            with local_archive.open('rb') as stream:
                if hashlib.file_digest(stream, 'sha256').hexdigest() != digest:
                    raise ValueError(f'{archive} does not match the pinned FFmpeg asset')
        extract(local_archive, temp)
        publish(temp / 'ffmpeg', path, digest, FFMPEG_REQUIRED)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--source-dir', type=Path, default=ROOT / 'vendor/sunshine')
    parser.add_argument('--platform', choices=PLATFORMS, default=native_platform(
        platform.system(), platform.machine()))
    parser.add_argument('--tests', action='store_true', help='also prepare GoogleTest for BUILD_TESTS=ON')
    parser.add_argument('--ffmpeg-dir', type=Path, help='prepare the linked FFmpeg build for this platform')
    parser.add_argument('--ffmpeg-archive', type=Path, help='use an existing archive with the pinned SHA256')
    args = parser.parse_args()
    if not args.platform:
        parser.error('specify --platform on an unsupported build machine')
    if args.ffmpeg_archive is not None and args.ffmpeg_dir is None:
        parser.error('--ffmpeg-archive requires --ffmpeg-dir')

    source_dir = args.source_dir.resolve()
    if not (source_dir / 'third-party/Simple-Web-Server/CMakeLists.txt').is_file():
        parser.error(f'{source_dir} is missing the vendored Sunshine and Simple-Web-Server sources')
    try:
        sources = COMMON + PLATFORMS[args.platform]
        if args.tests:
            sources += (TESTS,)
        for source in sources:
            export_source(source, source_dir / 'third-party' / source.path)
        if args.ffmpeg_dir is not None:
            ffmpeg_dir = args.ffmpeg_dir.absolute()
            prepare_ffmpeg(args.platform, ffmpeg_dir, args.ffmpeg_archive)
            print(f'CMake option: -DFFMPEG_PREPARED_BINARIES={ffmpeg_dir}')
    except (DownloadError, OSError, ValueError, subprocess.SubprocessError, tarfile.TarError) as exc:
        parser.exit(1, f'Sunshine dependency setup failed: {exc}\n')


if __name__ == '__main__':
    main()
