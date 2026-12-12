// SPDX-License-Identifier: BSD-2-Clause
// Copyright (c) 2026, Anne Skydancer (neo-j2k)

//! Direct native-Rust ISO/IEC 15444-4:2024 (ITU-T Rec. T.803, 02/2024) conformance qualification,
//! independent of the C++ oracle (`NJ2K_ORACLE_NO_BUILD=1`):
//! - Class 0, Profiles 0 and 1 (Tables C.4 and C.5, 26 test points across 23 codestreams);
//! - Class 1, Profiles 0 and 1 (Tables C.6 and C.7, all 23 codestreams, 1T and 4T executor parity);
//! - Class 1HF high-fidelity (`hifi_p1_02.j2k`, Table C.8, executed automatically when present);
//! - Annex G JP2 file-format reader (`file1.jp2 .. file9.jp2`, `cdef` reordering on `file2.jp2`,
//!   and Table G.1 pixel tolerances against `jp2_1/4/6/9.tif` for in-scope colourspaces);
//! - Annex D Part 1 encoder matrix across odd dimensions, 1..=4 components, reversible 5/3 and
//!   multi-layer irreversible 9/7, 1T/4T byte identity, marker structure, and round-trip accuracy.

#![cfg(not(miri))]
#![forbid(unsafe_code)]

use std::path::PathBuf;

use neo_j2k::{ComponentInfo, DecodeParams, Decoder, DecoderConfig, Executor, Format, Jp2Channels, Limits};
use neo_j2k_testkit::pgx::read_pgx;
use neo_j2k_testkit::pool::Pool;
use neo_j2k_testkit::tiff::read_tiff_rgb8;

struct TestHost {
    pool: Pool,
}

impl TestHost {
    const fn new(concurrency: u32) -> Self {
        Self {
            pool: Pool::new(concurrency.saturating_sub(1)),
        }
    }
}

impl Executor for TestHost {
    fn concurrency(&self) -> usize {
        self.pool.concurrency() as usize
    }

    fn parallel_for(&self, count: usize, job: &(dyn Fn(usize) + Sync)) {
        self.pool
            .parallel_for(u32::try_from(count).expect("job count fits u32"), &|idx| {
                job(idx as usize);
            });
    }
}

/// Resolves `NJ2K_TESTDATA`: returns `None` only when the variable is unset or empty; panics if it
/// is set (for example in CI) to a missing or incomplete directory so conformance cannot skip silently.
fn required_testdata_or_skip(test_name: &str) -> Option<PathBuf> {
    let Some(raw) = std::env::var_os("NJ2K_TESTDATA") else {
        eprintln!("skipping {test_name}: NJ2K_TESTDATA is not set (run tools/fetch_testdata.py)");
        return None;
    };
    if raw.is_empty() {
        eprintln!("skipping {test_name}: NJ2K_TESTDATA is empty (run tools/fetch_testdata.py)");
        return None;
    }
    let dir = PathBuf::from(raw);
    let sentinel = dir.join("input/conformance/p0_01.j2k");
    assert!(
        sentinel.is_file(),
        "{test_name}: NJ2K_TESTDATA='{}' is set, but '{}' is missing (run tools/fetch_testdata.py)",
        dir.display(),
        sentinel.display()
    );
    Some(dir)
}

fn decode_stream(
    bytes: &[u8],
    format: Format,
    reduce: u32,
    components: Option<&[u32]>,
    jp2_channels: Jp2Channels,
    executor: Option<&dyn Executor>,
) -> (Vec<ComponentInfo>, Vec<Vec<i32>>) {
    let config = DecoderConfig {
        format,
        reduce,
        limits: Limits::default(),
        ..DecoderConfig::default()
    };
    let mut decoder = Decoder::new(config);
    let params = DecodeParams {
        max_layers: 0,
        strict: false,
        components,
        jp2_channels,
        executor,
    };
    let img = decoder.decode(bytes, params).expect("conformance stream must decode");
    let infos = img.components.iter().map(neo_j2k::DecodedComponent::info).collect();
    let planes = img.components.iter().map(|c| c.samples().to_vec()).collect();
    (infos, planes)
}

struct Class1Case {
    input: &'static str,
    reduce: u32,
    reference: &'static str,
    peak: &'static [i64],
    mse: &'static [f64],
}

// ITU-T Rec. T.803 (02/2024), Tables C.6 and C.7.
const CLASS1_CASES: &[Class1Case] = &[
    Class1Case {
        input: "p0_01.j2k",
        reduce: 0,
        reference: "c1p0_01",
        peak: &[0],
        mse: &[0.0],
    },
    Class1Case {
        input: "p0_02.j2k",
        reduce: 0,
        reference: "c1p0_02",
        peak: &[0],
        mse: &[0.0],
    },
    Class1Case {
        input: "p0_03.j2k",
        reduce: 0,
        reference: "c1p0_03",
        peak: &[0],
        mse: &[0.0],
    },
    Class1Case {
        input: "p0_04.j2k",
        reduce: 0,
        reference: "c1p0_04",
        peak: &[5, 4, 6],
        mse: &[0.776, 0.626, 1.070],
    },
    Class1Case {
        input: "p0_05.j2k",
        reduce: 0,
        reference: "c1p0_05",
        peak: &[2, 2, 2, 0],
        mse: &[0.319, 0.323, 0.317, 0.0],
    },
    Class1Case {
        input: "p0_06.j2k",
        reduce: 0,
        reference: "c1p0_06",
        peak: &[635, 403, 378, 0],
        mse: &[11287.0, 6124.0, 3968.0, 0.0],
    },
    Class1Case {
        input: "p0_07.j2k",
        reduce: 0,
        reference: "c1p0_07",
        peak: &[0, 0, 0],
        mse: &[0.0, 0.0, 0.0],
    },
    Class1Case {
        input: "p0_08.j2k",
        reduce: 1,
        reference: "c1p0_08",
        peak: &[0, 0, 0],
        mse: &[0.0, 0.0, 0.0],
    },
    Class1Case {
        input: "p0_09.j2k",
        reduce: 0,
        reference: "c1p0_09",
        peak: &[0],
        mse: &[0.0],
    },
    Class1Case {
        input: "p0_10.j2k",
        reduce: 0,
        reference: "c1p0_10",
        peak: &[0, 0, 0],
        mse: &[0.0, 0.0, 0.0],
    },
    Class1Case {
        input: "p0_11.j2k",
        reduce: 0,
        reference: "c1p0_11",
        peak: &[0],
        mse: &[0.0],
    },
    Class1Case {
        input: "p0_12.j2k",
        reduce: 0,
        reference: "c1p0_12",
        peak: &[0],
        mse: &[0.0],
    },
    Class1Case {
        input: "p0_13.j2k",
        reduce: 0,
        reference: "c1p0_13",
        peak: &[0, 0, 0, 0],
        mse: &[0.0, 0.0, 0.0, 0.0],
    },
    Class1Case {
        input: "p0_14.j2k",
        reduce: 0,
        reference: "c1p0_14",
        peak: &[0, 0, 0],
        mse: &[0.0, 0.0, 0.0],
    },
    Class1Case {
        input: "p0_15.j2k",
        reduce: 0,
        reference: "c1p0_15",
        peak: &[0],
        mse: &[0.0],
    },
    Class1Case {
        input: "p0_16.j2k",
        reduce: 0,
        reference: "c1p0_16",
        peak: &[0],
        mse: &[0.0],
    },
    Class1Case {
        input: "p1_01.j2k",
        reduce: 0,
        reference: "c1p1_01",
        peak: &[0],
        mse: &[0.0],
    },
    Class1Case {
        input: "p1_02.j2k",
        reduce: 0,
        reference: "c1p1_02",
        peak: &[5, 4, 6],
        mse: &[0.765, 0.616, 1.051],
    },
    Class1Case {
        input: "p1_03.j2k",
        reduce: 0,
        reference: "c1p1_03",
        peak: &[2, 2, 1, 0],
        mse: &[0.311, 0.280, 0.267, 0.0],
    },
    Class1Case {
        input: "p1_04.j2k",
        reduce: 0,
        reference: "c1p1_04",
        peak: &[624],
        mse: &[3080.0],
    },
    Class1Case {
        input: "p1_05.j2k",
        reduce: 0,
        reference: "c1p1_05",
        peak: &[40, 40, 40],
        mse: &[8.458, 9.716, 10.154],
    },
    Class1Case {
        input: "p1_06.j2k",
        reduce: 0,
        reference: "c1p1_06",
        peak: &[2, 2, 2],
        mse: &[0.6, 0.6, 0.6],
    },
    Class1Case {
        input: "p1_07.j2k",
        reduce: 0,
        reference: "c1p1_07",
        peak: &[0, 0],
        mse: &[0.0, 0.0],
    },
];

struct Class0Case {
    label: &'static str,
    input: &'static str,
    reduce: u32,
    reference: &'static str,
    peak: i64,
    mse: f64,
}

// ITU-T Rec. T.803 (02/2024), Tables C.4 and C.5.
const CLASS0_CASES: &[Class0Case] = &[
    Class0Case {
        label: "c0p0_01",
        input: "p0_01.j2k",
        reduce: 0,
        reference: "c0p0_01",
        peak: 0,
        mse: 0.0,
    },
    Class0Case {
        label: "c0p0_02",
        input: "p0_02.j2k",
        reduce: 0,
        reference: "c0p0_02",
        peak: 0,
        mse: 0.0,
    },
    Class0Case {
        label: "c0p0_03r0",
        input: "p0_03.j2k",
        reduce: 0,
        reference: "c0p0_03r0",
        peak: 0,
        mse: 0.0,
    },
    Class0Case {
        label: "c0p0_03r1",
        input: "p0_03.j2k",
        reduce: 1,
        reference: "c0p0_03r1",
        peak: 0,
        mse: 0.0,
    },
    Class0Case {
        label: "c0p0_04",
        input: "p0_04.j2k",
        reduce: 3,
        reference: "c0p0_04",
        peak: 33,
        mse: 55.8,
    },
    Class0Case {
        label: "c0p0_05",
        input: "p0_05.j2k",
        reduce: 3,
        reference: "c0p0_05",
        peak: 54,
        mse: 68.0,
    },
    Class0Case {
        label: "c0p0_06",
        input: "p0_06.j2k",
        reduce: 3,
        reference: "c0p0_06",
        peak: 109,
        mse: 743.0,
    },
    Class0Case {
        label: "c0p0_07",
        input: "p0_07.j2k",
        reduce: 0,
        reference: "c0p0_07",
        peak: 10,
        mse: 0.34,
    },
    Class0Case {
        label: "c0p0_08",
        input: "p0_08.j2k",
        reduce: 5,
        reference: "c0p0_08",
        peak: 7,
        mse: 6.72,
    },
    Class0Case {
        label: "c0p0_09",
        input: "p0_09.j2k",
        reduce: 2,
        reference: "c0p0_09",
        peak: 4,
        mse: 1.47,
    },
    Class0Case {
        label: "c0p0_10",
        input: "p0_10.j2k",
        reduce: 0,
        reference: "c0p0_10",
        peak: 10,
        mse: 2.84,
    },
    Class0Case {
        label: "c0p0_11",
        input: "p0_11.j2k",
        reduce: 0,
        reference: "c0p0_11",
        peak: 0,
        mse: 0.0,
    },
    Class0Case {
        label: "c0p0_12",
        input: "p0_12.j2k",
        reduce: 0,
        reference: "c0p0_12",
        peak: 0,
        mse: 0.0,
    },
    Class0Case {
        label: "c0p0_13",
        input: "p0_13.j2k",
        reduce: 0,
        reference: "c0p0_13",
        peak: 0,
        mse: 0.0,
    },
    Class0Case {
        label: "c0p0_14",
        input: "p0_14.j2k",
        reduce: 2,
        reference: "c0p0_14",
        peak: 0,
        mse: 0.0,
    },
    Class0Case {
        label: "c0p0_15r0",
        input: "p0_15.j2k",
        reduce: 0,
        reference: "c0p0_15r0",
        peak: 0,
        mse: 0.0,
    },
    Class0Case {
        label: "c0p0_15r1",
        input: "p0_15.j2k",
        reduce: 1,
        reference: "c0p0_15r1",
        peak: 0,
        mse: 0.0,
    },
    Class0Case {
        label: "c0p0_16",
        input: "p0_16.j2k",
        reduce: 0,
        reference: "c0p0_16",
        peak: 0,
        mse: 0.0,
    },
    Class0Case {
        label: "c0p1_01",
        input: "p1_01.j2k",
        reduce: 0,
        reference: "c0p1_01",
        peak: 0,
        mse: 0.0,
    },
    Class0Case {
        label: "c0p1_02",
        input: "p1_02.j2k",
        reduce: 3,
        reference: "c0p1_02",
        peak: 35,
        mse: 74.0,
    },
    Class0Case {
        label: "c0p1_03",
        input: "p1_03.j2k",
        reduce: 3,
        reference: "c0p1_03",
        peak: 28,
        mse: 18.8,
    },
    Class0Case {
        label: "c0p1_04r0",
        input: "p1_04.j2k",
        reduce: 0,
        reference: "c0p1_04r0",
        peak: 2,
        mse: 0.550,
    },
    Class0Case {
        label: "c0p1_04r3",
        input: "p1_04.j2k",
        reduce: 3,
        reference: "c0p1_04r3",
        peak: 128,
        mse: 2042.0,
    },
    Class0Case {
        label: "c0p1_05",
        input: "p1_05.j2k",
        reduce: 4,
        reference: "c0p1_05",
        peak: 128,
        mse: 16384.0,
    },
    Class0Case {
        label: "c0p1_06",
        input: "p1_06.j2k",
        reduce: 1,
        reference: "c0p1_06",
        peak: 128,
        mse: 16384.0,
    },
    Class0Case {
        label: "c0p1_07",
        input: "p1_07.j2k",
        reduce: 0,
        reference: "c0p1_07",
        peak: 0,
        mse: 0.0,
    },
];

#[test]
fn t803_class1_profile0_and_profile1_conformance() {
    let Some(data) = required_testdata_or_skip("t803_class1_profile0_and_profile1_conformance") else {
        return;
    };
    let host4 = TestHost::new(4);

    for t in CLASS1_CASES {
        let in_path = data.join("input/conformance").join(t.input);
        let bytes = std::fs::read(&in_path).unwrap_or_else(|e| panic!("{}: {e}", in_path.display()));
        let (infos1, planes1) = decode_stream(&bytes, Format::J2k, t.reduce, None, Jp2Channels::Ignore, None);
        let (_infos4, planes4) = decode_stream(&bytes, Format::J2k, t.reduce, None, Jp2Channels::Ignore, Some(&host4));
        assert_eq!(
            planes1, planes4,
            "{} r{}: 4T executor differs from 1T",
            t.input, t.reduce
        );

        for (c, (&peak_lim, &mse_lim)) in t.peak.iter().zip(t.mse).enumerate() {
            let ref_path = data.join(format!("baseline/conformance/{}_{c}.pgx", t.reference));
            let pgx = read_pgx(&ref_path).unwrap_or_else(|e| panic!("{}: {e}", ref_path.display()));
            let info = infos1[c];
            assert_eq!(
                (i32::try_from(info.width).unwrap(), i32::try_from(info.height).unwrap()),
                (pgx.width, pgx.height),
                "{} c{c}: decoded geometry mismatch",
                t.input
            );
            let plane = &planes1[c];
            let mut peak = 0i64;
            let mut se = 0.0f64;
            for (&s, &r) in plane.iter().zip(&pgx.samples) {
                let d = (i64::from(s) - i64::from(r)).abs();
                peak = peak.max(d);
                #[allow(clippy::cast_precision_loss)]
                let df = d as f64;
                se += df * df;
            }
            #[allow(clippy::cast_precision_loss)]
            let mse = se / (plane.len() as f64);
            assert!(
                peak <= peak_lim && mse <= mse_lim + 1e-9,
                "{} c{c}: peak {peak} (limit {peak_lim}), mse {mse:.4} (limit {mse_lim})",
                t.input
            );
        }
    }
}

#[test]
fn t803_class0_profile0_and_profile1_conformance() {
    let Some(data) = required_testdata_or_skip("t803_class0_profile0_and_profile1_conformance") else {
        return;
    };
    let first_ref = data.join("baseline/conformance/c0p0_01.pgx");
    assert!(
        first_ref.is_file(),
        "Class 0 baseline '{}' missing (run tools/fetch_testdata.py)",
        first_ref.display()
    );

    for t in CLASS0_CASES {
        let in_path = data.join("input/conformance").join(t.input);
        let bytes = std::fs::read(&in_path).unwrap_or_else(|e| panic!("{}: {e}", in_path.display()));
        // Class 0 decodes component 0 alone (disabling inverse MCT per Table A.1's 1-component cap).
        let (infos, planes) = decode_stream(&bytes, Format::J2k, t.reduce, Some(&[0]), Jp2Channels::Ignore, None);
        assert_eq!(planes.len(), 1, "{}: expected 1 decoded component", t.label);
        let info = infos[0];

        let ref_path = data.join(format!("baseline/conformance/{}.pgx", t.reference));
        let pgx = read_pgx(&ref_path).unwrap_or_else(|e| panic!("{}: {e}", ref_path.display()));
        let ref_w = usize::try_from(pgx.width).unwrap();
        let ref_h = usize::try_from(pgx.height).unwrap();
        let comp_w = info.width as usize;
        let comp_h = info.height as usize;
        assert!(
            comp_w >= ref_w && comp_h >= ref_h,
            "{}: decoded {comp_w}x{comp_h} smaller than reference {ref_w}x{ref_h}",
            t.label
        );

        let prec = i32::try_from(info.precision).unwrap();
        let shift = if prec > pgx.depth { prec - pgx.depth } else { 0 };
        let low = if pgx.is_signed { -(1i32 << (pgx.depth - 1)) } else { 0 };
        let high = if pgx.is_signed {
            (1i32 << (pgx.depth - 1)) - 1
        } else {
            (1i32 << pgx.depth) - 1
        };

        let plane = &planes[0];
        let mut peak = 0i64;
        let mut se = 0.0f64;
        for y in 0..ref_h {
            for x in 0..ref_w {
                let mut s = plane[y * comp_w + x];
                if shift > 0 {
                    s = (s >> shift).clamp(low, high);
                }
                let r = pgx.samples[y * ref_w + x];
                let d = (i64::from(s) - i64::from(r)).abs();
                peak = peak.max(d);
                #[allow(clippy::cast_precision_loss)]
                let df = d as f64;
                se += df * df;
            }
        }
        #[allow(clippy::cast_precision_loss)]
        let mse = se / ((ref_w * ref_h) as f64);
        assert!(
            peak <= t.peak && mse <= t.mse + 1e-9,
            "{} ({} r{}): peak {peak} (limit {}), mse {mse:.4} (limit {})",
            t.label,
            t.input,
            t.reduce,
            t.peak,
            t.mse
        );
    }
}

#[test]
fn t803_class1hf_conformance_when_present() {
    let Some(data) = required_testdata_or_skip("t803_class1hf_conformance_when_present") else {
        return;
    };
    let in_path = data.join("input/conformance/hifi_p1_02.j2k");
    if !in_path.is_file() {
        eprintln!(
            "skipping optional Class 1HF check: '{}' is not present in NJ2K_TESTDATA",
            in_path.display()
        );
        return;
    }
    let bytes = std::fs::read(&in_path).unwrap();
    let host4 = TestHost::new(4);
    let (infos1, planes1) = decode_stream(&bytes, Format::J2k, 0, None, Jp2Channels::Ignore, None);
    let (_infos4, planes4) = decode_stream(&bytes, Format::J2k, 0, None, Jp2Channels::Ignore, Some(&host4));
    assert_eq!(planes1, planes4, "hifi_p1_02.j2k: 4T executor differs from 1T");

    let peak_lim = [43i64, 33, 38];
    let mse_lim = [80.0f64, 62.0, 72.0];
    for c in 0..3 {
        let dash = data.join(format!("baseline/conformance/hifi_02-{c}.pgx"));
        let under = data.join(format!("baseline/conformance/hifi_02_{c}.pgx"));
        let ref_path = if dash.is_file() { dash } else { under };
        let pgx = read_pgx(&ref_path).unwrap_or_else(|e| panic!("{}: {e}", ref_path.display()));
        let info = infos1[c];
        let plane = &planes1[c];
        assert_eq!(
            (i32::try_from(info.width).unwrap(), i32::try_from(info.height).unwrap()),
            (pgx.width, pgx.height)
        );
        let mut peak = 0i64;
        let mut se = 0.0f64;
        for (&s, &r) in plane.iter().zip(&pgx.samples) {
            let d = (i64::from(s) - i64::from(r)).abs();
            peak = peak.max(d);
            #[allow(clippy::cast_precision_loss)]
            let df = d as f64;
            se += df * df;
        }
        #[allow(clippy::cast_precision_loss)]
        let mse = se / (plane.len() as f64);
        assert!(
            peak <= peak_lim[c] && mse <= mse_lim[c] + 1e-9,
            "hifi_p1_02.j2k c{c}: peak {peak} (limit {}), mse {mse:.4} (limit {})",
            peak_lim[c],
            mse_lim[c]
        );
    }
}

#[test]
fn t803_annex_g_jp2_reader_conformance() {
    struct Jp2Case {
        id: u8,
        w: u32,
        h: u32,
        comps: usize,
        prec: u32,
        in_scope_pixels: bool,
    }

    let Some(data) = required_testdata_or_skip("t803_annex_g_jp2_reader_conformance") else {
        return;
    };
    let first_tif = data.join("baseline/conformance/jp2_1.tif");
    assert!(
        first_tif.is_file(),
        "Annex G baseline '{}' missing (run tools/fetch_testdata.py)",
        first_tif.display()
    );

    let cases = [
        Jp2Case {
            id: 1,
            w: 768,
            h: 512,
            comps: 3,
            prec: 8,
            in_scope_pixels: true,
        }, // enumcs=16 sRGB
        Jp2Case {
            id: 2,
            w: 480,
            h: 640,
            comps: 3,
            prec: 8,
            in_scope_pixels: false,
        }, // enumcs=18 sYCC + cdef
        Jp2Case {
            id: 3,
            w: 480,
            h: 640,
            comps: 3,
            prec: 8,
            in_scope_pixels: false,
        }, // enumcs=18 sYCC
        Jp2Case {
            id: 4,
            w: 768,
            h: 512,
            comps: 1,
            prec: 8,
            in_scope_pixels: true,
        }, // enumcs=17 grey 8-bit
        Jp2Case {
            id: 5,
            w: 768,
            h: 512,
            comps: 3,
            prec: 8,
            in_scope_pixels: false,
        }, // meth=2 Restricted ICC
        Jp2Case {
            id: 6,
            w: 768,
            h: 512,
            comps: 1,
            prec: 12,
            in_scope_pixels: true,
        }, // enumcs=17 grey 12-bit
        Jp2Case {
            id: 7,
            w: 480,
            h: 640,
            comps: 3,
            prec: 16,
            in_scope_pixels: false,
        }, // meth=2 Restricted ICC 16-bit
        Jp2Case {
            id: 8,
            w: 700,
            h: 400,
            comps: 1,
            prec: 8,
            in_scope_pixels: false,
        }, // meth=2 Restricted ICC mono
        Jp2Case {
            id: 9,
            w: 768,
            h: 512,
            comps: 3,
            prec: 8,
            in_scope_pixels: true,
        }, // 256-entry pclr+cmap sRGB
    ];
    let host4 = TestHost::new(4);

    for t in cases {
        let name = format!("file{}.jp2", t.id);
        let in_path = data.join("input/conformance").join(&name);
        let bytes = std::fs::read(&in_path).unwrap_or_else(|e| panic!("{}: {e}", in_path.display()));
        let (infos1, planes1) = decode_stream(&bytes, Format::Jp2, 0, None, Jp2Channels::Apply, None);
        let (_infos4, planes4) = decode_stream(&bytes, Format::Jp2, 0, None, Jp2Channels::Apply, Some(&host4));

        assert_eq!(planes1.len(), t.comps, "{name}: component count");
        let c0 = infos1[0];
        assert_eq!(
            (c0.width, c0.height, c0.precision),
            (t.w, t.h, t.prec),
            "{name}: geometry/precision"
        );
        assert_eq!(planes1, planes4, "{name}: 4T executor differs from 1T");

        if t.id == 2 {
            // file2.jp2 carries cdef [(0->3),(1->2),(2->1)], reversing codestream plane order (2, 1, 0).
            let (_raw_infos, raw_planes) = decode_stream(&bytes, Format::Jp2, 0, None, Jp2Channels::Ignore, None);
            assert_eq!(raw_planes.len(), 3);
            assert_eq!(planes1[0], raw_planes[2], "file2.jp2 cdef ch0");
            assert_eq!(planes1[1], raw_planes[1], "file2.jp2 cdef ch1");
            assert_eq!(planes1[2], raw_planes[0], "file2.jp2 cdef ch2");
        }

        if t.in_scope_pixels {
            let tif_path = data.join(format!("baseline/conformance/jp2_{}.tif", t.id));
            let tif = read_tiff_rgb8(&tif_path).unwrap_or_else(|e| panic!("{}: {e}", tif_path.display()));
            assert_eq!((tif.width, tif.height), (t.w, t.h), "{name}: TIFF dimension mismatch");

            let shift = if t.prec > 8 {
                i32::try_from(t.prec - 8).unwrap()
            } else {
                0
            };
            for ch in 0..3usize {
                let plane = &planes1[if t.comps == 1 { 0 } else { ch }];
                let mut peak = 0i64;
                let mut se = 0.0f64;
                for (i, &sample) in plane.iter().enumerate() {
                    let s = if shift > 0 {
                        ((sample + (1i32 << (shift - 1))) >> shift).clamp(0, 255)
                    } else {
                        sample
                    };
                    let r = i64::from(tif.rgb[i * 3 + ch]);
                    let d = (i64::from(s) - r).abs();
                    peak = peak.max(d);
                    #[allow(clippy::cast_precision_loss)]
                    let df = d as f64;
                    se += df * df;
                }
                #[allow(clippy::cast_precision_loss)]
                let mse = se / (plane.len() as f64);
                // ITU-T Rec. T.803 Annex G Table G.1: peak <= 4, MSE <= 1.0.
                assert!(
                    peak <= 4 && mse <= 1.0 + 1e-9,
                    "{name} ch{ch}: peak {peak} (limit 4), mse {mse:.4} (limit 1.0)"
                );
            }
        }
    }
}

#[cfg(feature = "encode")]
#[test]
fn t803_annex_d_encoder_conformance_matrix() {
    use neo_j2k::{EncodeParams, Encoder, ImageSamples, ImageView};
    use neo_j2k_testkit::scan::parse_main_header;

    let shapes: &[(u32, u32)] = &[
        (1, 1),
        (3, 5),
        (17, 37),
        (61, 99),
        (64, 64),
        (128, 1),
        (129, 129),
        (257, 193),
        (512, 512),
    ];
    let modes: &[(bool, &[f32], u16, f64)] = &[
        (true, &[], 1, 0.0),
        (false, &[0.0], 1, 15.0),
        (false, &[16.0, 4.0, 0.0], 3, 15.0),
    ];
    let host4 = TestHost::new(4);
    let mut state = 0x0001_5444_2026_u64;
    let mut enc1 = Encoder::new();
    let mut enc4 = Encoder::new();

    for &(w, h) in shapes {
        let w_usize = w as usize;
        let h_usize = h as usize;
        for comps in 1u16..=4 {
            let comps_usize = usize::from(comps);
            let mut raw = Vec::with_capacity(w_usize * h_usize * comps_usize);
            for y in 0..h_usize {
                for x in 0..w_usize {
                    for c in 0..comps_usize {
                        state = state.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
                        let noise = i32::try_from((state >> 33) % 19).unwrap() - 9;
                        let grad = i32::try_from((x * 13 + y * 7 + c * 53) & 0xFF).unwrap();
                        raw.push(u8::try_from((grad + noise).clamp(0, 255)).unwrap());
                    }
                }
            }
            let view = ImageView {
                width: w,
                height: h,
                flip_vertical: false,
                samples: ImageSamples::Interleaved {
                    samples: &raw,
                    components: comps,
                    row_stride: w_usize * comps_usize,
                },
            };

            for &(reversible, ratios, expected_layers, max_mse) in modes {
                let mut p1 = EncodeParams::default();
                p1.reversible = reversible;
                p1.mct = comps >= 3;
                p1.layer_ratios = ratios.to_vec();

                let cs1 = enc1
                    .encode(&view, &p1)
                    .unwrap_or_else(|e| panic!("encode {w}x{h} c{comps} rev={reversible}: {e}"))
                    .to_vec();

                let mut p4 = p1.clone();
                p4.executor = Some(&host4);
                let cs4 = enc4
                    .encode(&view, &p4)
                    .unwrap_or_else(|e| panic!("encode 4T {w}x{h} c{comps} rev={reversible}: {e}"))
                    .to_vec();
                assert_eq!(
                    cs1, cs4,
                    "{w}x{h} c{comps} rev={reversible}: 4T codestream differs from 1T"
                );

                // Validate ISO/IEC 15444-1 Annex A codestream structure (SOC .. SIZ/COD/QCD .. SOT/SOD .. EOC).
                let mh = parse_main_header(&cs1)
                    .unwrap_or_else(|e| panic!("{w}x{h} c{comps} rev={reversible}: invalid main header: {e}"));
                assert!(cs1.ends_with(&[0xFF, 0xD9]), "{w}x{h} c{comps}: missing EOC marker");
                assert_eq!((mh.width(), mh.height()), (u64::from(w), u64::from(h)));
                assert_eq!(mh.csiz, comps);
                assert_eq!(mh.layers, expected_layers);
                assert_eq!(mh.progression, 1, "expected RLCP progression order");

                // Strict Part 1 decode round-trip check.
                let mut dec = Decoder::new(DecoderConfig::default());
                let decoded = dec
                    .decode(
                        &cs1,
                        DecodeParams {
                            strict: true,
                            ..DecodeParams::default()
                        },
                    )
                    .unwrap_or_else(|e| panic!("strict decode {w}x{h} c{comps} rev={reversible}: {e}"));
                assert_eq!(decoded.components.len(), comps_usize);

                for c in 0..comps_usize {
                    let plane = decoded.components[c].samples();
                    let mut peak = 0i64;
                    let mut se = 0.0f64;
                    for (i, &got) in plane.iter().enumerate() {
                        let exp = i64::from(raw[i * comps_usize + c]);
                        let d = (i64::from(got) - exp).abs();
                        peak = peak.max(d);
                        #[allow(clippy::cast_precision_loss)]
                        let df = d as f64;
                        se += df * df;
                    }
                    #[allow(clippy::cast_precision_loss)]
                    let mse = se / (plane.len() as f64);
                    if reversible {
                        assert_eq!(peak, 0, "{w}x{h} c{comps} 5/3 comp {c}: non-zero peak error {peak}");
                    } else {
                        assert!(
                            mse <= max_mse,
                            "{w}x{h} c{comps} 9/7 L{expected_layers} comp {c}: mse {mse:.4} > {max_mse}"
                        );
                    }
                }
            }
        }
    }
}
