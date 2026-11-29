#!/usr/bin/env python3
"""Keep known user-supplied GameViewer components out of RustDesk bundles."""

import argparse
import hashlib
import json
import os
from pathlib import Path
import sys


POLICY = Path(__file__).resolve().with_name('external_components.json')
with POLICY.open(encoding='utf-8') as policy_file:
    KNOWN_HASHES = json.load(policy_file)['excluded_sha256']

RUNTIME_SUFFIXES = {'.exe', '.dll', '.sys', '.cat', '.inf', '.sig',
                    '.msi', '.cab', '.zip', '.7z'}
VENDOR_PREFIXES = ('gameviewer', 'uuycinput', 'gvinput', 'nevaudio')
VENDOR_NAMES = {'uuyc-cli.exe', 'uuyc-mux.exe', 'nemu-api.dll',
                'remote-nemu-api.dll', 'nrd_renderer_ipc.dll',
                'rustdesk-gvinput-adapter.exe'}


def forbidden_name(name, directory=False):
    name = name.casefold()
    if name in VENDOR_NAMES:
        return True
    return (directory or Path(name).suffix in RUNTIME_SUFFIXES) and name.startswith(VENDOR_PREFIXES)


def raise_walk_error(error):
    raise error


def check_bundle(folder):
    root = Path(folder).resolve()
    if not root.is_dir():
        raise ValueError('Bundle directory does not exist: {}'.format(root))
    violations = []
    for directory, subdirs, files in os.walk(str(root), onerror=raise_walk_error):
        for name in subdirs:
            path = Path(directory) / name
            if path.is_symlink():
                raise ValueError('Bundle directory link cannot be audited: {}'.format(path))
            if forbidden_name(name, directory=True):
                violations.append((str(path.relative_to(root)), 'external component directory'))
        for name in files:
            path = Path(directory) / name
            relative = str(path.relative_to(root))
            if path.is_symlink():
                raise ValueError('Bundle file link cannot be audited: {}'.format(path))
            if forbidden_name(name):
                violations.append((relative, 'external component filename'))
                continue
            digest = hashlib.sha256()
            with path.open('rb') as staged_file:
                for chunk in iter(lambda: staged_file.read(1024 * 1024), b''):
                    digest.update(chunk)
            source = KNOWN_HASHES.get(digest.hexdigest())
            if source:
                violations.append((relative, 'known external component bytes: {}'.format(source)))
    return violations


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('folder', help='Completed RustDesk staging directory')
    args = parser.parse_args()
    try:
        violations = check_bundle(args.folder)
    except (OSError, ValueError) as error:
        print('Bundle audit failed: {}'.format(error), file=sys.stderr)
        return 2
    if violations:
        for path, reason in violations:
            print('Excluded from RustDesk bundle: {} ({})'.format(path, reason), file=sys.stderr)
        print('Keep user-supplied components outside the RustDesk release directory.', file=sys.stderr)
        return 1
    print('External-component bundle check passed: {}'.format(Path(args.folder).resolve()))
    return 0


if __name__ == '__main__':
    sys.exit(main())
