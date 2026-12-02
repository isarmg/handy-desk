#!/usr/bin/env python3
"""Regenerate the checked-in Web font with fonttools==4.61.1 and Brotli==1.1.0.

See public/fonts/provenance.json for the full source asset. Pass a local path
or pipe the asset from Git with `git show REVISION:PATH | python3 tools/subset_maple_font.py -`.
"""

import argparse
import hashlib
import io
import json
from importlib.metadata import version
from pathlib import Path
import sys

from fontTools import subset
from fontTools.ttLib import TTFont


WEB = Path(__file__).resolve().parents[1]
FONTS = WEB / 'public/fonts'
FONT_NAME = 'MapleMonoWeb-Regular.woff2'


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('source', help='Original full WOFF2 file, or - for stdin')
    parser.add_argument('--check', action='store_true', help='Compare with the checked-in asset')
    args = parser.parse_args()

    provenance = json.loads((FONTS / 'provenance.json').read_text(encoding='utf-8'))
    distribution = provenance['distribution']
    for dependency in ('fonttools', 'brotli'):
        expected = distribution[dependency]
        if version(dependency) != expected:
            parser.error(f'Install {dependency}=={expected} to regenerate the font')

    source = sys.stdin.buffer.read() if args.source == '-' else Path(args.source).read_bytes()
    if hashlib.sha256(source).hexdigest() != distribution['input']['sha256']:
        parser.error('Source WOFF2 does not match the pinned full font')

    # Include printable ASCII, browser password masks and common fallback glyphs.
    codepoints = set(range(0x20, 0x7f)) | {0x00a0, 0x2022, 0x25cf, 0x3000, 0xfffd}
    # Keep the published font reproducible as labels are retired.
    codepoints.update(map(ord, distribution['retained_characters']))
    sources = [WEB / 'index.html']
    sources.extend(path for path in (WEB / 'src').rglob('*') if path.suffix in {'.css', '.js', '.jsx'})
    for path in sources:
        codepoints.update(ord(char) for char in path.read_text(encoding='utf-8') if not char.isascii())

    font = TTFont(io.BytesIO(source), recalcTimestamp=False)
    missing = codepoints - font.getBestCmap().keys()
    if missing:
        parser.error('Missing source glyphs: ' + ', '.join(f'U+{point:04X}' for point in sorted(missing)))
    options = subset.Options()
    options.name_IDs = ['*']
    options.name_languages = ['*']
    subsetter = subset.Subsetter(options)
    subsetter.populate(unicodes=sorted(codepoints))
    subsetter.subset(font)
    output = io.BytesIO()
    font.save(output)
    data = output.getvalue()
    checksum = hashlib.sha256(data).hexdigest()
    target = FONTS / FONT_NAME
    if args.check:
        if target.read_bytes() != data or provenance['assets'][FONT_NAME] != checksum:
            parser.error('Regenerated font differs from the checked-in asset or checksum')
    else:
        target.write_bytes(data)
    print(f'{len(codepoints)} code points, {len(data)} bytes, SHA-256 {checksum}')


if __name__ == '__main__':
    main()
