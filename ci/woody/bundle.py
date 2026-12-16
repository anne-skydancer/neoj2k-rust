# SPDX-License-Identifier: BSD-2-Clause
"""Retain one verified build outside the local agent's temporary workspace."""
import hashlib
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import tempfile
import zipfile


def git(*args):
    return subprocess.check_output(['git', *args], text=True).strip()


def require(ok, why):
    if not ok:
        raise SystemExit(why)


def main():
    os.umask(0o077)
    target = sys.argv[1]
    require(target in ('windows', 'linux'), 'Invalid target')
    windows = target == 'windows'
    repo = os.environ['CI_REPO']
    sha = os.environ['CI_COMMIT_SHA']
    number = os.environ['CI_PIPELINE_NUMBER']
    require(repo == 'anne-skydancer/neoj2k-rust', 'Wrong repository')
    require(re.fullmatch('[0-9a-f]{40}', sha) and git('rev-parse', 'HEAD') == sha, 'Wrong revision')
    require(re.fullmatch('[0-9]+', number), 'Invalid pipeline number')
    require(not git('status', '--porcelain', '--untracked-files=no'), 'Modified tracked sources')
    meta = dict(repository=repo, revision=sha, pipeline=number, target=target, sha256={})
    files = {}
    import tomllib
    version = tomllib.loads(Path('Cargo.toml').read_text())['workspace']['package']['version']
    smoke = 'smoke.exe' if windows else 'smoke'
    files[smoke] = Path(smoke)
    if not windows:
        crate = f'neo-j2k-{version}.crate'
        files[crate] = Path('target/package') / crate
    for name in ('LICENSE', 'LICENSE.OpenJPEG', 'NOTICE.md'):
        files[name] = Path('neo-j2k') / name
    for name, path in files.items():
        require(path.is_file() and path.stat().st_size and path.resolve().is_relative_to(Path.cwd()), name)
    root = Path('/build/ci/workspaces/woody-output') / repo.split('/')[1] / target
    root.mkdir(mode=0o700, parents=True, exist_ok=True)
    require(root.resolve() == root and root.stat().st_uid == os.geteuid(), 'Unsafe output directory')
    with tempfile.TemporaryDirectory(dir=root) as tmp:
        bundle = Path(tmp) / 'payload.zip'
        with zipfile.ZipFile(bundle, 'x') as archive:
            for name, path in sorted(files.items()):
                data = path.read_bytes()
                meta['sha256'][name] = hashlib.sha256(data).hexdigest()
                archive.writestr(name, data)
            archive.writestr('manifest.json', json.dumps(meta, sort_keys=True, indent=2))
        with zipfile.ZipFile(bundle) as archive:
            require(archive.testzip() is None, 'Corrupt artifact')
        digest = hashlib.sha256(bundle.read_bytes()).hexdigest()
        dest = root / f'{sha}-{number}-{digest}.zip'
        os.replace(bundle, dest)
    print(f'PASS: retained {dest.name} ({dest.stat().st_size} bytes)')
    print(f'SHA256 {digest}')


if __name__ == '__main__':
    main()
