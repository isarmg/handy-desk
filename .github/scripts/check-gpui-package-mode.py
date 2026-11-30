#!/usr/bin/env python3
"""Verify the desktop binary includes the managed Sunshine host before packaging."""
import argparse
import json
from pathlib import Path
import subprocess
import sys


def check(binary):
    result = subprocess.run([str(binary), '--build-capabilities'], capture_output=True,
                            text=True, timeout=15, check=False)
    if result.returncode != 0 or result.stdout.strip() != 'XSCC_MANAGED_SUNSHINE_V1=1':
        raise ValueError('Expected a desktop binary with the managed Sunshine host: '
                         f'{result.stdout!r} {result.stderr!r}')
    return {'mode': 'managed', 'streaming_backend': 'sunshine', 'distribution': 'managed beta candidate'}


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('binary', type=Path)
    parser.add_argument('--output', type=Path)
    args = parser.parse_args()
    try:
        metadata = check(args.binary.resolve(strict=True))
        if args.output:
            args.output.write_text(json.dumps(metadata, indent=2) + '\n', encoding='utf-8')
        print(json.dumps(metadata))
    except (ValueError, OSError, subprocess.TimeoutExpired) as error:
        sys.exit(f'Package capability gate failed: {error}')
