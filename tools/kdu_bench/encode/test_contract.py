# SPDX-License-Identifier: BSD-2-Clause
"""Checks scientific result semantics and refusal of changed source originals."""
import importlib.util
import json
from pathlib import Path
import tempfile
import unittest

spec = importlib.util.spec_from_file_location('encode_comparison',Path(__file__).with_name('compare.py'))
comparison = importlib.util.module_from_spec(spec)
spec.loader.exec_module(comparison)


class Contract(unittest.TestCase):
    def test_alpha_error_does_not_pollute_rgb_quality(self):
        result = comparison.quality(bytes([10,20,30,255,40,50,60,0]),bytes([10,20,30,254,40,50,60,2]),4)
        self.assertFalse(result['exact_original'])
        for component in result['components'][:3]:
            self.assertEqual(component['different_samples'],0)
            self.assertIsNone(component['psnr_db'])
        alpha = result['components'][3]
        self.assertEqual(alpha['different_samples'],2)
        self.assertEqual(alpha['max_abs_error'],2)
        self.assertEqual(alpha['mae'],1.5)
        self.assertAlmostEqual(alpha['rmse'],(2.5)**.5)

    def test_changed_original_is_refused_before_measurement(self):
        with tempfile.TemporaryDirectory() as tmp:
            folder = Path(tmp)
            manifest = comparison.fixtures(folder)
            rows = comparison.inventory(manifest)
            raw = Path(rows[0]['raw'])
            data = bytearray(raw.read_bytes())
            data[0] ^= 1
            raw.write_bytes(data)
            with self.assertRaisesRegex(ValueError,'SHA differs'):
                comparison.inventory(manifest)

    def test_missing_provenance_is_refused(self):
        with tempfile.TemporaryDirectory() as tmp:
            manifest = comparison.fixtures(Path(tmp))
            data = json.loads(manifest.read_text())
            del data['cases'][0]['provenance']
            manifest.write_text(json.dumps(data))
            with self.assertRaisesRegex(ValueError,'provenance'):
                comparison.inventory(manifest)


if __name__ == '__main__': unittest.main()
