# SPDX-License-Identifier: BSD-2-Clause
"""Validate a Woodpecker bundle before running it on its target OS."""
from pathlib import Path
import hashlib
import json
import os
import re
import subprocess
import sys
import zipfile


def require(ok, message):
    if not ok:
        raise SystemExit(message)


def run(*args, **kwargs):
    subprocess.run(args, check=True, **kwargs)


def git(*args):
    return subprocess.check_output(['git', *args], text=True).strip()


def unpack(archive, digest, sha, number, windows, directory):
    require(re.fullmatch('[a-f0-9]{64}', digest) and
            hashlib.sha256(archive.read_bytes()).hexdigest() == digest, 'Wrong bundle digest')
    with zipfile.ZipFile(archive) as z:
        names = z.namelist()
        require(len(names) == len(set(names)) and 'manifest.json' in names, 'Missing or duplicate entry')
        require(z.getinfo('manifest.json').file_size < 65536, 'Oversized manifest')
        require(sum(m.file_size for m in z.infolist()) < 512*1024*1024, 'Oversized bundle')
        meta = json.loads(z.read('manifest.json'))
        require(meta['repository'] == 'anne-skydancer/neoj2k-rust' and
                meta['target'] == ('windows' if windows else 'linux') and
                meta['revision'] == sha and meta['pipeline'] == number, 'Wrong build identity')
        allowed = {'LICENSE', 'LICENSE.OpenJPEG', 'NOTICE.md'}
        import tomllib
        version = tomllib.loads(Path('Cargo.toml').read_text())['workspace']['package']['version']
        allowed |= {'smoke.exe'} if windows else {'smoke', f'neo-j2k-{version}.crate'}
        require(set(meta['sha256']) == allowed and set(names) == allowed | {'manifest.json'},
                'Unexpected artifact layout')
        directory.mkdir(mode=0o700)
        for name in sorted(allowed):
            data = z.read(name)
            require(hashlib.sha256(data).hexdigest() == meta['sha256'][name], 'Corrupt '+name)
            path = directory / name
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_bytes(data)
        return meta


def main():
    archive, digest, number = sys.argv[1:]
    windows = os.name == 'nt'
    sha = git('rev-parse', 'HEAD')
    root = Path('verified').resolve()
    meta = unpack(Path(archive), digest, sha, number, windows, root)
    source = Path('neo-j2k')
    for name in ('LICENSE', 'LICENSE.OpenJPEG', 'NOTICE.md'):
        require((source/name).read_bytes() == (root/name).read_bytes(), 'Licence mismatch')
    dist = Path('dist')
    dist.mkdir(exist_ok=True)
    import shutil
    import tarfile
    smoke = root / ('smoke.exe' if windows else 'smoke')
    smoke.chmod(0o700)
    run(smoke, timeout=60)
    if not windows:
        crate = next(root.glob('neo-j2k-*.crate'))
        with tarfile.open(crate) as tar:
            info = json.load(tar.extractfile(crate.stem+'/.cargo_vcs_info.json'))
            require(info['git']['sha1'] == sha and not info['git'].get('dirty'), 'Unexpected crate revision')
            for name in ('LICENSE', 'LICENSE.OpenJPEG', 'NOTICE.md', 'src/lib.rs'):
                require(tar.extractfile(crate.stem+'/'+name).read() == (Path('neo-j2k')/name).read_bytes(),
                        'Crate mismatch: '+name)
        shutil.copyfile(crate, dist/crate.name)
    (dist / 'SOURCE_REVISION.txt').write_text(sha+'\n', encoding='ascii')
    print('PASS: target runtime', meta['target'], sha)


if __name__ == '__main__':
    main()
