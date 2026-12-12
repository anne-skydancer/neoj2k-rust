// SPDX-License-Identifier: BSD-2-Clause
// Copyright (c) 2026, Anne Skydancer (neo-j2k)
//
// The lifting, quantization, and colour transforms derive from OpenJPEG through src/enc_dwt.cpp.
//
// The copyright in this software is being made available under the 2-clauses
// BSD License, included below. This software may be subject to other third
// party and contributor rights, including patent rights, and no such rights
// are granted under this license.
//
// Copyright (c) 2002-2014, Universite catholique de Louvain (UCL), Belgium
// Copyright (c) 2002-2014, Professor Benoit Macq
// Copyright (c) 2001-2003, David Janssens
// Copyright (c) 2002-2003, Yannick Verschueren
// Copyright (c) 2003-2007, Francois-Olivier Devaux
// Copyright (c) 2003-2014, Antonin Descampe
// Copyright (c) 2005, Herve Drolon, FreeImage Team
// Copyright (c) 2007, Jonathan Ballard <dzonatas@dzonux.net>
// Copyright (c) 2007, Callum Lerwick <seg@haxxed.com>
// Copyright (c) 2008, Jerome Fimes, Communications & Systemes <jerome.fimes@c-s.fr>
// Copyright (c) 2012, Carl Hetherington
// Copyright (c) 2017, IntoPIX SA <support@intopix.com>
// All rights reserved.
//
// Redistribution and use in source and binary forms, with or without
// modification, are permitted provided that the following conditions are met:
// 1. Redistributions of source code must retain the above copyright
//    notice, this list of conditions and the following disclaimer.
// 2. Redistributions in binary form must reproduce the above copyright
//    notice, this list of conditions and the following disclaimer in the
//    documentation and/or other materials provided with the distribution.
//
// THIS SOFTWARE IS PROVIDED BY THE COPYRIGHT HOLDERS AND CONTRIBUTORS `AS IS'
// AND ANY EXPRESS OR IMPLIED WARRANTIES, INCLUDING, BUT NOT LIMITED TO, THE
// IMPLIED WARRANTIES OF MERCHANTABILITY AND FITNESS FOR A PARTICULAR PURPOSE
// ARE DISCLAIMED. IN NO EVENT SHALL THE COPYRIGHT OWNER OR CONTRIBUTORS BE
// LIABLE FOR ANY DIRECT, INDIRECT, INCIDENTAL, SPECIAL, EXEMPLARY, OR
// CONSEQUENTIAL DAMAGES (INCLUDING, BUT NOT LIMITED TO, PROCUREMENT OF
// SUBSTITUTE GOODS OR SERVICES; LOSS OF USE, DATA, OR PROFITS; OR BUSINESS
// INTERRUPTION) HOWEVER CAUSED AND ON ANY THEORY OF LIABILITY, WHETHER IN
// CONTRACT, STRICT LIABILITY, OR TORT (INCLUDING NEGLIGENCE OR OTHERWISE)
// ARISING IN ANY WAY OUT OF THE USE OF THIS SOFTWARE, EVEN IF ADVISED OF THE
// POSSIBILITY OF SUCH DAMAGE.

//! Encoder transforms for the core's one tile at the image origin.

const ALPHA: f32 = f32::from_bits(0xbfcb_0673);
const BETA: f32 = f32::from_bits(0xbd59_01ae);
const GAMMA: f32 = f32::from_bits(0x3f62_0676);
const DELTA: f32 = f32::from_bits(0x3ee3_1355);
const K: f32 = f32::from_bits(0x3f9d_7658);
const INV_K: f32 = f32::from_bits(0x3f50_19c3);
const COLUMN_BATCH_53: usize = 8;
const COLUMN_BATCH_97: usize = 16;

const NORMS: [[f64; 10]; 4] = [
    [1.000, 1.500, 2.750, 5.375, 10.68, 21.34, 42.67, 85.33, 170.7, 341.3],
    [1.038, 1.592, 2.919, 5.703, 11.33, 22.64, 45.25, 90.48, 180.9, 0.0],
    [1.038, 1.592, 2.919, 5.703, 11.33, 22.64, 45.25, 90.48, 180.9, 0.0],
    [0.7186, 0.9218, 1.586, 3.043, 6.019, 12.01, 24.00, 47.97, 95.93, 0.0],
];

const NORMS_REAL: [[f64; 10]; 4] = [
    [1.000, 1.965, 4.177, 8.403, 16.90, 33.84, 67.69, 135.3, 270.6, 540.9],
    [2.022, 3.989, 8.355, 17.04, 34.27, 68.63, 137.3, 274.6, 549.0, 0.0],
    [2.022, 3.989, 8.355, 17.04, 34.27, 68.63, 137.3, 274.6, 549.0, 0.0],
    [2.080, 3.865, 8.307, 17.18, 34.71, 69.59, 139.3, 278.6, 557.2, 0.0],
];

const MCT_NORMS: [f64; 3] = [1.732, 0.8292, 0.8292];
const MCT_NORMS_REAL: [f64; 3] = [1.732, 1.805, 1.573];

pub(super) fn norm(level: usize, orientation: u8, reversible: bool) -> f64 {
    let index = level.min(if orientation == 0 { 9 } else { 8 });
    let table = if reversible { &NORMS } else { &NORMS_REAL };
    table[usize::from(orientation)][index]
}

pub(super) fn colour_norm(component: usize, reversible: bool, mct: bool) -> f64 {
    if !mct || component >= 3 {
        return 1.0;
    }
    let table = if reversible { MCT_NORMS } else { MCT_NORMS_REAL };
    table[component]
}

fn gain(orientation: u8) -> u32 {
    orientation.count_ones()
}

#[derive(Clone, Copy, Debug, Default)]
pub(super) struct Step {
    pub(super) exponent: u8,
    pub(super) mantissa: u16,
}

impl Step {
    /// The quantization step before the six fractional Tier-1 bits are added.
    pub(super) fn size(self, orientation: u8) -> f32 {
        // This is an exact binary fraction followed by multiplication by a power of two.
        let power =
            8 + i32::try_from(gain(orientation)).expect("subband gain is at most two") - i32::from(self.exponent);
        (1.0 + f32::from(self.mantissa) / 2048.0) * 2.0_f32.powi(power)
    }
}

/// OpenJPEG's explicit QCD step for one band at eight-bit precision.
#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "the positive QCD step is floored as in OpenJPEG"
)]
pub(super) fn step(level: usize, orientation: u8, reversible: bool) -> Step {
    let band_gain = if reversible { gain(orientation) } else { 0 };
    let size = if reversible {
        1.0
    } else {
        1.0 / norm(level, orientation, false)
    };
    let scaled = (size * 8192.0).floor() as u32;
    let log = scaled.ilog2();
    let mantissa = if log > 11 {
        scaled >> (log - 11)
    } else {
        scaled << (11 - log)
    };
    Step {
        exponent: u8::try_from(8 + band_gain + 13 - log).expect("eight-bit QCD exponent fits in u8"),
        mantissa: u16::try_from(mantissa & 0x7ff).expect("masked mantissa fits in eleven bits"),
    }
}

pub(super) fn from_sample(value: i32) -> f32 {
    f32::from_bits(value.cast_unsigned())
}

pub(super) fn to_sample(value: f32) -> i32 {
    value.to_bits().cast_signed()
}

pub(super) fn shift_sample(value: u8, reversible: bool) -> i32 {
    let shifted = i16::from(value) - 128;
    if reversible {
        i32::from(shifted)
    } else {
        to_sample(f32::from(shifted))
    }
}

pub(super) fn colour_transform_slice(red: &mut [i32], green: &mut [i32], blue: &mut [i32], reversible: bool) {
    if reversible {
        for ((red, green), blue) in red.iter_mut().zip(green).zip(blue) {
            let (r, g, b) = (*red, *green, *blue);
            *red = (r + 2 * g + b) >> 2;
            *green = b - g;
            *blue = r - g;
        }
    } else {
        for ((red, green), blue) in red.iter_mut().zip(green).zip(blue) {
            let (r, g, b) = (from_sample(*red), from_sample(*green), from_sample(*blue));
            *red = to_sample(0.299 * r + 0.587 * g + 0.114 * b);
            *green = to_sample(-0.16875 * r - 0.331260 * g + 0.5 * b);
            *blue = to_sample(0.5 * r - 0.41869 * g - 0.08131 * b);
        }
    }
}

pub(super) fn colour_transform(planes: &mut [i32], samples: usize, reversible: bool) {
    let (red, tail) = planes.split_at_mut(samples);
    let (green, tail) = tail.split_at_mut(samples);
    let (blue, _) = tail.split_at_mut(samples);
    colour_transform_slice(red, green, blue, reversible);
}

fn lift_53_split(evens: &mut [i32], odds: &mut [i32]) {
    let n_even = evens.len();
    let n_odd = odds.len();
    let interior_odd = n_even - 1;
    for ((odd, &e0), &e1) in odds[..interior_odd]
        .iter_mut()
        .zip(&evens[..interior_odd])
        .zip(&evens[1..])
    {
        *odd = odd.wrapping_sub(e0.wrapping_add(e1) >> 1);
    }
    if n_odd > interior_odd {
        odds[n_odd - 1] = odds[n_odd - 1].wrapping_sub(evens[n_odd - 1]);
    }

    evens[0] = evens[0].wrapping_add(odds[0].wrapping_add(odds[0]).wrapping_add(2) >> 2);
    let interior_even = n_odd;
    for ((even, &o0), &o1) in evens[1..interior_even]
        .iter_mut()
        .zip(&odds[..interior_even - 1])
        .zip(&odds[1..interior_even])
    {
        *even = even.wrapping_add(o0.wrapping_add(o1).wrapping_add(2) >> 2);
    }
    if n_even > n_odd {
        let tail = odds[n_odd - 1];
        evens[n_odd] = evens[n_odd].wrapping_add(tail.wrapping_add(tail).wrapping_add(2) >> 2);
    }
}

fn lift_53_columns(line: &mut [[i32; COLUMN_BATCH_53]]) {
    let last = line.len() - 1;
    for row in (1..last).step_by(2) {
        let [above, centre, below] = [line[row - 1], line[row], line[row + 1]];
        line[row] = core::array::from_fn(|i| centre[i].wrapping_sub(above[i].wrapping_add(below[i]) >> 1));
    }
    if last % 2 == 1 {
        let [centre, above] = [line[last], line[last - 1]];
        line[last] = core::array::from_fn(|i| centre[i].wrapping_sub(above[i]));
    }
    for row in (0..=last).step_by(2) {
        let above = line[row.abs_diff(1)];
        let below = line[if row == last { last - 1 } else { row + 1 }];
        let centre = line[row];
        line[row] =
            core::array::from_fn(|i| centre[i].wrapping_add(above[i].wrapping_add(below[i]).wrapping_add(2) >> 2));
    }
}

fn lift_97_columns<const LANES: usize>(line: &mut [[i32; LANES]], parity: usize, coefficient: f32) {
    let last = line.len() - 1;
    let start = if parity == 0 {
        let [centre, below] = [line[0], line[1]];
        line[0] = core::array::from_fn(|i| {
            let sum = from_sample(below[i]) + from_sample(below[i]);
            to_sample(from_sample(centre[i]) + sum * coefficient)
        });
        2
    } else {
        1
    };
    for at in (start..last).step_by(2) {
        let [above, centre, below] = [line[at - 1], line[at], line[at + 1]];
        line[at] = core::array::from_fn(|i| {
            let sum = from_sample(above[i]) + from_sample(below[i]);
            to_sample(from_sample(centre[i]) + sum * coefficient)
        });
    }
    if last % 2 == parity {
        let [above, centre] = [line[last - 1], line[last]];
        line[last] = core::array::from_fn(|i| {
            let neighbour = 2.0 * from_sample(above[i]);
            to_sample(from_sample(centre[i]) + neighbour * coefficient)
        });
    }
}

/// The 9/7 lifting steps and scaling of `lift_and_scale_97`, applied to a full column batch.
/// Every element sees the same float operations in the same order as the single-column form.
fn lift_and_scale_97_columns<const LANES: usize>(line: &mut [[i32; LANES]]) {
    lift_97_columns(line, 1, ALPHA);
    lift_97_columns(line, 0, BETA);
    lift_97_columns(line, 1, GAMMA);
    lift_97_columns(line, 0, DELTA);
    for (row, lanes) in line.iter_mut().enumerate() {
        let scale = if row % 2 == 0 { INV_K } else { K };
        *lanes = lanes.map(|sample| to_sample(from_sample(sample) * scale));
    }
}

fn forward_columns_97<const LANES: usize>(
    plane: &mut [i32],
    stride: usize,
    cols: usize,
    rows: usize,
    line: &mut [i32],
) -> usize {
    if cols < LANES || rows < 2 {
        return 0;
    }
    let lanes = line[..rows * LANES].as_chunks_mut::<LANES>().0;
    let end = cols / LANES * LANES;
    for col in (0..end).step_by(LANES) {
        let range = col..col + LANES;
        for (tmp, row) in lanes.iter_mut().zip(plane.chunks_exact(stride)) {
            tmp.copy_from_slice(&row[range.clone()]);
        }
        lift_and_scale_97_columns(lanes);
        let bands = lanes.iter().step_by(2).chain(lanes.iter().skip(1).step_by(2));
        for (row, tmp) in plane.chunks_exact_mut(stride).zip(bands) {
            row[range.clone()].copy_from_slice(tmp);
        }
    }
    end
}

fn forward_columns(
    plane: &mut [i32],
    stride: usize,
    cols: usize,
    rows: usize,
    reversible: bool,
    line: &mut [i32],
) -> usize {
    if !reversible && cols >= COLUMN_BATCH_97 {
        return forward_columns_97::<COLUMN_BATCH_97>(plane, stride, cols, rows, line);
    }
    if cols < COLUMN_BATCH_53 || rows < 2 {
        return 0;
    }
    let lanes = line[..rows * COLUMN_BATCH_53].as_chunks_mut::<COLUMN_BATCH_53>().0;
    let end = cols / COLUMN_BATCH_53 * COLUMN_BATCH_53;
    for col in (0..end).step_by(COLUMN_BATCH_53) {
        let range = col..col + COLUMN_BATCH_53;
        for (tmp, row) in lanes.iter_mut().zip(plane.chunks_exact(stride)) {
            tmp.copy_from_slice(&row[range.clone()]);
        }
        if reversible {
            lift_53_columns(lanes);
        } else {
            lift_and_scale_97_columns(lanes);
        }
        let bands = lanes.iter().step_by(2).chain(lanes.iter().skip(1).step_by(2));
        for (row, tmp) in plane.chunks_exact_mut(stride).zip(bands) {
            row[range.clone()].copy_from_slice(tmp);
        }
    }
    end
}

fn lift_97_odd(evens: &[i32], odds: &mut [i32], coefficient: f32) {
    let interior = evens.len() - 1;
    for ((odd, &e0), &e1) in odds[..interior].iter_mut().zip(&evens[..interior]).zip(&evens[1..]) {
        let sum = from_sample(e0) + from_sample(e1);
        *odd = to_sample(from_sample(*odd) + sum * coefficient);
    }
    if odds.len() > interior {
        let neighbour = 2.0 * from_sample(evens[interior]);
        odds[interior] = to_sample(from_sample(odds[interior]) + neighbour * coefficient);
    }
}

fn lift_97_even(evens: &mut [i32], odds: &[i32], coefficient: f32) {
    let first_odd = from_sample(odds[0]);
    evens[0] = to_sample(from_sample(evens[0]) + (first_odd + first_odd) * coefficient);
    let interior = odds.len();
    for ((even, &o0), &o1) in evens[1..interior]
        .iter_mut()
        .zip(&odds[..interior - 1])
        .zip(&odds[1..interior])
    {
        let sum = from_sample(o0) + from_sample(o1);
        *even = to_sample(from_sample(*even) + sum * coefficient);
    }
    if evens.len() > interior {
        // Forward OpenJPEG doubles the neighbour, unlike its inverse's doubled coefficient.
        let neighbour = 2.0 * from_sample(odds[interior - 1]);
        evens[interior] = to_sample(from_sample(evens[interior]) + neighbour * coefficient);
    }
}

fn lift_and_scale_97_split(evens: &mut [i32], odds: &mut [i32]) {
    lift_97_odd(evens, odds, ALPHA);
    lift_97_even(evens, odds, BETA);
    lift_97_odd(evens, odds, GAMMA);
    lift_97_even(evens, odds, DELTA);
    for sample in evens {
        *sample = to_sample(from_sample(*sample) * INV_K);
    }
    for sample in odds {
        *sample = to_sample(from_sample(*sample) * K);
    }
}

fn forward_column_tail(data: &mut [i32], stride: usize, rows: usize, reversible: bool, line: &mut [i32]) {
    if rows < 2 {
        return;
    }
    let split = rows.div_ceil(2);
    let (evens, odds) = line[..rows].split_at_mut(split);
    for (k, slot) in evens.iter_mut().enumerate() {
        *slot = data[(2 * k) * stride];
    }
    for (k, slot) in odds.iter_mut().enumerate() {
        *slot = data[(2 * k + 1) * stride];
    }
    if reversible {
        lift_53_split(evens, odds);
    } else {
        lift_and_scale_97_split(evens, odds);
    }
    for (dst, &sample) in data.iter_mut().step_by(stride).zip(&line[..rows]) {
        *dst = sample;
    }
}

fn forward_row(row: &mut [i32], reversible: bool, line: &mut [i32]) {
    let cols = row.len();
    if cols < 2 {
        return;
    }
    let split = cols.div_ceil(2);
    let scratch = &mut line[..cols];
    {
        let (evens, odds) = scratch.split_at_mut(split);
        let (pairs, rem) = row.as_chunks::<2>();
        for ((even, odd), &[a, b]) in evens.iter_mut().zip(odds.iter_mut()).zip(pairs) {
            *even = a;
            *odd = b;
        }
        if let [last] = rem {
            evens[split - 1] = *last;
        }
        if reversible {
            lift_53_split(evens, odds);
        } else {
            lift_and_scale_97_split(evens, odds);
        }
    }
    row.copy_from_slice(scratch);
}

pub(super) fn scratch_len(width: usize, height: usize, reversible: bool) -> usize {
    let batch = if !reversible && width >= COLUMN_BATCH_97 {
        COLUMN_BATCH_97
    } else {
        COLUMN_BATCH_53
    };
    if width >= batch {
        width.max(height * batch)
    } else {
        width.max(height)
    }
}

/// Work down from the largest resolution. Each step writes the low-pass rows and columns first.
/// `line` has the size returned by `scratch_len`.
pub(super) fn forward(
    plane: &mut [i32],
    width: usize,
    height: usize,
    levels: usize,
    reversible: bool,
    line: &mut [i32],
) {
    let (mut cols, mut rows) = (width, height);
    for _ in 1..levels {
        // The C++ encoder transforms columns before rows, the reverse of its decoder.
        let batched = forward_columns(plane, width, cols, rows, reversible, line);
        for col in batched..cols {
            forward_column_tail(&mut plane[col..], width, rows, reversible, line);
        }
        for row in 0..rows {
            let at = row * width;
            forward_row(&mut plane[at..at + cols], reversible, line);
        }
        cols = cols.div_ceil(2);
        rows = rows.div_ceil(2);
    }
}
