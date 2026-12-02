#!/usr/bin/env python3
# SPDX-License-Identifier: BSD-2-Clause
"""Four-actor complete-codestream benchmark. See CORPUS.md for measurement scope."""
import argparse
import collections
import ctypes
import hashlib
import itertools
import json
import math
import os
from pathlib import Path
import platform
import queue
import random
import shutil
import statistics
import struct
import subprocess
import threading
import time

ROOT = Path(__file__).resolve().parents[2]
ACTORS = ('kdu', 'cpp', 'rust', 'opj')
SUFFIXES = {'.j2c', '.j2k', '.jp2', '.jph', '.jhc'}


def digest(data):
    return hashlib.sha256(data).hexdigest()


def save(path, data):
    temp = path.with_suffix(path.suffix + '.tmp')
    temp.write_text(json.dumps(data, indent=2, allow_nan=False) + '\n', encoding='utf-8')
    temp.replace(path)


def header(data):
    """Conservative inventory scanner, NOT a conformance validator. No COM payload retained."""
    if not data.startswith(b'\xff\x4f\xff\x51'):
        raise ValueError('not_bare_j2k')
    info = {'container': 'J2K', 'markers': [], 'wavelets': [], 'complete_eoc': data.endswith(b'\xff\xd9')}
    pos, tile_end = 2, None
    while pos + 2 <= len(data):
        marker = int.from_bytes(data[pos:pos+2], 'big')
        if marker == 0xffd9:
            break
        if marker == 0xff93:
            if not tile_end:  # Psot=0: last tile-part extends to EOC
                break
            if tile_end <= pos + 2 or tile_end > len(data):
                raise ValueError('incomplete_or_invalid_tile_part')
            pos = tile_end
            continue
        if 0xff30 <= marker <= 0xff3f:
            pos += 2
            continue
        if marker >> 8 != 255 or pos + 4 > len(data):
            raise ValueError('invalid_marker')
        length = int.from_bytes(data[pos+2:pos+4], 'big')
        if length < 2 or pos + 2 + length > len(data):
            raise ValueError('incomplete_marker')
        body = data[pos+4:pos+2+length]
        info['markers'].append(f'{marker:04x}')
        if marker == 0xff51:
            if len(body) < 36:
                raise ValueError('short_siz')
            rsiz, xs, ys, xo, yo, xt, yt, xto, yto, c = struct.unpack_from('>HIIIIIIIIH', body)
            if not xt or not yt or xs <= xo or ys <= yo or xto > xo or yto > yo or len(body) != 36+3*c:
                raise ValueError('invalid_siz')
            components = [(body[36+3*i], body[37+3*i], body[38+3*i]) for i in range(c)]
            info.update(width=xs-xo, height=ys-yo, components=c, origin=[xo,yo], rsiz=rsiz,
                        tiles=((xs-xto+xt-1)//xt)*((ys-yto+yt-1)//yt),
                        precision=[(p&127)+1 for p,x,y in components], signed=[bool(p&128) for p,x,y in components],
                        subsampled=any(x != 1 or y != 1 for p,x,y in components))
        elif marker == 0xff52:
            if len(body) < 10:
                raise ValueError('short_cod')
            scod, prog, layers, mct, levels, cw, ch, style, transform = struct.unpack_from('>BBHBBBBBB', body)
            info.update(progression=['LRCP','RLCP','RPCL','PCRL','CPRL'][prog] if prog < 5 else f'invalid:{prog}',
                        layers=layers, mct=mct, resolutions=levels+1, codeblock=[1 << (cw+2),1 << (ch+2)])
            info['wavelets'].append('5/3' if transform == 1 else '9/7' if transform == 0 else 'unknown')
            if style & 64:
                info['ht'] = True
        elif marker == 0xff53:
            cb = 1 if info.get('components', 0) < 257 else 2
            if len(body) < cb+6:
                raise ValueError('short_coc')
            transform = body[cb+5]
            info['wavelets'].append('5/3' if transform == 1 else '9/7' if transform == 0 else 'unknown')
            if body[cb+4] & 64:
                info['ht'] = True
        elif marker == 0xff90:
            if len(body) != 8:
                raise ValueError('invalid_sot')
            psot = int.from_bytes(body[2:6], 'big')
            tile_end = pos + psot if psot else None
        elif 0xff70 <= marker <= 0xff7f:
            info['part2'] = True
        pos += 2 + length
    if 'width' not in info or not info['wavelets']:
        raise ValueError('missing_siz_or_cod')
    info['wavelet'] = '+'.join(sorted(set(info['wavelets'])))
    info['markers'] = sorted(set(info['markers']))
    reasons = []
    for condition, name in [
        (not info['complete_eoc'], 'missing_terminal_eoc'), (info['tiles'] != 1, 'adapter_multi_tile'),
        (not 1 <= info['components'] <= 4, 'adapter_component_count'),
        (any(p != 8 for p in info['precision']) or any(info['signed']), 'adapter_precision_or_signed'),
        (info['subsampled'], 'adapter_subsampling'),
        (max(info['width'], info['height']) > 8192, 'adapter_dimensions'),
        (info.get('ht'), 'outside_part1_ht'), (info.get('part2'), 'outside_part1_markers')]:
        if condition:
            reasons.append(name)
    info['exclusions'] = reasons
    return info


def inventory(sources):
    records, by_hash = [], {}
    for spec in sources:
        label, value = spec.split('=', 1)
        path = Path(value).resolve()
        if path.is_dir():
            paths = sorted(p for p in path.rglob('*') if p.is_file() and p.suffix.lower() in SUFFIXES)
        elif path.is_file() and path.suffix.lower() in SUFFIXES:
            paths = [path]
        elif path.is_file():
            paths = [Path(l.strip()).resolve() for l in path.read_text(encoding='utf-8-sig').splitlines() if l.strip() and not l.startswith('#')]
        else:
            records.append({'source': label, 'path': str(path), 'status': 'missing_source'})
            continue
        for p in paths:
            alias = {'source': label, 'path': str(p)}
            if not p.is_file():
                records.append({**alias, 'status': 'missing_file'})
                continue
            data = p.read_bytes()
            sha = digest(data)
            if sha in by_hash:
                by_hash[sha]['aliases'].append(alias)
                continue
            r = {'id': sha, 'path': str(p), 'source': label, 'aliases': [alias], 'input_bytes': len(data)}
            try:
                r.update(header(data))
                r['status'] = 'excluded' if r['exclusions'] else 'eligible'
            except (ValueError, struct.error, IndexError, OverflowError) as e:
                r.update(status='excluded', exclusions=[str(e)])
            records.append(r)
            by_hash[sha] = r
    return records


def differences(a, b, c):
    import numpy as np
    if len(a) != len(b) or not len(a) or len(a) % c:
        raise ValueError('pixel buffer size mismatch')
    if a==b:
        zero={'different_samples':0,'samples':len(a),'max_abs':0,'mae':0.0,'rmse':0.0}
        return {**zero,'per_component':[{**zero,'samples':len(a)//c} for _ in range(c)]}
    delta = np.frombuffer(a, dtype=np.uint8).astype(np.int16)-np.frombuffer(b, dtype=np.uint8).astype(np.int16)
    def metrics(d):
        f = d.astype(np.float64)
        return {'different_samples': int(np.count_nonzero(d)), 'samples': int(d.size),
                'max_abs': int(np.abs(d).max()), 'mae': float(np.abs(f).mean()), 'rmse': float(np.sqrt(np.square(f).mean()))}
    return {**metrics(delta), 'per_component': [metrics(delta[i::c]) for i in range(c)]}


class Worker:
    def __init__(self, command, mask, log, timeout):
        self.log = open(log, 'w', encoding='utf-8')
        self.p = subprocess.Popen([str(x) for x in command], stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                                  stderr=self.log, text=True, encoding='utf-8', creationflags=subprocess.CREATE_NO_WINDOW,
                                  env={**os.environ, 'OPJ_NUM_THREADS': ''})
        self.timeout = timeout
        kernel = ctypes.WinDLL('kernel32', use_last_error=True)
        kernel.SetProcessAffinityMask.argtypes = [ctypes.c_void_p, ctypes.c_size_t]
        if not kernel.SetProcessAffinityMask(int(self.p._handle), mask):
            self.close()
            raise ctypes.WinError(ctypes.get_last_error())
        self.q = queue.Queue()
        threading.Thread(target=self.read, daemon=True).start()
        try:
            if not self.receive().get('ready'):
                raise RuntimeError('worker did not become ready')
        except Exception:
            self.close()
            raise

    def read(self):
        for line in self.p.stdout:
            self.q.put(line)
        self.q.put(None)

    def receive(self):
        line = self.q.get(timeout=self.timeout)
        if line is None:
            try:
                code=self.p.wait(timeout=1)
            except subprocess.TimeoutExpired:
                code=self.p.poll()
            raise RuntimeError(f'worker exited {code}; see {self.log.name}')
        r = json.loads(line)
        if 'error' in r:
            raise RuntimeError(r['error'])
        return r

    def send(self, *fields):
        if any('\t' in str(f) or '\n' in str(f) or '\r' in str(f) for f in fields):
            raise ValueError('protocol field contains delimiter')
        self.p.stdin.write('\t'.join(map(str, fields)) + '\n')
        self.p.stdin.flush()
        return self.receive()

    def batch(self, count, warm):
        r = self.send('batch', count, warm)
        if not r.get('validated') or not math.isfinite(r.get('us', 0)) or r['us'] <= 0:
            raise RuntimeError('invalid batch')
        return r['us']

    def close(self):
        try:
            self.p.stdin.close()
            self.p.wait(timeout=3)
        except Exception:
            self.p.kill()
            self.p.wait(timeout=3)
        self.log.close()


def load_sample():
    # System load is diagnostic; no samples are silently dropped or repeated.
    class Times(ctypes.Structure):
        _fields_ = [('low', ctypes.c_uint32), ('high', ctypes.c_uint32)]
        def value(self):
            return self.low + (self.high << 32)
    i, k, u = Times(), Times(), Times()
    if ctypes.windll.kernel32.GetSystemTimes(ctypes.byref(i), ctypes.byref(k), ctypes.byref(u)):
        return [i.value(), k.value()+u.value()]
    return None


def summary(records, rounds, comparisons, actors, trials, tie_fraction):
    grouped = collections.defaultdict(lambda: collections.defaultdict(lambda: collections.defaultdict(list)))
    for r in rounds:
        grouped[r['id']][r['actor']][r['trial']].append(r['us'])
    comparisons_by_id = {r['id']: r for r in comparisons}
    cases = []
    for r in records:
        if r.get('status') != 'eligible':
            continue
        med = {}
        for actor in actors:
            values = grouped[r['id']][actor]
            if len(values) == trials and all(len(v) == len(actors)*2 for v in values.values()):
                med[actor] = statistics.median(statistics.median(v) for v in values.values())
        d = comparisons_by_id.get(r['id'], {})
        exact = d.get('all_exact', False) and not d.get('original_lossless_failed', False) and not d.get('cross_trial_unstable', False)
        reference_exact = d.get('neo_openjpeg_exact', False)
        cases.append({'id': r['id'], 'source': r['source'], 'width': r['width'], 'height': r['height'],
                      'components': r['components'], 'wavelet': r['wavelet'], 'median_us': med,
                      'input_bytes':r['input_bytes'] if 'input_bytes' in r else None,'category':r.get('category'),'categories':r.get('categories',[]),
                      'all_exact': exact, 'neo_openjpeg_exact': reference_exact,
                      'common_timed': len(med) == len(actors) and not d.get('cross_trial_unstable',False) and not d.get('original_lossless_failed',False)})
    def aggregate(rows):
        out = {'count': len(rows)}
        if not rows:
            return out
        out['total_estimated_ms'] = {a: sum(r['median_us'][a] for r in rows)/1000 for a in actors}
        if 'kdu' in actors:
            out['versus_kdu'] = {}
            for a in actors:
                if a == 'kdu':
                    continue
                ratios = [r['median_us']['kdu']/r['median_us'][a] for r in rows]
                out['versus_kdu'][a] = {'geomean_speedup': math.exp(statistics.mean(map(math.log, ratios))),
                    'median_speedup': statistics.median(ratios), 'p10_speedup': percentile(ratios,.1), 'p90_speedup': percentile(ratios,.9),
                    'wins': sum(v>1+tie_fraction for v in ratios), 'ties': sum(1/(1+tie_fraction)<=v<=1+tie_fraction for v in ratios),
                    'losses': sum(v<1/(1+tie_fraction) for v in ratios)}
        return out
    common = [r for r in cases if r['common_timed']]
    exact = [r for r in common if r['all_exact']]
    strata = {}
    for r in common:
        for key in (f"source:{r['source']}", f"wavelet:{r['wavelet']}", f"size:{max(r['width'],r['height'])}",
                    f"components:{r['components']}", f"shape:{'square' if r['width']==r['height'] else 'rectangular'}",
                    f"compressed_bytes_pow2:{0 if not r['input_bytes'] else int(math.log2(r['input_bytes']))}"):
            strata.setdefault(key, []).append(r)
        for category in r.get('categories',[]) or ([r['category']] if r.get('category') else []):
            strata.setdefault(f"category:{category}",[]).append(r)
    return {'inventory_counts': dict(collections.Counter(r['status'] for r in records)), 'cases': cases,
            'all_exact_common_cohort': aggregate(exact),
            'all_successful_common_cohort_output_may_differ': aggregate(common),
            'strata_all_successful_output_may_differ': {k: aggregate(v) for k,v in strata.items()},
            'tie_rule': f'{100*tie_fraction:.1f}% practical band; not a statistical significance test'}


def percentile(values, p):
    v = sorted(values)
    x = (len(v)-1)*p
    lo = int(x)
    return v[lo] + (v[min(lo+1,len(v)-1)]-v[lo])*(x-lo)


def main():
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument('--source', action='append', required=True, help='LABEL=directory, stream, or path-list')
    ap.add_argument('--out', type=Path, required=True)
    ap.add_argument('--viewer', type=Path)
    ap.add_argument('--dependencies', type=Path)
    ap.add_argument('--cpp-source', type=Path, default=ROOT.parent/'neo-j2k')
    ap.add_argument('--build', type=Path, default=ROOT/'target-kdu-bench')
    ap.add_argument('--actors', default=','.join(ACTORS))
    ap.add_argument('--trials', type=int, default=3)
    ap.add_argument('--seed', type=int, default=20261127)
    ap.add_argument('--batch-ms', type=float, default=25)
    ap.add_argument('--timeout', type=float, default=60)
    ap.add_argument('--cpu', type=int, default=0)
    ap.add_argument('--limit', type=int, help='explicit smoke-test subset, recorded in manifest')
    ap.add_argument('--inventory-only', action='store_true')
    ap.add_argument('--validate-only', action='store_true', help='full correctness coverage without collecting latency')
    ap.add_argument('--originals', type=Path, help='JSON mapping codestream SHA256 to original interleaved U8 file')
    ap.add_argument('--preparation-manifest',type=Path,help='public preparation inputs.json; freezes provenance and category metadata')
    ap.add_argument('--lossless-source', action='append', default=[], help='source label whose mapped originals must match exactly')
    ap.add_argument('--tie-percent', type=float, default=3)
    args = ap.parse_args()
    actors = tuple(args.actors.split(','))
    if not actors or len(set(actors)) != len(actors) or any(a not in (*ACTORS,'control') for a in actors):
        ap.error('invalid actors')
    if not 1 <= args.trials <= 9 or not math.isfinite(args.batch_ms) or args.batch_ms <= 0 or not math.isfinite(args.timeout) or args.timeout<=0 or not 0 <= args.cpu < 64 or not 0 <= args.tie_percent < 100 or (args.limit is not None and args.limit<1):
        ap.error('invalid measurement settings')
    args.out = args.out.resolve()
    args.out.mkdir(parents=True, exist_ok=True)
    if (args.out/'manifest.json').exists():
        ap.error('output already has a manifest; use a new directory')
    records = inventory(args.source)
    preparation=None
    if args.preparation_manifest:
        preparation=json.loads(args.preparation_manifest.read_text())
        originals_by_id={r['id']:r for r in preparation['cases']}
        streams_by_hash=collections.defaultdict(list)
        for stream in preparation['streams']:
            streams_by_hash[stream['sha256']].append(stream)
        for r in records:
            streams=streams_by_hash.get(r.get('id'))
            if streams:
                stream=next((s for s in streams if s['path']==r['path']),streams[0])
                original=originals_by_id[stream['original_id']]
                r['category']=original['source_relative'].split('/')[0]
                r['categories']=sorted({originals_by_id[s['original_id']]['source_relative'].split('/')[0] for s in streams})
                r['original_source_relative']=original['source_relative']
                r['original_pixel_sha256']=stream['original_sha256']
    save(args.out/'inventory.json', records)
    eligible = [r for r in records if r['status']=='eligible']
    if args.limit:
        eligible = eligible[:args.limit]
    originals = json.loads(args.originals.read_text()) if args.originals else {}
    manifest = {'started_utc': time.strftime('%Y-%m-%dT%H:%M:%SZ',time.gmtime()), 'arguments': vars(args).copy(),
                'platform': platform.platform(), 'cpu': platform.processor(), 'logical_cpus': os.cpu_count(),
                'protocol': {'actors': actors, 'trials': args.trials, 'batch_ms': args.batch_ms, 'rounds':len(actors)*2,
                             'fresh_decoder':True, 'output':'interleaved U8 top-down', 'single_thread':True,
                             'decode_policy':'explicit non-strict for C++/OpenJPEG, Rust default non-strict; Kakadu set_fast',
                             'timed':'create/setup/header/geometry/reconstruct/U8 conversion/destroy',
                             'excluded':'file IO, process/library startup, output allocation, pixel/guard checks',
                             'validation':'own repeatability and guards before/after batches; separate cross-codec metrics',
                             'rerun_rule':'no automatic reruns or discarded timing samples', 'practical_tie_percent':args.tie_percent},
                'selected_cases':len(eligible), 'inventory_cases':len(records), 'versions':{}, 'source_sha256':{}}
    manifest['arguments'] = {k:str(v) if isinstance(v,Path) else v for k,v in vars(args).items()}
    if args.preparation_manifest:
        manifest['preparation_manifest_sha256']=digest(args.preparation_manifest.read_bytes())
        manifest['public_preparation']={k:v for k,v in preparation.items() if k not in ('cases','streams')}
    for directory,name in ((ROOT,'rust'),(args.cpp_source,'cpp')):
        for cmd in (('revision','rev-parse','HEAD'),('status','status','--short')):
            manifest['versions'][name+'_'+cmd[0]]=subprocess.check_output(['git','-C',str(directory),*cmd[1:]],text=True).strip()
    manifest['versions']['oracle_pin']=(args.cpp_source/'oracle/PIN').read_text()
    for p in Path(__file__).parent.rglob('*'):
        if p.is_file() and p.suffix in ('.py','.cpp','.h','.rs','.toml','.txt') and 'target' not in p.parts:
            manifest['source_sha256'][str(p.relative_to(ROOT))]=digest(p.read_bytes())
    save(args.out/'manifest.json',manifest)
    if args.inventory_only:
        print(json.dumps(dict(collections.Counter(r['status'] for r in records))))
        return
    if os.name!='nt':
        ap.error('workers require Windows x64')
    native=args.build/'Release/kdu_corpus_worker.exe'
    rust=args.build/'rust-v3/release/corpus_worker.exe'
    manifest['binary_sha256']={str(p):digest(p.read_bytes()) for p in [native,rust] if p.exists()}
    manifest['cmake_cache']=(args.build/'CMakeCache.txt').read_text()
    manifest['rustc']=subprocess.check_output(['rustc','-Vv'],text=True)
    cache=args.out/'private-runtime'
    cache.mkdir()
    private=cache/'kdu-embedded.dll'
    if 'kdu' in actors:
        from probe import PE
        from run import VIEWER_SHA256
        if not args.viewer or not args.dependencies:
            ap.error('Kakadu requires --viewer and --dependencies')
        pe=PE(args.viewer)
        if digest(pe.data)!=VIEWER_SHA256:
            ap.error('unrecognized Kakadu viewer binary')
        manifest['viewer']=pe.inspect()
        manifest['dependencies_sha256']={}
        for p in args.dependencies.glob('*.dll'):
            if p.name.lower()!='kdu-embedded.dll':
                shutil.copy2(p,cache/p.name)
                manifest['dependencies_sha256'][p.name]=digest(p.read_bytes())
        image=bytearray(pe.data)
        struct.pack_into('<H',image,pe.pe+22,pe.u16(pe.pe+22)|0x2000)
        struct.pack_into('<I',image,pe.opt+16,0)
        private.write_bytes(image)
    save(args.out/'manifest.json',manifest)
    rounds, comparisons, errors = [], {}, []
    difference_previews=0
    journal=(args.out/'rounds.jsonl').open('w',encoding='utf-8',buffering=1)
    for trial in range(args.trials):
        workers={}
        cases=list(eligible)
        random.Random(args.seed+trial).shuffle(cases)
        creation=actors[trial%len(actors):]+actors[:trial%len(actors)]
        try:
            for actor in creation:
                workers[actor]=Worker([rust] if actor=='rust' else [native,actor,private],1<<args.cpu,args.out/f'{actor}.{trial}.stderr',args.timeout)
            for index,r in enumerate(cases):
                pixels, active = {}, []
                for actor in creation:
                    try:
                        out=args.out/f'current-{actor}.raw'
                        loaded=workers[actor].send('load',r['path'],out,r['width'],r['height'],r['components'])
                        if not loaded.get('loaded') or not loaded.get('validated'):
                            raise RuntimeError('worker did not validate load')
                        pixels[actor]=out.read_bytes()
                        if len(pixels[actor])!=r['width']*r['height']*r['components']:
                            raise RuntimeError('output size mismatch')
                        active.append(actor)
                    except Exception as e:
                        errors.append({'id':r['id'],'trial':trial,'actor':actor,'stage':'load','error':str(e)})
                        # A native fault/timeout must not poison every subsequent corpus case.
                        workers[actor].close()
                        workers[actor]=Worker([rust] if actor=='rust' else [native,actor,private],1<<args.cpu,args.out/f'{actor}.{trial}.{index}.stderr',args.timeout)
                d={'id':r['id'],'trial':trial,'output_sha256':{a:digest(v) for a,v in pixels.items()},'pairs':{}}
                for a,b in itertools.combinations(active,2):
                    d['pairs'][a+'_'+b]=differences(pixels[a],pixels[b],r['components'])
                d['all_exact']=len(active)==len(actors) and len(set(d['output_sha256'].values()))==1
                d['neo_openjpeg_exact']=all(a in pixels for a in ('cpp','rust','opj')) and len({d['output_sha256'][a] for a in ('cpp','rust','opj')})==1
                if r['id'] in originals:
                    original=Path(originals[r['id']]).read_bytes()
                    d['original_sha256']=digest(original)
                    if r.get('original_pixel_sha256') and r['original_pixel_sha256']!=d['original_sha256']:
                        d['original_lossless_failed']=True
                        errors.append({'id':r['id'],'trial':trial,'stage':'original_provenance','error':'original pixels changed since preparation'})
                    d['versus_original']={a:differences(v,original,r['components']) for a,v in pixels.items()}
                    d['original_lossless_failed']=d.get('original_lossless_failed',False) or (r['source'] in args.lossless_source and any(v['different_samples'] for v in d['versus_original'].values()))
                    if d['original_lossless_failed']:
                        errors.append({'id':r['id'],'trial':trial,'stage':'original_lossless','error':'lossless output differs from original'})
                elif r['source'] in args.lossless_source:
                    d['original_lossless_failed']=True
                    errors.append({'id':r['id'],'trial':trial,'stage':'original_lossless','error':'missing original reference'})
                if trial==0 and difference_previews<10 and 'kdu' in pixels and 'opj' in pixels and pixels['kdu']!=pixels['opj']:
                    import numpy as np
                    from PIL import Image
                    x=np.frombuffer(pixels['kdu'],dtype=np.uint8).astype(np.int16)
                    y=np.frombuffer(pixels['opj'],dtype=np.uint8).astype(np.int16)
                    delta=np.abs(x-y).reshape(r['height'],r['width'],r['components']).max(axis=2)
                    Image.fromarray(np.clip(delta*32,0,255).astype(np.uint8)).save(args.out/f'difference-{r["id"][:16]}-x32.png')
                    difference_previews+=1
                previous=comparisons.get(r['id'])
                if previous and previous['output_sha256']!=d['output_sha256']:
                    errors.append({'id':r['id'],'trial':trial,'stage':'cross_trial_output','error':'output hashes differ'})
                    d['all_exact']=False
                if previous and previous.get('cross_trial_unstable'):
                    d['all_exact']=False
                d['cross_trial_unstable']=bool(previous and (previous.get('cross_trial_unstable') or previous['output_sha256']!=d['output_sha256']))
                comparisons[r['id']]=d
                if args.validate_only:
                    if index%50==0 or index==len(cases)-1:
                        save(args.out/'comparisons.json',list(comparisons.values()));save(args.out/'errors.json',errors)
                        print(f'validation trial {trial+1}/{args.trials}: {index+1}/{len(cases)}; exact={d["all_exact"]}; errors={len(errors)}',flush=True)
                    continue
                warm=32 if r['width']*r['height']*r['components']<=65536 else 4
                batches={}
                for a in active:
                    try:
                        batches[a]=min(2048,max(1,round(args.batch_ms*1000/workers[a].batch(1,warm))))
                    except Exception as e:
                        errors.append({'id':r['id'],'trial':trial,'actor':a,'stage':'calibration','error':str(e)})
                for n in range(len(actors)*2):
                    base=actors if n<len(actors) else tuple(reversed(actors))
                    shift=(n+trial)%len(actors)
                    order=base[shift:]+base[:shift]
                    for a in order:
                        if a not in batches:
                            continue
                        try:
                            before=load_sample()
                            us=workers[a].batch(batches[a],0)
                            after=load_sample()
                            load=None if not before or not after or after[1]<=before[1] else 1-(after[0]-before[0])/(after[1]-before[1])
                            row={'id':r['id'],'trial':trial,'round':n,'order':order,'actor':a,'batch':batches[a],
                                 'warm':0,'us':us,'system_load_including_bench':load}
                            rounds.append(row)
                            journal.write(json.dumps(row)+'\n')
                        except Exception as e:
                            errors.append({'id':r['id'],'trial':trial,'actor':a,'stage':'timing','error':str(e)})
                            del batches[a]
                if index%50==0 or index==len(cases)-1:
                    save(args.out/'comparisons.json',list(comparisons.values()));save(args.out/'errors.json',errors)
                    print(f'trial {trial+1}/{args.trials}: {index+1}/{len(cases)} cases; exact={d["all_exact"]}; errors={len(errors)}',flush=True)
        finally:
            for w in workers.values():
                w.close()
    journal.close()
    result=summary(records,rounds,list(comparisons.values()),actors,args.trials,args.tie_percent/100)
    result['validation_counts']={'attempted':len(comparisons),'all_actor_byte_identical':sum(d['all_exact'] and not d.get('original_lossless_failed') and not d.get('cross_trial_unstable') for d in comparisons.values()),
                                 'neo_openjpeg_byte_identical':sum(d['neo_openjpeg_exact'] for d in comparisons.values()),'errors':len(errors)}
    save(args.out/'summary.json',result)
    manifest['finished_utc']=time.strftime('%Y-%m-%dT%H:%M:%SZ',time.gmtime())
    save(args.out/'manifest.json',manifest)
    print(json.dumps({k:v for k,v in result.items() if k!='cases' and not k.startswith('strata')},indent=2))
    if errors:
        raise SystemExit(1)


if __name__=='__main__':
    main()
