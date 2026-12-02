#!/usr/bin/env python3
# SPDX-License-Identifier: BSD-2-Clause
"""Create a compact report/CSV from preserved benchmark evidence, without rerunning codecs."""
import argparse
import collections
import csv
import json
import math
from pathlib import Path
import statistics


def read(folder, name):
    return json.loads((folder/name).read_text(encoding='utf-8'))


def aggregate(rows, actors):
    if not rows:
        return None
    totals = {a:sum(r['median_us'][a] for r in rows)/1000 for a in actors}
    speeds = {a:math.exp(statistics.mean(math.log(r['median_us']['kdu']/r['median_us'][a]) for r in rows)) for a in actors if a!='kdu'}
    return totals, speeds


def main():
    ap=argparse.ArgumentParser(description=__doc__)
    ap.add_argument('--decode',action='append',type=Path,default=[])
    ap.add_argument('--control',type=Path)
    ap.add_argument('--encode',action='append',type=Path,default=[])
    ap.add_argument('--public-manifest',type=Path)
    ap.add_argument('--out',type=Path,required=True)
    args=ap.parse_args()
    args.out.mkdir(parents=True,exist_ok=True)
    lines=['# JPEG 2000 corpus benchmark results','',
           'These results measure fresh-decoder, warm-cache, single-thread U8 application requests on one Windows machine. '
           'Kakadu means the verified Firestorm 81788 embedded Kakadu 8.6.1 tile-output path in fast mode, not an unrestricted SDK benchmark. '
           'OpenJPEG means the pinned patched oracle, not the stock release DLL.','']
    if args.public_manifest:
        p=json.loads(args.public_manifest.read_text())
        lines += ['## Public corpus','',
                  f"[Oxford DTD]({p['source_url']}) supplied {p['discovered_jpegs']:,} JPEG texture images across 47 categories. "
                  f"Preparation selected {p['selected_jpegs']:,} images and produced {len(p['streams']):,} J2K streams, with {len(p['excluded'])} preparation exclusions. "
                  'The reference originals are the frozen JPEG-decoded RGB bytes; they are not lossless camera originals. '
                  'No resizing, EXIF rotation or ICC transform was applied. One pinned OpenJPEG encoder produced both 5/3 lossless and 9/7 ratio-20 inputs for every decoder.','',
                  f"Archive SHA-256: `{p['archive']['sha256']}`.", '']
    if args.control:
        c=read(args.control,'summary.json')['cases']
        ratios=[100*(r['median_us']['control']/r['median_us']['cpp']-1) for r in c if r['common_timed']]
        lines += ['## Measurement control','',
                  f"An identical-build comparison covered {len(ratios)} fixtures. Its per-fixture median differences ranged from {min(ratios):+.2f}% to {max(ratios):+.2f}%. "
                  'Effects of comparable size require caution. Practical win/tie/loss bands are not statistical confidence intervals.','']
    csv_rows=[]
    for folder in args.decode:
        s=read(folder,'summary.json');m=read(folder,'manifest.json');iv=read(folder,'inventory.json')
        cs=read(folder,'comparisons.json');errors=read(folder,'errors.json')
        by_id={r['id']:r for r in iv if 'id' in r};comp={r['id']:r for r in cs}
        actors=m['protocol']['actors']
        lines += [f'## Decode: {folder.name}','',
                  f"Inventory: {len(iv):,} unique stream records; statuses {json.dumps(s['inventory_counts'])}. "
                  f"Selected {m['selected_cases']:,} cases; {m['protocol']['trials']} trials, "
                  f"{m['protocol']['rounds']} balanced-order batches per trial, target {m['protocol']['batch_ms']:g} ms per batch. "
                  f"Recorded errors: {len(errors)}. All eligible inputs are attempted; failures are not counted as fast decodes.",'']
        groups=collections.defaultdict(list)
        for r in s['cases']:
            original=by_id[r['id']];d=comp.get(r['id'],{})
            if r['common_timed']:
                groups[(r['source'],r['wavelet'])].append(r)
            csv_rows.append({'run':folder.name,'id':r['id'],'source':r['source'],'category':original.get('category',''),
                             'width':r['width'],'height':r['height'],'components':r['components'],'wavelet':r['wavelet'],
                             'input_bytes':original['input_bytes'],'common_timed':r['common_timed'],
                             'all_exact':r['all_exact'],'neo_openjpeg_exact':r['neo_openjpeg_exact'],
                             **{a+'_us':r['median_us'].get(a,'') for a in ('kdu','cpp','rust','opj')}})
        if groups and 'kdu' in actors:
            lines += ['Times below are sums of per-image median latencies, in milliseconds. Speedups are geometric means of per-image Kakadu/actor ratios. '
                      '**The all-successful table can include different reconstructed outputs; it is a latency comparison, not a claim of pixel identity or equivalent quality.**','',
                      '| Source | Wavelet | N | Kakadu ms | C++ ms | Rust ms | OpenJPEG ms | C++ speedup vs Kakadu | Rust speedup vs Kakadu |',
                      '|---|---|---:|---:|---:|---:|---:|---:|---:|']
            for (source,wavelet),rows in sorted(groups.items()):
                t,g=aggregate(rows,actors)
                lines.append(f"| {source} | {wavelet} | {len(rows):,} | {t['kdu']:.1f} | {t.get('cpp',0):.1f} | {t.get('rust',0):.1f} | {t.get('opj',0):.1f} | {g.get('cpp',0):.3f}x | {g.get('rust',0):.3f}x |")
            lines += ['', 'For the separate byte-identical common cohort:', '',
                      '| Source | Wavelet | N | C++ speedup vs Kakadu | Rust speedup vs Kakadu |',
                      '|---|---|---:|---:|---:|']
            for (source,wavelet),rows in sorted(groups.items()):
                exact=[r for r in rows if r['all_exact']]
                if exact:
                    _,g=aggregate(exact,actors)
                    lines.append(f"| {source} | {wavelet} | {len(exact):,} | {g.get('cpp',0):.3f}x | {g.get('rust',0):.3f}x |")
            lines += ['']
            worst=sorted((r for rows in groups.values() for r in rows if 'cpp' in r['median_us']),key=lambda r:r['median_us']['kdu']/r['median_us']['cpp'])[:10]
            lines += ['Largest C++ slowdowns / smallest wins on successfully timed inputs:', '',
                      '| Stream hash prefix | Source | Geometry | C++ speedup vs Kakadu |',
                      '|---|---|---|---:|']
            for r in worst:
                lines.append(f"| `{r['id'][:16]}` | {r['source']} | {r['width']}x{r['height']}x{r['components']} | {r['median_us']['kdu']/r['median_us']['cpp']:.3f}x |")
            lines += ['']
        deltas=[]
        for d in cs:
            pair=d.get('pairs',{}).get('kdu_opj',d.get('pairs',{}).get('opj_kdu'))
            if pair and pair['different_samples']:
                deltas.append(pair)
        lines += [f"Cross-codec validation: {s['validation_counts']['all_actor_byte_identical']:,} inputs byte-identical across all actors; "
                  f"{s['validation_counts']['neo_openjpeg_byte_identical']:,} with identical C++/Rust/OpenJPEG outputs. "
                  f"Kakadu/OpenJPEG outputs differ on {len(deltas):,} compared inputs. "
                  +(f"Largest absolute U8 difference: {max(x['max_abs'] for x in deltas)}; largest per-image RMSE: {max(x['rmse'] for x in deltas):.6f}." if deltas else ''),'']
        if errors:
            lines += ['Recorded failures (including adapter exits; these do not establish a defect in an unrestricted Kakadu SDK):','']
            for e in errors[:30]:
                name=Path(by_id[e['id']]['path']).name
                lines.append(f"- `{e['id'][:16]}` ({name}), actor {e.get('actor','all')}, trial {e.get('trial','?')}, {e.get('stage','?')}: {e['error']}")
            if len(errors)>30:
                lines.append(f'- {len(errors)-30} further errors retained in errors.json.')
            lines += ['']
        exclusions=collections.Counter(reason for r in iv for reason in r.get('exclusions',[]))
        if exclusions:
            lines += ['Adapter/inventory exclusions: '+', '.join(f'{k}: {v}' for k,v in sorted(exclusions.items()))+'.','']
        lines += [f"Evidence directory: `{folder}`. Revisions: C++ `{m['versions']['cpp_revision']}`, Rust `{m['versions']['rust_revision']}`. "
                  'The evidence includes raw batches, hashes, pixel metrics, failure records and source aliases. Private paths and codestreams should remain local.','']
    for folder in args.encode:
        e=read(folder,'results.json')
        lines += [f'## Encode validation: {folder.name}','',
                  f"{len(e['results'])} input/mode rows, {len(e['failures'])} recorded failures. "
                  f"{sum(r.get('byte_identical',False) for r in e['results'])} rows emitted byte-identical C++/Rust/OpenJPEG streams. "
                  'Lossless outputs are independently decoded against the supplied originals. These smoke measurements establish harness operation, not corpus-wide performance. '
                  '**Kakadu encoding is unavailable in this harness: only its decode ABI is verified.**','']
    lines += ['## Interpretation limits','',
              'One CPU and compiler configuration; no universal JPEG 2000 ranking follows. '
              'Synthetic public codestreams share a fixed encoder recipe, while cached local streams retain their original coding choices. '
              'Report those suites separately. The exact-output subset can have a different content distribution from the full successful corpus. '
              'This run does not measure cold-cache behavior, retained decoders, memory peaks, reduced resolutions, partial downloads or multithreaded throughput.','']
    (args.out/'benchmark-report.md').write_text('\n'.join(lines),encoding='utf-8')
    if csv_rows:
        with (args.out/'per-image.csv').open('w',newline='',encoding='utf-8') as f:
            w=csv.DictWriter(f,fieldnames=list(csv_rows[0]));w.writeheader();w.writerows(csv_rows)
    print(args.out/'benchmark-report.md')


if __name__=='__main__':main()
