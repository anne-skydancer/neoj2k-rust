#!/usr/bin/env python3
# SPDX-License-Identifier: BSD-2-Clause
"""Static-check the pinned viewer, then optionally run an isolated encoder smoke.

No benchmark timing. The viewer entry point remains disabled. A successful smoke
only validates its supplied fixture; it does not establish general SDK support.
"""
import argparse
import hashlib
import json
import math
from pathlib import Path
import shutil
import struct
import subprocess
import sys
import tempfile
import time

from verify_binary import inspect
sys.path.insert(0,str(Path(__file__).resolve().parents[2]))
from probe import PE


def digest(path): return hashlib.sha256(Path(path).read_bytes()).hexdigest()


def coding_style(data):
    if data[:2]!=b'\xff\x4f' or data[-2:]!=b'\xff\xd9': raise ValueError('incomplete bare codestream')
    pos=2
    while pos+4<=len(data):
        marker=int.from_bytes(data[pos:pos+2],'big')
        if marker in (0xff90,0xff93): break
        size=int.from_bytes(data[pos+2:pos+4],'big')
        if size<2 or pos+2+size>len(data): raise ValueError('invalid header marker length')
        if marker==0xff52:
            payload=data[pos+4:pos+2+size]
            if len(payload)<10: raise ValueError('short COD marker')
            return {'progression':payload[1],'layers':int.from_bytes(payload[2:4],'big'),'mct':payload[4],
                    'resolutions':payload[5]+1,'codeblock':[1<<(payload[6]+2),1<<(payload[7]+2)],
                    'codeblock_style':payload[8],'wavelet':'5/3' if payload[9]==1 else '9/7' if payload[9]==0 else 'unknown'}
        pos+=2+size
    raise ValueError('COD marker missing before tile data')


def image_geometry(data):
    """Read the mandatory SIZ marker independently of any codec API."""
    if data[:4]!=b'\xff\x4f\xff\x51': raise ValueError('SIZ must follow SOC')
    size=int.from_bytes(data[4:6],'big')
    payload=data[6:4+size]
    if len(payload)<36: raise ValueError('short SIZ marker')
    rsiz,xsiz,ysiz,xorigin,yorigin,tile_width,tile_height,tile_x,tile_y,components=struct.unpack_from('>H8IH',payload)
    if len(payload)!=36+3*components: raise ValueError('SIZ component count/length differs')
    return {'capabilities':rsiz,'width':xsiz-xorigin,'height':ysiz-yorigin,
            'origin':[xorigin,yorigin],'tile':[tile_width,tile_height],
            'tile_origin':[tile_x,tile_y],
            'components':[list(payload[36+3*c:39+3*c]) for c in range(components)]}


def main():
    p=argparse.ArgumentParser(description=__doc__)
    p.add_argument('--viewer',type=Path,required=True)
    p.add_argument('--run-experimental-smoke',action='store_true',help='run only after the active benchmark has stopped')
    p.add_argument('--dependencies',type=Path)
    p.add_argument('--worker',type=Path)
    p.add_argument('--input',type=Path)
    p.add_argument('--out',type=Path)
    p.add_argument('--width',type=int)
    p.add_argument('--height',type=int)
    p.add_argument('--components',type=int)
    p.add_argument('--mode',choices=('lossless','lossy'),default='lossless')
    p.add_argument('--ratio',type=float,default=20)
    p.add_argument('--reference-native',type=Path)
    p.add_argument('--openjpeg-dll',type=Path)
    a=p.parse_args()
    report=inspect(a.viewer)
    if not a.run_experimental_smoke:
        print(json.dumps(report,indent=2)); return 0
    for key in ('dependencies','worker','input','out','width','height','components','reference_native','openjpeg_dll'):
        if getattr(a,key) is None: p.error('--'+key.replace('_','-')+' is required for smoke')
    if not (1<=a.width<=4096 and 1<=a.height<=4096 and 1<=a.components<=4): p.error('unsupported smoke geometry')
    if a.input.stat().st_size!=a.width*a.height*a.components: p.error('packed U8 input size differs from geometry')
    a.out=a.out.resolve(); a.out.mkdir(parents=True,exist_ok=True)
    report.update(date_utc=time.strftime('%Y-%m-%dT%H:%M:%SZ',time.gmtime()),status='experimental_smoke_pending',
                  timed=False,worker={'path':str(a.worker.resolve()),'sha256':digest(a.worker)},
                  input={'path':str(a.input.resolve()),'sha256':digest(a.input),'width':a.width,'height':a.height,'components':a.components},
                  reference={'native_sha256':digest(a.reference_native),'openjpeg_dll_sha256':digest(a.openjpeg_dll)},
                  mode=a.mode,ratio=a.ratio)
    report['harness_source_sha256']={str(path.resolve()):digest(path) for path in
        [*Path(__file__).parent.glob('*.py'),*Path(__file__).parent.glob('*.cpp'),Path(__file__).parents[2]/'decode_probe.cpp']}
    def save(): (a.out/'smoke.json').write_text(json.dumps(report,indent=2,allow_nan=False)+'\n')
    save()
    encoded=a.out/'encoded.j2k'
    try:
        with tempfile.TemporaryDirectory(prefix='kdu-encode-smoke-') as temp:
            folder=Path(temp)
            report['dependency_sha256']={}
            for dll in a.dependencies.glob('*.dll'):
                if dll.name.lower()=='kdu-embedded.dll': continue
                shutil.copy2(dll,folder/dll.name)
                report['dependency_sha256'][dll.name]=digest(dll)
            image=PE(a.viewer)
            private=bytearray(image.data)
            struct.pack_into('<H',private,image.pe+22,image.u16(image.pe+22)|0x2000)
            struct.pack_into('<I',private,image.opt+16,0)
            private_path=folder/'kdu-embedded.dll'
            private_path.write_bytes(private)
            if digest(private_path)!='dcd2a3726a3ad382681d55c14eec0120fbc5ba4c93279440cc7089f3ec4927da': raise ValueError('private image digest differs')
            command=[str(a.worker.resolve()),str(private_path),str(a.input.resolve()),str(encoded),str(a.width),str(a.height),str(a.components),a.mode,str(a.ratio),'--validation-only']
            child=subprocess.run(command,stdin=subprocess.DEVNULL,capture_output=True,text=True,timeout=60,
                                 creationflags=getattr(subprocess,'CREATE_NO_WINDOW',0))
            (a.out/'worker.stderr').write_text(child.stderr)
            report['worker_exit']=child.returncode
            report['worker_stdout']=child.stdout
            if child.returncode: raise RuntimeError(f'isolated encoder child failed: {child.returncode}; see worker.stderr')
            report['child']=json.loads(child.stdout)
        report['coding_style']=coding_style(encoded.read_bytes())
        report['image_geometry']=image_geometry(encoded.read_bytes())
        style=report['coding_style']
        if style['progression']!=1 or style['layers']!=1 or style['codeblock']!=[64,64] or style['codeblock_style']&0x40:
            raise ValueError('emitted stream is not requested Part-1 RLCP/64x64/single-layer style')
        if style['wavelet']!=('5/3' if a.mode=='lossless' else '9/7') or style['mct']!=(1 if a.components>=3 else 0):
            raise ValueError('emitted wavelet/colour transform differs')
        levels=0
        side=min(a.width,a.height)
        while side>=2 and levels<5: levels+=1; side//=2
        if style['resolutions']!=levels+1: raise ValueError('emitted resolution count differs')
        geometry=report['image_geometry']
        if geometry!={'capabilities':0,'width':a.width,'height':a.height,'origin':[0,0],
                      'tile':[a.width,a.height],'tile_origin':[0,0],
                      'components':[[7,1,1] for _ in range(a.components)]}:
            raise ValueError('emitted SIZ is not requested single-tile unsigned U8 geometry')
        decoded=a.out/'decoded.raw'
        decode=[str(a.reference_native.resolve()),str(a.openjpeg_dll.resolve()),str(encoded),str(decoded),str(a.width),str(a.height),str(a.components),'decode','0']
        subprocess.run(decode,check=True,capture_output=True,timeout=60,creationflags=getattr(subprocess,'CREATE_NO_WINDOW',0))
        original=a.input.read_bytes(); pixels=decoded.read_bytes()
        if len(pixels)!=len(original): raise ValueError('independently decoded byte count differs')
        if a.mode=='lossless' and original!=pixels: raise ValueError('lossless output differs from original U8 samples')
        errors=[abs(x-y) for x,y in zip(original,pixels)]
        report.update(status='fixture_smoke_passed',runtime_validated=True,encoded_sha256=digest(encoded),
                      encoded_bytes=encoded.stat().st_size,achieved_bpp=encoded.stat().st_size*8/(a.width*a.height),
                      exact_original=original==pixels,differing_samples=sum(x!=0 for x in errors),max_abs_error=max(errors),
                      mae=sum(errors)/len(errors),rmse=(sum(x*x for x in errors)/len(errors))**.5)
        report['psnr_db']=None if not any(errors) else 20*math.log10(255/report['rmse'])
        report['per_component_quality']=[{
            'component':c,'max_abs_error':max(errors[c::a.components]),
            'rmse':(sum(x*x for x in errors[c::a.components])/(a.width*a.height))**.5,
        } for c in range(a.components)]
    except Exception as error:
        report.update(status='fixture_smoke_failed',error=str(error))
        save(); print(json.dumps(report,indent=2)); return 1
    save(); print(json.dumps(report,indent=2)); return 0


if __name__=='__main__': sys.exit(main())
