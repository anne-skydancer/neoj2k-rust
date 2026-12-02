#!/usr/bin/env python3
# SPDX-License-Identifier: BSD-2-Clause
"""Deterministic original U8 smoke samples, independent of every codec."""
import argparse
import hashlib
import json
from pathlib import Path


def make(folder):
    folder.mkdir(parents=True,exist_ok=True)
    cases=[]
    for w,h,c in ((1,1,1),(1,1,3),(1,64,1),(3,5,3),(7,9,4),(32,32,3),(128,128,3),(2048,64,4)):
        state,pixels=12345,bytearray()
        for y in range(h):
            for x in range(w):
                for channel in range(c):
                    state=(state*1664525+1013904223)&0xffffffff
                    # Distinct rows/channels expose transpose, vertical flip and RGB/RGBA errors.
                    pixels.append((x*13+y*29+channel*61+(state>>27))&255)
        key=f'original_{w}x{h}x{c}'
        path=(folder/f'{key}.raw').resolve()
        path.write_bytes(pixels)
        cases.append({'id':key,'raw':str(path),'width':w,'height':h,'components':c,
                      'sha256':hashlib.sha256(pixels).hexdigest(),
                      'provenance':'deterministic uncompressed U8; embedded/make_inputs.py; independent of all codecs'})
    manifest=folder/'inputs.json'
    manifest.write_text(json.dumps({'schema':1,'cases':cases},indent=2)+'\n')
    return manifest


if __name__=='__main__':
    p=argparse.ArgumentParser(description=__doc__);p.add_argument('--out',type=Path,required=True)
    a=p.parse_args();print(make(a.out))
