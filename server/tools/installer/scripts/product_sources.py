"""Read actual build inputs from the containing immutable product Git commit."""
import os
from pathlib import Path
import re
import subprocess

import release_sbom as sbom
from release_manifest import bounded


def git(root, *arguments):
    environment = dict(os.environ, GIT_NO_REPLACE_OBJECTS='1', GIT_TERMINAL_PROMPT='0')
    try:
        return subprocess.check_output(['git', '-C', str(root), *arguments],
                                       env=environment, stderr=subprocess.DEVNULL, timeout=30)
    except (subprocess.CalledProcessError, subprocess.TimeoutExpired) as error:
        raise ValueError('product source is not available in the declared Git commit') from error


def repository_scope(root):
    root = sbom.physical_directory(root).resolve(strict=True)
    repository = Path(git(root, 'rev-parse', '--show-toplevel').decode().strip()).resolve(strict=True)
    scope = root.relative_to(repository).as_posix()
    if scope not in ('.', 'server'):
        raise ValueError('runtime sources must belong to the product checkout or server subtree')
    return repository, '' if scope == '.' else scope + '/'


def identity(root):
    root = sbom.physical_directory(root).resolve(strict=True)
    repository, prefix = repository_scope(root)
    revision = git(repository, 'rev-parse', 'HEAD').decode().strip()
    if not re.fullmatch('[0-9a-f]{40}', revision):
        raise ValueError('runtime sources require a complete product commit')
    if prefix and git(repository, 'cat-file', '-t', revision + ':' + prefix.rstrip('/')).strip() != b'tree':
        raise ValueError('runtime sources must belong to a committed server subtree')
    return root, revision


def committed_file(root, revision, relative):
    relative = sbom.relative(relative)
    if not re.fullmatch('[0-9a-f]{40}', revision):
        raise ValueError('runtime sources require a complete product commit')
    repository, prefix = repository_scope(root)
    path = root / relative
    sbom.physical_directory(path.parent)
    current = bounded(path, 256 * 1024 * 1024)
    original = git(repository, 'show', revision + ':' + prefix + relative)
    if current != original:
        raise ValueError('runtime input differs from its original product source revision')
    return current


def source_url(root, revision, relative):
    _, prefix = repository_scope(root)
    project = 'handy-desk' if prefix else 'handy-desk-server'
    return f'https://raw.githubusercontent.com/isarmg/{project}/{revision}/{prefix}{sbom.relative(relative)}'
