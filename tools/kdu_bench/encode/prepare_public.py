#!/usr/bin/env python3
# SPDX-License-Identifier: BSD-2-Clause
"""Freeze public JPEG originals as RGB8 and fixed Part-1 lossless/lossy20 codestreams.

No resizing, EXIF rotation, ICC transform or dataset download is performed. The
JPEG decoder and all input/pixel/codestream hashes are recorded. This is corpus
preparation, never an encoding-performance measurement.
"""
import argparse
from concurrent.futures import ThreadPoolExecutor
import hashlib
import json
from pathlib import Path
import subprocess
import sys
import time
from PIL import Image, __version__ as pillow_version, features


def digest(path):
    h = hashlib.sha256()
    with Path(path).open('rb') as stream:
        for chunk in iter(lambda: stream.read(1024*1024),b''): h.update(chunk)
    return h.hexdigest()


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument('--images',type=Path,required=True)
    p.add_argument('--out',type=Path,required=True)
    p.add_argument('--native',type=Path,required=True)
    p.add_argument('--openjpeg-dll',type=Path,required=True)
    p.add_argument('--source-url',required=True)
    p.add_argument('--archive',type=Path)
    p.add_argument('--limit',type=int,help='smoke subset only; records selected/full counts')
    p.add_argument('--timeout',type=int,default=120)
    p.add_argument('--jobs',type=int,default=1,help='parallel preparation processes; never use during timing')
    a = p.parse_args()
    a.images,a.out,a.native,a.openjpeg_dll = [x.resolve() for x in (a.images,a.out,a.native,a.openjpeg_dll)]
    if a.limit is not None and a.limit < 1: p.error('limit must be positive')
    if a.timeout < 1: p.error('timeout must be positive')
    if not 1 <= a.jobs <= 8: p.error('jobs must be in 1..8')
    inputs = sorted(x for x in a.images.rglob('*') if x.is_file() and x.suffix.lower() in ('.jpg','.jpeg'))
    if not inputs: p.error('no JPEG inputs discovered')
    selected = inputs if a.limit is None else inputs[:a.limit]
    for folder in ('raw','lossless','lossy20','logs'): (a.out/folder).mkdir(parents=True,exist_ok=True)
    settings = {'codec':'OpenJPEG pinned DLL','format':'JPEG 2000 Part 1 bare J2K', 'tile':'one',
                'components':'RGB8 unsigned equal geometry', 'mct':True,'codeblock':[64,64],
                'progression':'RLCP','resolutions':'min(6, floor(log2(min(width,height)))+1)',
                'layers':1,'lossless':{'wavelet':'5/3','ratio':0},'lossy20':{'wavelet':'9/7','ratio':20}}
    manifest = {'schema':1,'prepared_utc':time.strftime('%Y-%m-%dT%H:%M:%SZ',time.gmtime()),
                'source_url':a.source_url,'images_root':str(a.images),'archive':None if not a.archive else {'path':str(a.archive.resolve()),'sha256':digest(a.archive)},
                'pillow':pillow_version,'libjpeg':features.version_codec('jpg'),
                'preprocessing':'Pillow decode, convert RGB, top-down packed RGB8; no resizing, EXIF orientation or ICC color-management transform',
                'settings':settings,'native':{'path':str(a.native),'sha256':digest(a.native)},
                'openjpeg_dll':{'path':str(a.openjpeg_dll),'sha256':digest(a.openjpeg_dll)},
                'discovered_jpegs':len(inputs),'selected_jpegs':len(selected),'subset':len(selected)!=len(inputs),
                'preparation_jobs':a.jobs,
                'cases':[],'streams':[],'excluded':[]}
    def save():
        temp = a.out/'inputs.json.pending'
        temp.write_text(json.dumps(manifest,indent=2)+'\n')
        temp.replace(a.out/'inputs.json')
    save()
    def prepare(source):
        relative = source.relative_to(a.images).as_posix()
        key = 'dtd_'+hashlib.sha256(relative.encode()).hexdigest()[:16]
        case,streams,error = None,[],None
        try:
            jpeg_sha = digest(source)
            with Image.open(source) as image:
                original_mode = image.mode
                w,h = image.size
                if not (1 <= w <= 4096 and 1 <= h <= 4096): raise ValueError('outside common encoder dimensions 1..4096')
                raw = image.convert('RGB').tobytes()
            raw_path = a.out/'raw'/f'{key}.raw'
            raw_path.write_bytes(raw)
            pixel_sha = hashlib.sha256(raw).hexdigest()
            case = {'id':key,'raw':str(raw_path),'width':w,'height':h,'components':3,'sha256':pixel_sha,
                    'provenance':f'public original JPEG, {a.source_url}, {relative}; Pillow RGB decode (no resize)',
                    'source_relative':relative,'source_sha256':jpeg_sha,'source_mode':original_mode}
            for label,mode,ratio in (('lossless','lossless',0),('lossy20','lossy',20)):
                destination = a.out/label/f'{key}.j2k'
                command = [str(a.native),str(a.openjpeg_dll),str(raw_path),str(destination),str(w),str(h),'3',mode,str(ratio)]
                result = subprocess.run(command,stdin=subprocess.DEVNULL,capture_output=True,timeout=a.timeout)
                (a.out/'logs'/f'{key}_{label}.stderr').write_bytes(result.stderr)
                if result.returncode: raise RuntimeError(f'{label} encode failed: {result.stderr.decode(errors="replace").strip()}')
                if label == 'lossless':
                    check = a.out/'raw'/f'{key}.roundtrip.raw'
                    subprocess.run([str(a.native),str(a.openjpeg_dll),str(destination),str(check),str(w),str(h),'3','decode','0'],check=True,capture_output=True,timeout=a.timeout)
                    if check.read_bytes() != raw: raise RuntimeError('lossless output differs from original RGB bytes')
                    check.unlink()
                streams.append({'id':key+'_'+label,'path':str(destination),'mode':label,
                                            'sha256':digest(destination),'bytes':destination.stat().st_size,
                                            'original_id':key,'original_raw':str(raw_path),'original_sha256':pixel_sha,
                                            'width':w,'height':h,'components':3})
        except Exception as caught:
            error = {'source_relative':relative,'error':str(caught)}
        return case,streams,error
    with ThreadPoolExecutor(max_workers=a.jobs) as pool:
        for index,(case,streams,error) in enumerate(pool.map(prepare,selected)):
            if case: manifest['cases'].append(case)
            manifest['streams'].extend(streams)
            if error: manifest['excluded'].append(error)
            if (index+1)%25 == 0 or index+1 == len(selected):
                save()
                print(f'{index+1}/{len(selected)} JPEGs: {len(manifest["streams"])} streams, {len(manifest["excluded"])} exclusions',flush=True)
    originals,original_hashes,conflicts = {},{},set()
    for stream in manifest['streams']:
        digest_key = stream['sha256']
        if digest_key in original_hashes and original_hashes[digest_key] != stream['original_sha256']:
            conflicts.add(digest_key)
        original_hashes[digest_key] = stream['original_sha256']
        originals[digest_key] = stream['original_raw']
    for digest_key in conflicts: originals.pop(digest_key,None)
    manifest['original_mapping_conflicts'] = sorted(conflicts)
    (a.out/'originals.json').write_text(json.dumps(originals,indent=2)+'\n')
    (a.out/'sources.txt').write_text(f'public-dtd-lossless={a.out/"lossless"}\npublic-dtd-lossy20={a.out/"lossy20"}\n')
    save()
    print(f'Encode originals and decode streams manifest: {a.out/"inputs.json"}',flush=True)
    return 1 if manifest['excluded'] else 0


if __name__ == '__main__': sys.exit(main())
