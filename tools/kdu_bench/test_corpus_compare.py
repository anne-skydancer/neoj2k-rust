# SPDX-License-Identifier: BSD-2-Clause
"""Meaningful inventory/metric/coverage regressions; native integration is the five-fixture smoke."""
import struct
import tempfile
import unittest
from pathlib import Path
from corpus_compare import header, inventory, differences, summary

def fixture(w=32,h=32,c=3,precision=8,tiles=1,transform=1):
    def segment(marker,body):
        return struct.pack('>HH',marker,len(body)+2)+body
    siz=struct.pack('>HIIIIIIIIH',0,w,h,0,0,w//tiles,h,0,0,c)+bytes([precision-1,1,1])*c
    cod=struct.pack('>BBHBBBBBB',0,0,1,1,0,4,4,0,transform)
    return b'\xff\x4f'+segment(0xff51,siz)+segment(0xff52,cod)+b'\xff\xd9'

class InventoryTests(unittest.TestCase):
    def test_normal_geometry(self):
        r=header(fixture())
        self.assertEqual((r['width'],r['height'],r['components'],r['wavelet']),(32,32,3,'5/3'))
        self.assertEqual(r['exclusions'],[])
    def test_exclusions_are_explicit(self):
        self.assertIn('adapter_multi_tile',header(fixture(tiles=2))['exclusions'])
        self.assertIn('adapter_precision_or_signed',header(fixture(precision=16))['exclusions'])
        self.assertIn('missing_terminal_eoc',header(fixture()[:-2])['exclusions'])
        with self.assertRaises(ValueError):header(b'not j2k')
    def test_bounded_marker(self):
        with self.assertRaises(ValueError):header(b'\xff\x4f\xff\x51\xff\xff')
    def test_duplicate_and_missing_accounting(self):
        with tempfile.TemporaryDirectory() as t:
            root=Path(t);(root/'a.j2k').write_bytes(fixture());(root/'b.j2k').write_bytes(fixture())
            (root/'bad.jp2').write_bytes(b'bad')
            r=inventory([f'local={root}',f'absent={root}/absent'])
            self.assertEqual(len(r),3)
            self.assertEqual(len(next(x for x in r if x['status']=='eligible')['aliases']),2)
            self.assertEqual({x['status'] for x in r},{'eligible','excluded','missing_source'})

class ResultTests(unittest.TestCase):
    def test_signed_difference_does_not_wrap(self):
        r=differences(bytes([0,255,10,9]),bytes([255,0,10,10]),2)
        self.assertEqual(r['different_samples'],3)
        self.assertEqual(r['max_abs'],255)
        self.assertEqual(r['per_component'][0]['samples'],2)
    def test_incomplete_trials_do_not_enter_common_cohort(self):
        records=[dict(id='a',source='s',status='eligible',width=1,height=1,components=1,wavelet='5/3')]
        actors=('kdu','cpp');rounds=[dict(id='a',actor=a,trial=0,us=2 if a=='kdu' else 1) for a in actors for n in range(4)]
        comps=[dict(id='a',all_exact=True,neo_openjpeg_exact=True)]
        r=summary(records,rounds,comps,actors,1,.03)
        self.assertEqual(r['all_exact_common_cohort']['count'],1)
        self.assertEqual(r['all_exact_common_cohort']['versus_kdu']['cpp']['geomean_speedup'],2)
        self.assertEqual(summary(records,rounds,comps,actors,2,.03)['all_exact_common_cohort']['count'],0)
        comps[0]['original_lossless_failed']=True
        self.assertEqual(summary(records,rounds,comps,actors,1,.03)['all_exact_common_cohort']['count'],0)

if __name__=='__main__':unittest.main()
