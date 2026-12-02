#!/usr/bin/env python3
# SPDX-License-Identifier: BSD-2-Clause
"""Read-only static encoder-edge check; never loads or executes the viewer."""
import argparse
import hashlib
import json
from pathlib import Path
import struct
import sys

sys.path.insert(0,str(Path(__file__).resolve().parents[2]))
from probe import PE
from run import VIEWER_SHA256

CALLS = {
    0x1cd3f3e:0x220fa30, # siz constructor
    0x1cd425b:0x21d8e70, # encoder codestream create
    0x1cd429b:0x1cd4980, # viewer colour weights
    0x1cd45eb:0x22263e0, # finalize all coding params
    0x1cd4629:0x1cd5980, # flow constructor
    0x1cd471e:0x21e05a0, # encode flush
    0x1cd475a:0x21ddb70, # stream destroy
    0x1cd4822:0x1cd6460, # input destructor
    0x1cd5b0b:0x21fa180, # flow constructor's analysis engine create
}


def inspect(path):
    pe=PE(path)
    digest=hashlib.sha256(pe.data).hexdigest()
    if digest!=VIEWER_SHA256: raise ValueError('unknown exact-build viewer SHA-256')
    def pointer(rva): return struct.unpack_from('<Q',pe.data,pe.rva(rva))[0]-pe.base
    if pointer(0x2dfbbc8+3*8)!=0x1cd3ee0: raise ValueError('encodeImpl vtable slot differs')
    if pointer(0x2dfbd30+8)!=0x1cd6580: raise ValueError('input line-fill vtable slot differs')
    if pointer(0x2dfbb48+16)!=0x1cd1d70: raise ValueError('target write vtable slot differs')
    for instruction,target in CALLS.items():
        offset=pe.rva(instruction)
        if pe.data[offset]!=0xe8: raise ValueError(f'not a rel32 call at {instruction:x}')
        actual=instruction+5+struct.unpack_from('<i',pe.data,offset+1)[0]
        if actual!=target: raise ValueError(f'call target differs at {instruction:x}')
    if struct.unpack_from('<Q',pe.data,0x288da10)[0]-pe.base!=0xf3890:
        raise ValueError('MQ encoder initializer CRT-array position differs')
    offset=pe.rva(0xf3890)
    if pe.data[offset]!=0xe9 or 0xf3895+struct.unpack_from('<i',pe.data,offset+1)[0]!=0x22bbc50:
        raise ValueError('MQ encoder initializer jump differs')
    return {'viewer':str(Path(path).resolve()),'sha256':digest,'version':pe.inspect()['version'],
            'static_edges_verified':True,'image_loaded':False,'code_executed':False,'runtime_validated':False,
            'encodeImpl_rva':'0x1cd3ee0','encodeImpl_vtable_slot':3,
            'siz_bytes':160,'input_bytes':80,'target_bytes':32,
            'call_edges':{hex(k):hex(v) for k,v in CALLS.items()},
            'encoder_startup':{'crt_raw_offset':'0x288da10','entry_rva':'0xf3890','target_rva':'0x22bbc50','role':'Part-1 MQ encoder state-transition table'},
            'limitation':'Static ABI evidence is not a successful encoder smoke or benchmark result.'}


if __name__=='__main__':
    parser=argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--viewer',type=Path,required=True)
    args=parser.parse_args()
    print(json.dumps(inspect(args.viewer),indent=2))
