// SPDX-License-Identifier: BSD-2-Clause
// Copyright (c) 2026, Anne Skydancer (neo-j2k)
//
// Tier-1 decoding, transcribed from neo-j2k's C++ port of OpenJPEG 2.5.4.
// The arithmetic coder, context tables, and coding passes carry OpenJPEG's notice.
/*
 * The copyright in this software is being made available under the 2-clauses
 * BSD License, included below. This software may be subject to other third
 * party and contributor rights, including patent rights, and no such rights
 * are granted under this license.
 *
 * Copyright (c) 2002-2014, Universite catholique de Louvain (UCL), Belgium
 * Copyright (c) 2002-2014, Professor Benoit Macq
 * Copyright (c) 2001-2003, David Janssens
 * Copyright (c) 2002-2003, Yannick Verschueren
 * Copyright (c) 2003-2007, Francois-Olivier Devaux
 * Copyright (c) 2003-2014, Antonin Descampe
 * Copyright (c) 2005, Herve Drolon, FreeImage Team
 * Copyright (c) 2007, Callum Lerwick <seg@haxxed.com>
 * Copyright (c) 2008, Jerome Fimes, Communications & Systemes <jerome.fimes@c-s.fr>
 * Copyright (c) 2012, Carl Hetherington
 * Copyright (c) 2017, IntoPIX SA <support@intopix.com>
 * All rights reserved.
 *
 * Redistribution and use in source and binary forms, with or without
 * modification, are permitted provided that the following conditions
 * are met:
 * 1. Redistributions of source code must retain the above copyright
 *    notice, this list of conditions and the following disclaimer.
 * 2. Redistributions in binary form must reproduce the above copyright
 *    notice, this list of conditions and the following disclaimer in the
 *    documentation and/or other materials provided with the distribution.
 *
 * THIS SOFTWARE IS PROVIDED BY THE COPYRIGHT HOLDERS AND CONTRIBUTORS `AS IS'
 * AND ANY EXPRESS OR IMPLIED WARRANTIES, INCLUDING, BUT NOT LIMITED TO, THE
 * IMPLIED WARRANTIES OF MERCHANTABILITY AND FITNESS FOR A PARTICULAR PURPOSE
 * ARE DISCLAIMED.  IN NO EVENT SHALL THE COPYRIGHT OWNER OR CONTRIBUTORS BE
 * LIABLE FOR ANY DIRECT, INDIRECT, INCIDENTAL, SPECIAL, EXEMPLARY, OR
 * CONSEQUENTIAL DAMAGES (INCLUDING, BUT NOT LIMITED TO, PROCUREMENT OF
 * SUBSTITUTE GOODS OR SERVICES; LOSS OF USE, DATA, OR PROFITS; OR BUSINESS
 * INTERRUPTION) HOWEVER CAUSED AND ON ANY THEORY OF LIABILITY, WHETHER IN
 * CONTRACT, STRICT LIABILITY, OR TORT (INCLUDING NEGLIGENCE OR OTHERWISE)
 * ARISING IN ANY WAY OUT OF THE USE OF THIS SOFTWARE, EVEN IF ADVISED OF THE
 * POSSIBILITY OF SUCH DAMAGE.
 */

#[cfg(all(test, not(miri)))]
mod differential;
mod mq;
mod passes;
pub(crate) mod tables;

use crate::error::Diagnostics;
#[cfg(all(feature = "simd", target_arch = "x86_64", target_feature = "avx2"))]
use crate::simd::t1 as vector;
use crate::tile::Segment;
use crate::{Error, ErrorKind};

use mq::Decoder;
use passes::Passes;

const LAZY: u32 = 0x01;
const RESET: u32 = 0x02;
const VERTICAL_CAUSAL: u32 = 0x08;
const SEGMENT_SYMBOL: u32 = 0x20;

/// The tallest block of the short path: one stripe of four rows.
const SHORT_HEIGHT: usize = 4;

const MAX_SAMPLES: usize = 4096;
const MAX_FLAGS: usize = 3078;

#[derive(Clone, Copy, Debug)]
pub(crate) struct Block<'a> {
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) numbps: u32,
    pub(crate) orient: u32,
    pub(crate) roishift: u32,
    pub(crate) cblksty: u32,
    pub(crate) segments: &'a [Segment],
}

#[derive(Debug)]
pub(crate) struct Destination<'a> {
    pub(crate) samples: &'a mut [i32],
    pub(crate) offset: usize,
    pub(crate) stride: usize,
    pub(crate) reversible: bool,
    pub(crate) stepsize: f32,
}

/// Per-decoder Tier-1 coefficients, stripe flags, and gathered codeword bytes.
/// Inline capacities cover code-blocks up to 4x4 (all subbands of 2x2..8x8 images)
/// without heap allocation, spilling to the heap for larger blocks.
#[derive(Debug, Default)]
pub(crate) struct Scratch {
    data: crate::tile::PoolVec<i32, 16>,
    flags: crate::tile::PoolVec<u32, 20>,
    coded: crate::tile::PoolVec<u8, 64>,
    hint_samples: u16,
    hint_flags: u16,
}

fn no_memory() -> Error {
    Error::static_message(ErrorKind::NoMemory, "Not enough memory to decode a code-block\n")
}

/// Grow a scratch buffer to at least `count` elements (up to `hint` when spilling), keeping capacity across blocks/decodes.
fn reserve_fixed<T: Copy + Default, const N: usize>(
    buffer: &mut crate::tile::PoolVec<T, N>,
    count: usize,
    hint: usize,
) -> Result<(), Error> {
    if buffer.len() < count {
        let target = count.max(hint);
        buffer
            .try_reserve_exact(target - buffer.len())
            .map_err(|_| no_memory())?;
        buffer.resize(target, T::default());
    }
    Ok(())
}

fn invalid_dimensions() -> Error {
    Error::static_message(ErrorKind::Data, "Invalid Tier-1 code-block dimensions\n")
}

fn invalid_output() -> Error {
    Error::static_message(ErrorKind::Output, "A code-block does not fit its tile component\n")
}

fn bits_as_i32(value: u32) -> i32 {
    i32::from_ne_bytes(value.to_ne_bytes())
}

impl Scratch {
    #[inline]
    pub(crate) fn set_tile_hint(&mut self, max_samples: usize, max_flags: usize) {
        #[allow(
            clippy::cast_possible_truncation,
            reason = "clamped to MAX_SAMPLES (4096) and MAX_FLAGS (3078), which fit in u16"
        )]
        {
            self.hint_samples = max_samples.min(MAX_SAMPLES) as u16;
            self.hint_flags = max_flags.min(MAX_FLAGS) as u16;
        }
    }

    pub(crate) fn retained_bytes(&self) -> u64 {
        self.data.capacity_bytes() + self.flags.capacity_bytes() + self.coded.capacity_bytes()
    }

    /// Decode the code-block's complete packet contributions and write its tile coefficients.
    #[cfg(any(test, feature = "bench-internals"))]
    pub(crate) fn decode<'a>(
        &mut self,
        block: Block<'_>,
        chunks: impl IntoIterator<Item = &'a [u8]>,
        destination: Destination<'_>,
        diagnostics: &mut Diagnostics,
    ) -> Result<(), Error> {
        self.decode_policy::<false>(block, chunks, destination, diagnostics)
    }

    // KNOWN_ZERO is only valid for a destination cleared before the current block walk.
    // Direct caller planes keep the default policy and receive explicit empty-block stores.
    pub(crate) fn decode_policy<'a, const KNOWN_ZERO: bool>(
        &mut self,
        block: Block<'_>,
        chunks: impl IntoIterator<Item = &'a [u8]>,
        destination: Destination<'_>,
        diagnostics: &mut Diagnostics,
    ) -> Result<(), Error> {
        let Block {
            width,
            height,
            numbps,
            orient,
            roishift,
            cblksty,
            ..
        } = block;
        let bitplane = bits_as_i32(numbps.wrapping_add(roishift));
        if bitplane >= 31 {
            diagnostics.warn_fmt(format_args!(
                "opj_t1_decode_cblk(): unsupported bpno_plus_one = {bitplane} >= 31\n"
            ));
            return Err(Error::static_message(ErrorKind::Data, "Tier-1 rejected a code-block\n"));
        }
        if width > 1024 || height > 1024 || orient > 3 {
            return Err(invalid_dimensions());
        }
        let (width, height) = (width as usize, height as usize);
        let samples = width * height;
        let flag_count = (width + 2) * (height.div_ceil(4) + 2);
        if samples > MAX_SAMPLES || flag_count > MAX_FLAGS {
            return Err(invalid_dimensions());
        }
        if width == 0 || height == 0 {
            return Ok(());
        }
        let Destination {
            samples: output,
            offset,
            stride,
            reversible,
            stepsize,
        } = destination;
        let last_end = (height - 1)
            .checked_mul(stride)
            .and_then(|distance| distance.checked_add(offset))
            .and_then(|last_start| last_start.checked_add(width))
            .ok_or_else(invalid_output)?;
        if stride < width || last_end > output.len() {
            return Err(invalid_output());
        }

        let mut chunks = chunks.into_iter();
        let Some(first) = chunks.next() else {
            // All validation above still applies when the destination was cleared by reconstruction.
            if KNOWN_ZERO {
                return Ok(());
            }
            for row in 0..height {
                let start = offset + row * stride;
                output[start..start + width].fill(0);
            }
            return Ok(());
        };
        let bytes = if let Some(second) = chunks.next() {
            self.coded.clear();
            for chunk in [first, second].into_iter().chain(chunks) {
                self.coded.try_reserve(chunk.len()).map_err(|_| no_memory())?;
                self.coded.extend_from_slice(chunk);
            }
            self.coded.as_slice()
        } else {
            first
        };
        reserve_fixed(&mut self.data, samples, usize::from(self.hint_samples))?;
        reserve_fixed(&mut self.flags, flag_count, usize::from(self.hint_flags))?;
        let mut passes = Passes {
            data: &mut self.data[..samples],
            flags: &mut self.flags[..flag_count],
            width,
            height,
            orient: orient as usize,
            vertical_causal: cblksty & VERTICAL_CAUSAL != 0,
        };
        // A block of one stripe takes the short path: its flag rows above and below do not exist.
        if height <= SHORT_HEIGHT {
            decode_passes::<true>(&mut passes, block, bitplane, bytes);
        } else {
            decode_passes::<false>(&mut passes, block, bitplane, bytes);
        }
        store_coefficients::<true>(
            &mut self.data[..samples],
            &mut output[offset..last_end],
            width,
            stride,
            roishift,
            reversible,
            stepsize,
        );
        Ok(())
    }
}

fn decode_passes<const SHORT: bool>(passes: &mut Passes<'_>, block: Block<'_>, mut bitplane: i32, mut bytes: &[u8]) {
    let Block {
        numbps,
        cblksty,
        segments,
        ..
    } = block;
    passes.initialize::<SHORT>();

    let mut decoder = Decoder::new();
    let mut pass = 2;
    let lazy = cblksty & LAZY != 0;
    let reset = cblksty & RESET != 0;
    let segment_symbol = cblksty & SEGMENT_SYMBOL != 0;
    let bypass_bitplane = bits_as_i32(numbps).wrapping_sub(4);
    // Tier 2 supplies segment boundaries for termination modes. OpenJPEG's decode path
    // performs no additional predictable-termination check.
    for segment in segments {
        // The one length check of a block, as in the C++: a segment longer than the bytes that are
        // left is cut to them (Tier 2 gives segments that fit).
        let (segment_data, remainder) = bytes.split_at(bytes.len().min(segment.len as usize));
        bytes = remainder;
        let raw = lazy && pass < 2 && bitplane <= bypass_bitplane;
        decoder.start_segment(segment_data, raw);
        for _ in 0..segment.real_num_passes {
            if bitplane < 1 {
                break;
            }
            // A raw segment holds significance and refinement passes only (Tier 2 gives it at most
            // two): a cleanup pass would run the arithmetic decoder on registers nobody set up. The
            // passes of such a segment end here, as in the C++ (v0.1.3).
            if raw && pass == 2 {
                break;
            }
            let plane = u32::try_from(bitplane).expect("positive bit-plane index");
            match pass {
                0 if raw => passes.significance::<true, SHORT>(&mut decoder, plane),
                0 => passes.significance::<false, SHORT>(&mut decoder, plane),
                1 if raw => passes.refinement::<true, SHORT>(&mut decoder, plane),
                1 => passes.refinement::<false, SHORT>(&mut decoder, plane),
                2 => passes.cleanup::<SHORT>(&mut decoder, plane, segment_symbol),
                _ => unreachable!("a code-block cycles through three coding passes"),
            }
            if reset && !raw {
                decoder.reset_contexts();
            }
            pass += 1;
            if pass == 3 {
                pass = 0;
                bitplane -= 1;
            }
        }
    }
}

/// Store a nonempty block in its validated destination, preserving row padding.
fn store_coefficients<const VECTOR: bool>(
    coefficients: &mut [i32],
    output: &mut [i32],
    width: usize,
    stride: usize,
    roishift: u32,
    reversible: bool,
    stepsize: f32,
) {
    // Undo ROI on the decoder's scratch as in C++. INT_MIN wraps on abs and is below the threshold.
    match roishift {
        0 => {}
        31.. => coefficients.fill(0),
        shift => {
            let threshold = 1 << shift;
            for value in &mut *coefficients {
                let magnitude = value.wrapping_abs();
                if magnitude >= threshold {
                    let magnitude = magnitude >> shift;
                    *value = if *value < 0 { -magnitude } else { magnitude };
                }
            }
        }
    }

    let half_step = 0.5 * stepsize;
    #[cfg(all(feature = "simd", target_arch = "x86_64", target_feature = "avx2"))]
    if VECTOR && vector::store(coefficients, output, width, stride, reversible, half_step) {
        return;
    }

    if reversible {
        store_scalar(coefficients, output, width, stride, |value| value / 2);
    } else {
        store_scalar(coefficients, output, width, stride, |value| {
            ((value as f32) * half_step).to_bits().cast_signed()
        });
    }
}

fn store_scalar(input: &[i32], output: &mut [i32], width: usize, stride: usize, convert: impl Fn(i32) -> i32) {
    for (row, input) in input.chunks_exact(width).enumerate() {
        let start = row * stride;
        for (target, &value) in output[start..start + width].iter_mut().zip(input) {
            *target = convert(value);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn random_byte(state: &mut u32) -> u8 {
        *state ^= *state << 13;
        *state ^= *state >> 17;
        *state ^= *state << 5;
        state.to_le_bytes()[0]
    }

    #[test]
    fn roi_store_matches_threshold_and_wrapping_magnitude_rules() {
        let mut input = [i32::MIN, -17, -16, -15, 0, 15, 16, 17];
        let mut output = [0; 8];
        store_coefficients::<true>(&mut input, &mut output, 8, 8, 4, true, 0.0);
        assert_eq!(output, [i32::MIN / 2, 0, 0, -7, 0, 7, 0, 0]);
        store_coefficients::<true>(&mut input, &mut output, 8, 8, 31, true, 0.0);
        assert_eq!(output, [0; 8]);
    }

    #[cfg(all(feature = "simd", target_arch = "x86_64", target_feature = "avx2"))]
    #[test]
    fn avx2_stores_match_scalar_with_tails_and_padding() {
        const PADDING: i32 = 0x1234_5678;
        let extremes = [
            i32::MIN,
            i32::MIN + 1,
            -(1 << 24) - 1,
            -257,
            -7,
            -1,
            0,
            1,
            7,
            257,
            (1 << 24) + 1,
            i32::MAX,
        ];
        // The interpreter focuses on the vector entry and long-row crossover;
        // native tests retain the large rows and the other tail boundaries.
        let widths: &[usize] = if cfg!(miri) {
            &[8, 31, 32, 33]
        } else {
            &[1, 7, 8, 9, 15, 16, 17, 31, 32, 33, 64, 1_024]
        };
        for &width in widths {
            let strides = [width + 5, 256, 257, 1_024];
            for &stride in &strides[..if width == 32 { 4 } else { 1 }] {
                let input: Vec<i32> = extremes.into_iter().cycle().take(3 * width).collect();
                for reversible in [true, false] {
                    for roishift in [0, 1, 8, 30, 31, u32::MAX] {
                        for stepsize in [-0.0, f32::MIN_POSITIVE, 1.3, f32::MAX] {
                            let end = 1 + 2 * stride + width;
                            let mut scalar = vec![PADDING; end + 1];
                            let mut vector = scalar.clone();
                            store_coefficients::<false>(
                                &mut input.clone(),
                                &mut scalar[1..end],
                                width,
                                stride,
                                roishift,
                                reversible,
                                stepsize,
                            );
                            store_coefficients::<true>(
                                &mut input.clone(),
                                &mut vector[1..end],
                                width,
                                stride,
                                roishift,
                                reversible,
                                stepsize,
                            );
                            assert_eq!(
                                vector, scalar,
                                "width {width}, stride {stride}, reversible {reversible}, ROI {roishift}, step {stepsize}"
                            );
                            assert_eq!(vector[0], PADDING);
                            assert_eq!(vector[end], PADDING);
                            for row in 0..2 {
                                let padding = 1 + row * stride + width;
                                assert_eq!(vector[padding..padding + 5], [PADDING; 5]);
                            }
                        }
                    }
                }
            }
        }
    }

    // Hashes recorded from the C++ Tier-1 entry point using the same three segments and output.
    // The selected cases combine MQ and bypass, RESET, VSC, SEGSYM, ROI and both wavelet stores.
    #[test]
    fn fragmented_codewords_match_the_cpp_coefficient_hashes() {
        let mut scratch = Scratch::default();
        let mut diagnostics = Diagnostics::default();
        for (case, width, height, expected) in [
            (27u32, 64, 64, 8_259_553_377_929_840_235u64),
            (59, 64, 64, 9_526_155_953_375_417_358),
            (125, 1_024, 4, 17_778_397_483_968_790_667),
        ] {
            let bytes_count = 44 + case % 37;
            let mut seed = 0x51dc_a971 ^ case;
            let bytes: Vec<u8> = (0..bytes_count).map(|_| random_byte(&mut seed)).collect();
            let (first, second) = bytes.split_at((bytes_count / 4) as usize);
            let roishift = case % 5;
            let segment = |len, real_num_passes| Segment {
                len,
                real_num_passes,
                ..Segment::default()
            };
            let segments = [
                segment(bytes_count / 3, 10 + 3 * roishift),
                segment(bytes_count / 3, 2),
                segment(bytes_count - 2 * (bytes_count / 3), 8),
            ];
            let block = Block {
                width,
                height,
                numbps: 8 + case % 7,
                orient: case % 4,
                roishift,
                cblksty: case % 64,
                segments: &segments,
            };
            let stride = width as usize + 3;
            let mut output = vec![-1234; stride * height as usize + 2];
            let destination = Destination {
                samples: &mut output,
                offset: 2,
                stride,
                reversible: !case.is_multiple_of(3),
                stepsize: 16.3 / ((case + 1) as f32),
            };
            scratch
                .decode(block, [first, second], destination, &mut diagnostics)
                .unwrap();
            let hash = output.into_iter().fold(1_469_598_103_934_665_603u64, |hash, sample| {
                (hash ^ u64::from(u32::from_ne_bytes(sample.to_ne_bytes()))).wrapping_mul(1_099_511_628_211)
            });
            assert_eq!(hash, expected, "code-block case {case}");
        }
    }

    /// Decodes a lazy (BYPASS) block of `numbps` 12 whose segments are the given byte lengths and
    /// pass counts over `bytes`.
    fn decode_lazy(segments: &[(u32, u32)], bytes: &[u8]) -> Result<Vec<i32>, Error> {
        let segments: Vec<Segment> = segments
            .iter()
            .map(|&(len, real_num_passes)| Segment {
                len,
                real_num_passes,
                ..Segment::default()
            })
            .collect();
        let block = Block {
            width: 16,
            height: 16,
            numbps: 12,
            orient: 0,
            roishift: 0,
            cblksty: LAZY,
            segments: &segments,
        };
        let mut output = vec![0; 16 * 16];
        let destination = Destination {
            samples: &mut output,
            offset: 0,
            stride: 16,
            reversible: true,
            stepsize: 1.0,
        };
        Scratch::default().decode(block, [bytes], destination, &mut Diagnostics::default())?;
        Ok(output)
    }

    fn lazy_bytes() -> Vec<u8> {
        let mut seed = 0x2545_f491;
        (0..90).map(|_| random_byte(&mut seed)).collect()
    }

    /// FNV-1a over the little-endian bytes of every sample: the hash the C++ `t1_decode_cblk` driver
    /// printed for the same block (v0.1.3 checkout). The C++ keeps its coefficients doubled and the driver hashed
    /// `t.data[k] / 2`; `Scratch::decode` writes that halved value for a reversible block, so the output is hashed as is.
    fn lazy_hash(segments: &[(u32, u32)]) -> u64 {
        decode_lazy(segments, &lazy_bytes())
            .unwrap()
            .into_iter()
            .fold(1_469_598_103_934_665_603u64, |hash, sample| {
                sample.to_le_bytes().into_iter().fold(hash, |hash, byte| {
                    (hash ^ u64::from(byte)).wrapping_mul(1_099_511_628_211)
                })
            })
    }

    // C++ v0.1.3: the passes of a raw segment end at a cleanup pass, so a third pass asked of one
    // changes nothing (a stream Tier 2 cannot produce). Ten MQ passes (the first cleanup and three
    // bit-planes), then a raw segment. The hashes are the C++'s on the same 90 bytes. The fixture is
    // seed-sensitive: the unguarded decode of the three-pass segment differs from the two-pass one in
    // one sample only.
    #[test]
    fn a_raw_segments_passes_end_at_a_cleanup_pass() {
        const CPP_HASH: u64 = 12_215_794_854_845_358_175;
        assert_eq!(lazy_hash(&[(40, 10), (50, 2)]), CPP_HASH);
        assert_eq!(lazy_hash(&[(40, 10), (50, 3)]), CPP_HASH);
        let bytes = lazy_bytes();
        let two = decode_lazy(&[(40, 10), (50, 2)], &bytes).unwrap();
        assert_eq!(decode_lazy(&[(40, 10), (50, 3)], &bytes).unwrap(), two);
        assert!(two.iter().any(|&v| v != 0));
    }

    // C++ v0.1.3: a segment longer than the bytes that are left is cut to them, not refused. The
    // hashes are the C++'s on the same 90 bytes.
    #[test]
    fn an_over_long_segment_is_cut_to_the_bytes_there() {
        const EXACT: u64 = 4_363_632_497_809_006_697;
        const LATER_EMPTY: u64 = 11_813_596_342_627_290_802;
        assert_eq!(lazy_hash(&[(90, 13)]), EXACT);
        assert_eq!(lazy_hash(&[(1_000, 13)]), EXACT);
        // the cut segment takes all 90 bytes; the next one finds none left
        assert_eq!(lazy_hash(&[(1_000, 10), (5, 2)]), LATER_EMPTY);
        assert_eq!(lazy_hash(&[(90, 10), (0, 2)]), LATER_EMPTY);
    }

    // A zero-length raw segment is not a no-op: the raw reader takes 1-bits from the artificial 0xFF
    // marker, as the C++ does (hash of the C++ on the same bytes).
    #[test]
    fn a_zero_length_raw_segment_reads_the_marker() {
        let bytes = lazy_bytes();
        assert_eq!(lazy_hash(&[(40, 10), (0, 2)]), 1_981_228_125_986_374_911);
        assert_ne!(
            decode_lazy(&[(40, 10), (0, 2)], &bytes).unwrap(),
            decode_lazy(&[(40, 10)], &bytes).unwrap()
        );
    }

    /// The segments of a test block over `len` bytes: one for a plain block, the BYPASS pattern (ten passes, then
    /// alternately two raw and one MQ) for a lazy one, each cut to the bytes that are there.
    fn test_segments(cblksty: u32, numbps: u32, len: u32) -> Vec<Segment> {
        let segment = |len, real_num_passes| Segment {
            len,
            real_num_passes,
            ..Segment::default()
        };
        if cblksty & LAZY == 0 {
            return vec![segment(len, 3 * numbps)];
        }
        let part = len / 5 + 1;
        [10, 2, 1, 2, 1]
            .into_iter()
            .map(|passes| segment(part, passes))
            .collect()
    }

    fn test_bytes(seed: u32, len: u32) -> Vec<u8> {
        let mut state = 0x9e37_79b9 ^ seed.wrapping_mul(0x85eb_ca6b);
        (0..len).map(|_| random_byte(&mut state)).collect()
    }

    /// The coefficients the passes leave in a block, on flag words that start as `garbage` (what an earlier block may
    /// have left), through the short path or the general one.
    fn pass_coefficients<const SHORT: bool>(block: Block<'_>, bytes: &[u8], garbage: u32) -> Vec<i32> {
        let (width, height) = (block.width as usize, block.height as usize);
        let mut data = vec![0x5a5a_5a5a; width * height];
        let mut flags = vec![garbage; (width + 2) * (height.div_ceil(4) + 2)];
        let mut passes = Passes {
            data: &mut data,
            flags: &mut flags,
            width,
            height,
            orient: block.orient as usize,
            vertical_causal: block.cblksty & VERTICAL_CAUSAL != 0,
        };
        let bitplane = bits_as_i32(block.numbps.wrapping_add(block.roishift));
        decode_passes::<SHORT>(&mut passes, block, bitplane, bytes);
        data
    }

    // A block of at most four rows takes the short path, which sets up only its own flag row and leaves the rows
    // around it as they were. Its coefficients must be those of the general path, for any content of those rows, in
    // every style, width and orientation.
    #[test]
    fn short_blocks_decode_as_the_general_path_does() {
        let styles = [
            0,
            VERTICAL_CAUSAL,
            RESET,
            SEGMENT_SYMBOL,
            LAZY,
            LAZY | RESET | VERTICAL_CAUSAL | SEGMENT_SYMBOL,
            RESET | VERTICAL_CAUSAL,
            SEGMENT_SYMBOL | VERTICAL_CAUSAL,
        ];
        let mut blocks = 0;
        let mut nonzero = 0;
        // Miri keeps the narrow/partial/full-stripe cases and a wider block. Leave the maximum-width sweep
        // to native tests: interpreting its repeated coding passes takes more than twenty minutes alone.
        let widths: &[u32] = if cfg!(miri) {
            &[1, 3, 9, 17]
        } else {
            &[1, 2, 3, 4, 5, 8, 9, 17, 64, 1_024]
        };
        let orients = if cfg!(miri) { 1..3 } else { 0..4 };
        for &width in widths {
            for height in 1..=4u32 {
                for (index, &cblksty) in styles.iter().enumerate() {
                    for orient in orients.clone() {
                        let seed = width * 8 + height * 64 + orient + u32::try_from(index).unwrap();
                        let numbps = 1 + seed % 7;
                        let roishift = seed % 3;
                        let len = (width * height).min(400) + seed % 16;
                        let bytes = test_bytes(seed, len);
                        let segments = test_segments(cblksty, numbps, len);
                        let block = Block {
                            width,
                            height,
                            numbps,
                            orient,
                            roishift,
                            cblksty,
                            segments: &segments,
                        };
                        let general = pass_coefficients::<false>(block, &bytes, 0);
                        for garbage in [0, u32::MAX, 0x5555_5555, 0xaaaa_aaaa] {
                            assert_eq!(
                                pass_coefficients::<true>(block, &bytes, garbage),
                                general,
                                "{width} x {height}, style {cblksty:02x}, orientation {orient}, flags {garbage:08x}"
                            );
                        }
                        blocks += 1;
                        nonzero += usize::from(general.iter().any(|&sample| sample != 0));
                    }
                }
            }
        }
        // Shorter random byte strings more often decode to zero; the small Miri subset still needs
        // substantial nonzero coverage, alongside the unchanged majority check for the native sweep.
        assert!(
            nonzero > blocks / if cfg!(miri) { 3 } else { 2 },
            "too few random blocks decode to nonzero samples ({nonzero}/{blocks})"
        );
    }

    // One scratch decodes blocks of every height in turn, short and general ones, as a tile does; each must equal the
    // general path's result on fresh flag words, and the one of a scratch that never decoded another block.
    #[test]
    fn a_retained_scratch_decodes_short_and_general_blocks_alike() {
        let mut scratch = Scratch::default();
        let mut diagnostics = Diagnostics::default();
        let shapes = [
            (64u32, 64u32),
            (3, 2),
            (5, 7),
            (1, 1),
            (8, 4),
            (9, 5),
            (2, 3),
            (16, 12),
            (4, 4),
            (1, 9),
            (7, 1),
            (33, 4),
            (1, 8),
            (6, 3),
            (64, 4),
            (2, 6),
        ];
        let mut run = 0u32;
        for round in 0..if cfg!(miri) { 1u32 } else { 3 } {
            for &(width, height) in &shapes {
                run += 1;
                let cblksty = [0, RESET | SEGMENT_SYMBOL, VERTICAL_CAUSAL, LAZY][((run + round) % 4) as usize];
                let numbps = 2 + run % 6;
                let len = (width * height).min(300) + run % 11;
                let bytes = test_bytes(run, len);
                let segments = test_segments(cblksty, numbps, len);
                let block = Block {
                    width,
                    height,
                    numbps,
                    orient: run % 4,
                    roishift: 0,
                    cblksty,
                    segments: &segments,
                };
                let (reversible, stepsize) = (run.is_multiple_of(2), 1.3);
                let size = (width * height) as usize;
                let decode = |scratch: &mut Scratch, diagnostics: &mut Diagnostics| {
                    let mut output = vec![-77; size];
                    let destination = Destination {
                        samples: &mut output,
                        offset: 0,
                        stride: width as usize,
                        reversible,
                        stepsize,
                    };
                    scratch
                        .decode(block, [bytes.as_slice()], destination, diagnostics)
                        .unwrap();
                    output
                };
                let mut reference = pass_coefficients::<false>(block, &bytes, 0);
                let mut expected = vec![0; size];
                store_coefficients::<true>(
                    &mut reference,
                    &mut expected,
                    width as usize,
                    width as usize,
                    0,
                    reversible,
                    stepsize,
                );
                assert_eq!(
                    decode(&mut scratch, &mut diagnostics),
                    expected,
                    "{width} x {height}, run {run}"
                );
                assert_eq!(decode(&mut Scratch::default(), &mut diagnostics), expected);
            }
        }
    }

    #[test]
    fn missing_blocks_zero_their_rows_and_still_check_bit_planes() {
        fn destination(samples: &mut [i32]) -> Destination<'_> {
            Destination {
                samples,
                offset: 1,
                stride: 3,
                reversible: false,
                stepsize: 2.0,
            }
        }
        let mut scratch = Scratch::default();
        let mut diagnostics = Diagnostics::default();
        let mut samples = [25; 8];
        let block = Block {
            width: 2,
            height: 2,
            numbps: 0,
            orient: 0,
            roishift: 0,
            cblksty: 0,
            segments: &[],
        };
        scratch
            .decode(block, [], destination(&mut samples), &mut diagnostics)
            .unwrap();
        let high_plane = Block { numbps: 31, ..block };
        assert_eq!(
            scratch
                .decode(high_plane, [], destination(&mut samples), &mut diagnostics)
                .unwrap_err()
                .kind(),
            ErrorKind::Data
        );
        assert_eq!(samples, [25, 0, 0, 25, 0, 0, 25, 25]);
        assert_eq!(diagnostics.entries().len(), 1);
    }
}
