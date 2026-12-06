// SPDX-License-Identifier: BSD-2-Clause
// Copyright (c) 2026, Anne Skydancer (neo-j2k)
// OpenJPEG's encoder passes, transcribed from src/enc_t1.cpp. See LICENSE.OpenJPEG.

#[cfg(all(test, not(miri)))]
mod differential;
mod distortion;
mod mq;

use core::cell::Cell;

#[cfg(any(test, feature = "bench-internals"))]
use super::Block;
use super::{Pass, T1Params, memory_error, wavelet};
use crate::t1::tables::{SIGN_CONTEXT, SIGN_PREDICTION, ZERO_CONTEXT};
use crate::{Error, ErrorKind};
use mq::{CONTEXT_AGGREGATE, CONTEXT_UNIFORM, Encoder, Run};

const FRACTIONAL_BITS: u32 = 6;
const MAX_SIDE: usize = 64;
const MAX_FLAGS: usize = (MAX_SIDE + 2) * (MAX_SIDE.div_ceil(4) + 2);
const MAX_PASSES: usize = 3 * (31 - FRACTIONAL_BITS as usize);
const SHORT_HEIGHT: usize = 4;

fn code_capacity(samples: usize) -> usize {
    1 + 74 + 3 * (MAX_PASSES - 2) + samples * 4
}

fn pair_capacity(samples: usize) -> usize {
    samples.next_power_of_two().max(4)
}

const SIGMA_THIS: u32 = 1 << 4;
const SIGMA_NEIGHBOURS: u32 = 0x1ef;
const PI_THIS: u32 = 1 << 21;
const ALL_PI: u32 = PI_THIS | (PI_THIS << 3) | (PI_THIS << 6) | (PI_THIS << 9);
const ALL_SIGMA: u32 = SIGMA_THIS | (SIGMA_THIS << 3) | (SIGMA_THIS << 6) | (SIGMA_THIS << 9);
const PI_TO_SIGMA: u32 = PI_THIS.trailing_zeros() - SIGMA_THIS.trailing_zeros();
const CONTEXT_MAGNITUDE: u8 = 14;

#[derive(Debug, Default)]
pub(super) struct Workspace {
    samples: Vec<u32>,
    flags: Vec<u32>,
    bytes: Vec<u8>,
    passes: Vec<Pass>,
    pairs: Vec<u8>,
}

impl Workspace {
    /// Pre-size the Tier-1 scratch buffers once for the largest code-block of a tile,
    /// avoiding repeated `try_reserve_exact` reallocations from coarse to fine bands.
    pub(super) fn prepare_for_tile(&mut self, max_samples: usize, max_flags: usize) -> Result<(), Error> {
        if max_samples == 0 {
            return Ok(());
        }
        reserve_buffer(&mut self.samples, max_samples)?;
        reserve_buffer(&mut self.flags, max_flags)?;
        reserve_buffer(&mut self.bytes, code_capacity(max_samples))?;
        reserve_buffer(&mut self.pairs, pair_capacity(max_samples))?;
        if self.passes.capacity() < MAX_PASSES {
            self.passes
                .try_reserve_exact(MAX_PASSES - self.passes.len())
                .map_err(|_| memory_error())?;
        }
        Ok(())
    }

    pub(super) fn encoded_bytes(&self, len: usize) -> &[u8] {
        &self.bytes[1..1 + len]
    }

    pub(super) fn encoded_passes(&self) -> &[Pass] {
        &self.passes
    }
}

fn reserve_buffer<T: Copy + Default>(buffer: &mut Vec<T>, len: usize) -> Result<(), Error> {
    if buffer.len() < len {
        buffer
            .try_reserve_exact(len - buffer.len())
            .map_err(|_| memory_error())?;
        buffer.resize(len, T::default());
    }
    Ok(())
}

fn magnitude(value: u32) -> u32 {
    value & 0x7fff_ffff
}

fn distortion_table(refinement: bool, plane: u32) -> &'static [i16; 128] {
    match (refinement, plane == 0) {
        (false, false) => &distortion::SIGNIFICANCE,
        (false, true) => &distortion::SIGNIFICANCE_PLANE_ZERO,
        (true, false) => &distortion::REFINEMENT,
        (true, true) => &distortion::REFINEMENT_PLANE_ZERO,
    }
}

/// What the three passes need of a bit-plane: the magnitude bit, the distortion table and the shift.
///
/// `DIST` is whether the passes measure the distortion they remove; without it `decrease` is zero and the table loads
/// and sums vanish from the passes.
#[derive(Clone, Copy)]
struct Plane<const DIST: bool> {
    one: u32,
    shift: u32,
    significance: &'static [i16; 128],
    refinement: &'static [i16; 128],
}

impl<const DIST: bool> Plane<DIST> {
    fn new(shift: u32) -> Self {
        Self {
            one: 1 << (shift + FRACTIONAL_BITS),
            shift,
            significance: distortion_table(false, shift),
            refinement: distortion_table(true, shift),
        }
    }

    fn bit(self, sample: u32) -> u32 {
        u32::from(sample & self.one != 0)
    }

    fn decrease(self, table: &[i16; 128], sample: u32) -> i32 {
        if DIST {
            i32::from(table[((magnitude(sample) >> self.shift) & 0x7f) as usize])
        } else {
            0
        }
    }
}

struct Passes<'a, const DIST: bool> {
    data: &'a [u32],
    flags: &'a mut [u32],
    width: usize,
    height: usize,
    zero_context: &'static [u8; 512],
}

/// The refinement pass's magnitude contexts, doubled (a pair's bit goes in bit 0), by whether a neighbour is
/// significant (bit 0 of the index) and whether the sample was refined before (bit 1).
const MAGNITUDE_PAIR: [u8; 4] = [
    CONTEXT_MAGNITUDE * 2,
    CONTEXT_MAGNITUDE * 2 + 2,
    CONTEXT_MAGNITUDE * 2 + 4,
    CONTEXT_MAGNITUDE * 2 + 4,
];
const _: () = assert!(CONTEXT_MAGNITUDE * 2 + 4 < 128);

struct Row<'f> {
    left: &'f [Cell<u32>],
    mid: &'f [Cell<u32>],
    right: &'f [Cell<u32>],
}

impl<'f> Row<'f> {
    #[inline(always)]
    fn new(row: &'f [Cell<u32>], width: usize) -> Self {
        Self {
            left: &row[..width],
            mid: &row[1..width + 1],
            right: &row[2..width + 2],
        }
    }
}

struct Stripe<'f> {
    above: Row<'f>,
    here: Row<'f>,
    below: Row<'f>,
}

#[inline(always)]
fn set_bits(cell: &Cell<u32>, bits: u32) {
    cell.set(cell.get() | bits);
}

/// The rows of a column that a cleanup pass may code: bit 3r is row r.
const ALL_ROWS: u32 = 0x249;

impl<const DIST: bool> Passes<'_, DIST> {
    fn initialize<const SHORT: bool>(&mut self) {
        let stride = self.width + 2;
        if SHORT {
            let out_of_bounds = if self.height == 4 {
                0
            } else {
                ALL_PI & (u32::MAX << (21 + self.height * 3))
            };
            self.flags[stride..2 * stride].fill(out_of_bounds);
            return;
        }
        self.flags.fill(0);
        let stripes = self.height.div_ceil(4);
        self.flags[..stride].fill(ALL_PI);
        self.flags[(stripes + 1) * stride..].fill(ALL_PI);
        let rows = self.height % 4;
        if rows != 0 {
            let out_of_bounds = ALL_PI & (u32::MAX << (21 + rows * 3));
            self.flags[stripes * stride..(stripes + 1) * stride].fill(out_of_bounds);
        }
    }

    #[inline(always)]
    fn stripe(flags: &mut [u32], width: usize, index: usize) -> Stripe<'_> {
        assert!(width <= MAX_SIDE);
        let stride = width + 2;
        let cells = Cell::from_mut(&mut flags[index * stride..(index + 3) * stride]).as_slice_of_cells();
        Stripe {
            above: Row::new(&cells[..stride], width),
            here: Row::new(&cells[stride..2 * stride], width),
            below: Row::new(&cells[2 * stride..], width),
        }
    }

    #[inline(always)]
    fn significance_context(zero_context: &[u8; 512], flags: u32) -> usize {
        usize::from(zero_context[(flags & SIGMA_NEIGHBOURS) as usize])
    }

    /// Codes the sign of the sample of row `LANE` of the column at `col`, which has just become significant, and
    /// marks it and its neighbours in the flags. The row is a constant, so that every shift is.
    #[inline(always)]
    fn sign<const LANE: usize, const SHORT: bool>(
        stripe: &Stripe<'_>,
        coder: &mut Run<'_>,
        col: usize,
        sample: u32,
        column_flags: &mut u32,
    ) {
        let flags = *column_flags;
        let shift = LANE * 3;
        let west = stripe.here.left[col].get();
        let east = stripe.here.right[col].get();
        let north_shift = if LANE == 0 { 14 } else { 12 + LANE * 3 };
        let mut lookup = (flags >> shift) & 0x00aa;
        lookup |= (west >> (19 + shift)) & 1;
        lookup |= (east >> (17 + shift)) & (1 << 2);
        lookup |= (flags >> north_shift) & (1 << 4);
        lookup |= (flags >> (16 + shift)) & (1 << 6);
        let lookup = (lookup & 0xff) as usize;
        let sign = sample >> 31;
        coder.symbol(
            usize::from(SIGN_CONTEXT[lookup]),
            sign ^ u32::from(SIGN_PREDICTION[lookup]),
        );

        stripe.here.left[col].set(west | ((1 << 5) << shift));
        *column_flags = flags | (((sign << 19) | SIGMA_THIS) << shift);
        stripe.here.right[col].set(east | ((1 << 3) << shift));
        if !SHORT && LANE == 0 {
            set_bits(&stripe.above.mid[col], (sign << 31) | (1 << 16));
            set_bits(&stripe.above.left[col], 1 << 17);
            set_bits(&stripe.above.right[col], 1 << 15);
        }
        if !SHORT && LANE == 3 {
            set_bits(&stripe.below.mid[col], (sign << 18) | (1 << 1));
            set_bits(&stripe.below.left[col], 1 << 2);
            set_bits(&stripe.below.right[col], 1);
        }
    }

    /// One row of a column in the significance-propagation pass.
    #[allow(
        clippy::too_many_arguments,
        reason = "hot per-lane helper keeps all state in registers"
    )]
    #[inline(always)]
    fn significance_lane<const LANE: usize, const SHORT: bool>(
        zero_context: &[u8; 512],
        stripe: &Stripe<'_>,
        coder: &mut Run<'_>,
        col: usize,
        sample: u32,
        plane: Plane<DIST>,
        column_flags: &mut u32,
    ) -> i32 {
        let flags = *column_flags >> (LANE * 3);
        let mut change = 0;
        if flags & (SIGMA_THIS | PI_THIS) == 0 && flags & SIGMA_NEIGHBOURS != 0 {
            let significant = plane.bit(sample);
            coder.symbol(Self::significance_context(zero_context, flags), significant);
            if significant != 0 {
                Self::sign::<LANE, SHORT>(stripe, coder, col, sample, column_flags);
                change = plane.decrease(plane.significance, sample);
            }
            *column_flags |= PI_THIS << (LANE * 3);
        }
        change
    }

    #[inline(never)]
    fn significance<const SHORT: bool>(&mut self, registers: &mut Encoder<'_>, plane: Plane<DIST>) -> i32 {
        let mut coder = registers.lend();
        let width = self.width;
        let zero_context = self.zero_context;
        let (whole, partial) = self.data.split_at(self.height / 4 * 4 * width);
        let mut change = 0;
        for (stripe_idx, samples) in whole.chunks_exact(4 * width).enumerate() {
            let stripe = Self::stripe(self.flags, width, stripe_idx);
            let columns = &samples.as_chunks::<4>().0[..width];
            for (col, lanes) in columns.iter().enumerate() {
                let mut column_flags = stripe.here.mid[col].get();
                if column_flags == 0 || (column_flags | (column_flags >> PI_TO_SIGMA)) & ALL_SIGMA == ALL_SIGMA {
                    continue;
                }
                change += Self::significance_lane::<0, SHORT>(
                    zero_context,
                    &stripe,
                    &mut coder,
                    col,
                    lanes[0],
                    plane,
                    &mut column_flags,
                );
                change += Self::significance_lane::<1, SHORT>(
                    zero_context,
                    &stripe,
                    &mut coder,
                    col,
                    lanes[1],
                    plane,
                    &mut column_flags,
                );
                change += Self::significance_lane::<2, SHORT>(
                    zero_context,
                    &stripe,
                    &mut coder,
                    col,
                    lanes[2],
                    plane,
                    &mut column_flags,
                );
                change += Self::significance_lane::<3, SHORT>(
                    zero_context,
                    &stripe,
                    &mut coder,
                    col,
                    lanes[3],
                    plane,
                    &mut column_flags,
                );
                stripe.here.mid[col].set(column_flags);
            }
        }
        let rows = partial.len() / width;
        if rows != 0 {
            let stripe = Self::stripe(self.flags, width, if SHORT { 0 } else { self.height / 4 });
            for (col, lanes) in partial.chunks_exact(rows).take(width).enumerate() {
                let mut column_flags = stripe.here.mid[col].get();
                if column_flags == 0 || (column_flags | (column_flags >> PI_TO_SIGMA)) & ALL_SIGMA == ALL_SIGMA {
                    continue;
                }
                change += Self::significance_lane::<0, SHORT>(
                    zero_context,
                    &stripe,
                    &mut coder,
                    col,
                    lanes[0],
                    plane,
                    &mut column_flags,
                );
                if let Some(&sample) = lanes.get(1) {
                    change += Self::significance_lane::<1, SHORT>(
                        zero_context,
                        &stripe,
                        &mut coder,
                        col,
                        sample,
                        plane,
                        &mut column_flags,
                    );
                }
                if let Some(&sample) = lanes.get(2) {
                    change += Self::significance_lane::<2, SHORT>(
                        zero_context,
                        &stripe,
                        &mut coder,
                        col,
                        sample,
                        plane,
                        &mut column_flags,
                    );
                }
                stripe.here.mid[col].set(column_flags);
            }
        }
        let kept = coder.finish();
        registers.restore(kept);
        change
    }

    /// One row of a column in the refinement pass: its pair is stored whatever the row (the next pair overwrites
    /// it when the row is not refined), and the list grows by one when the column's `eligible` mask has the row.
    #[inline(always)]
    fn refine_row<const LANE: usize>(
        list: &mut [u8],
        length: &mut usize,
        flags: u32,
        eligible: u32,
        sample: u32,
        plane: Plane<DIST>,
        change: &mut i32,
    ) {
        let refined = (eligible >> (4 + 3 * LANE)) & 1 != 0;
        let row = flags >> (3 * LANE);
        let context = u32::from(row & SIGMA_NEIGHBOURS != 0) | ((row >> 19) & 2);
        list[*length & (list.len() - 1)] = MAGNITUDE_PAIR[(context & 3) as usize] | u8::from(plane.bit(sample) != 0);
        *length += usize::from(refined);
        *change += plane.decrease(plane.refinement, sample) & -i32::from(refined);
    }

    /// The refinement pass changes no significance or visited mark, so the samples it codes, their order and their
    /// contexts are fixed by the flags at its start: one scan lists the pairs of every stripe, and one loop codes
    /// the list.
    #[inline(never)]
    fn refine(&mut self, registers: &mut Encoder<'_>, plane: Plane<DIST>, list: &mut [u8]) -> i32 {
        debug_assert!(list.len().is_power_of_two());
        let mut coder = registers.lend();
        let width = self.width;
        let stride = width + 2;
        let (whole, partial) = self.data.split_at(self.height / 4 * 4 * width);
        let mut length = 0;
        let mut change = 0;
        for (stripe_idx, samples) in whole.chunks_exact(4 * width).enumerate() {
            let row_flags = &mut self.flags[(stripe_idx + 1) * stride + 1..][..width];
            let columns = &samples.as_chunks::<4>().0[..width];
            for (slot, lanes) in row_flags.iter_mut().zip(columns) {
                let flags = *slot;
                // Padding lanes never get SIGMA_THIS, so only real samples are eligible.
                let eligible = flags & !(flags >> PI_TO_SIGMA) & ALL_SIGMA;
                if eligible == 0 {
                    continue;
                }
                Self::refine_row::<0>(list, &mut length, flags, eligible, lanes[0], plane, &mut change);
                Self::refine_row::<1>(list, &mut length, flags, eligible, lanes[1], plane, &mut change);
                Self::refine_row::<2>(list, &mut length, flags, eligible, lanes[2], plane, &mut change);
                Self::refine_row::<3>(list, &mut length, flags, eligible, lanes[3], plane, &mut change);
                *slot = flags | (eligible << 16);
            }
        }
        let rows = partial.len() / width;
        if rows != 0 {
            let row_flags = &mut self.flags[(self.height / 4 + 1) * stride + 1..][..width];
            for (slot, lanes) in row_flags.iter_mut().zip(partial.chunks_exact(rows)) {
                let flags = *slot;
                let eligible = flags & !(flags >> PI_TO_SIGMA) & ALL_SIGMA;
                if eligible == 0 {
                    continue;
                }
                Self::refine_row::<0>(list, &mut length, flags, eligible, lanes[0], plane, &mut change);
                if let Some(&sample) = lanes.get(1) {
                    Self::refine_row::<1>(list, &mut length, flags, eligible, sample, plane, &mut change);
                }
                if let Some(&sample) = lanes.get(2) {
                    Self::refine_row::<2>(list, &mut length, flags, eligible, sample, plane, &mut change);
                }
                *slot = flags | (eligible << 16);
            }
        }
        coder.pairs(&list[..length]);
        let kept = coder.finish();
        registers.restore(kept);
        change
    }

    /// One row of a column of the cleanup pass, coded when the column's candidate mask `rows` has it: its
    /// significance, and its sign when it is.
    #[allow(
        clippy::too_many_arguments,
        reason = "hot per-lane helper keeps all state in registers"
    )]
    #[inline(always)]
    fn cleanup_lane<const LANE: usize, const SHORT: bool>(
        zero_context: &[u8; 512],
        stripe: &Stripe<'_>,
        coder: &mut Run<'_>,
        col: usize,
        sample: u32,
        plane: Plane<DIST>,
        rows: u32,
        column_flags: &mut u32,
    ) -> i32 {
        let mut change = 0;
        if (rows >> (3 * LANE)) & 1 != 0 {
            let flags = *column_flags >> (3 * LANE);
            let significant = plane.bit(sample);
            coder.symbol(Self::significance_context(zero_context, flags), significant);
            if significant != 0 {
                Self::sign::<LANE, SHORT>(stripe, coder, col, sample, column_flags);
                change = plane.decrease(plane.significance, sample);
            }
        }
        change
    }

    /// The first significant row of a run-mode column: its sign alone is coded.
    #[inline(always)]
    fn cleanup_first<const LANE: usize, const SHORT: bool>(
        stripe: &Stripe<'_>,
        coder: &mut Run<'_>,
        col: usize,
        lanes: &[u32; 4],
        plane: Plane<DIST>,
        column_flags: &mut u32,
    ) -> i32 {
        Self::sign::<LANE, SHORT>(stripe, coder, col, lanes[LANE], column_flags);
        plane.decrease(plane.significance, lanes[LANE])
    }

    #[inline(never)]
    fn cleanup<const SHORT: bool>(&mut self, registers: &mut Encoder<'_>, plane: Plane<DIST>) -> i32 {
        let mut coder = registers.lend();
        let width = self.width;
        let zero_context = self.zero_context;
        let (whole, partial) = self.data.split_at(self.height / 4 * 4 * width);
        let mut change = 0;
        for (stripe_idx, samples) in whole.chunks_exact(4 * width).enumerate() {
            let stripe = Self::stripe(self.flags, width, stripe_idx);
            let columns = &samples.as_chunks::<4>().0[..width];
            for (col, lanes) in columns.iter().enumerate() {
                let mut column_flags = stripe.here.mid[col].get();
                if (column_flags | (column_flags >> PI_TO_SIGMA)) & ALL_SIGMA == ALL_SIGMA {
                    stripe.here.mid[col].set(column_flags & !ALL_PI);
                    continue;
                }
                if column_flags == 0 {
                    // Run mode: one decision for the column unless a row is significant at this plane.
                    let bits = u32::from(lanes[0] & plane.one != 0)
                        | (u32::from(lanes[1] & plane.one != 0) << 1)
                        | (u32::from(lanes[2] & plane.one != 0) << 2)
                        | (u32::from(lanes[3] & plane.one != 0) << 3);
                    coder.symbol(CONTEXT_AGGREGATE, u32::from(bits != 0));
                    if bits == 0 {
                        continue;
                    }
                    let first = bits.trailing_zeros();
                    coder.symbol(CONTEXT_UNIFORM, first >> 1);
                    coder.symbol(CONTEXT_UNIFORM, first & 1);
                    // No row is significant or visited yet, so every row after the first is coded.
                    match first {
                        0 => {
                            change += Self::cleanup_first::<0, SHORT>(
                                &stripe,
                                &mut coder,
                                col,
                                lanes,
                                plane,
                                &mut column_flags,
                            );
                            change += Self::cleanup_lane::<1, SHORT>(
                                zero_context,
                                &stripe,
                                &mut coder,
                                col,
                                lanes[1],
                                plane,
                                ALL_ROWS,
                                &mut column_flags,
                            );
                            change += Self::cleanup_lane::<2, SHORT>(
                                zero_context,
                                &stripe,
                                &mut coder,
                                col,
                                lanes[2],
                                plane,
                                ALL_ROWS,
                                &mut column_flags,
                            );
                            change += Self::cleanup_lane::<3, SHORT>(
                                zero_context,
                                &stripe,
                                &mut coder,
                                col,
                                lanes[3],
                                plane,
                                ALL_ROWS,
                                &mut column_flags,
                            );
                        }
                        1 => {
                            change += Self::cleanup_first::<1, SHORT>(
                                &stripe,
                                &mut coder,
                                col,
                                lanes,
                                plane,
                                &mut column_flags,
                            );
                            change += Self::cleanup_lane::<2, SHORT>(
                                zero_context,
                                &stripe,
                                &mut coder,
                                col,
                                lanes[2],
                                plane,
                                ALL_ROWS,
                                &mut column_flags,
                            );
                            change += Self::cleanup_lane::<3, SHORT>(
                                zero_context,
                                &stripe,
                                &mut coder,
                                col,
                                lanes[3],
                                plane,
                                ALL_ROWS,
                                &mut column_flags,
                            );
                        }
                        2 => {
                            change += Self::cleanup_first::<2, SHORT>(
                                &stripe,
                                &mut coder,
                                col,
                                lanes,
                                plane,
                                &mut column_flags,
                            );
                            change += Self::cleanup_lane::<3, SHORT>(
                                zero_context,
                                &stripe,
                                &mut coder,
                                col,
                                lanes[3],
                                plane,
                                ALL_ROWS,
                                &mut column_flags,
                            );
                        }
                        _ => {
                            change += Self::cleanup_first::<3, SHORT>(
                                &stripe,
                                &mut coder,
                                col,
                                lanes,
                                plane,
                                &mut column_flags,
                            )
                        }
                    }
                } else {
                    let rows = !((column_flags >> 4) | (column_flags >> 21)) & ALL_ROWS;
                    change += Self::cleanup_lane::<0, SHORT>(
                        zero_context,
                        &stripe,
                        &mut coder,
                        col,
                        lanes[0],
                        plane,
                        rows,
                        &mut column_flags,
                    );
                    change += Self::cleanup_lane::<1, SHORT>(
                        zero_context,
                        &stripe,
                        &mut coder,
                        col,
                        lanes[1],
                        plane,
                        rows,
                        &mut column_flags,
                    );
                    change += Self::cleanup_lane::<2, SHORT>(
                        zero_context,
                        &stripe,
                        &mut coder,
                        col,
                        lanes[2],
                        plane,
                        rows,
                        &mut column_flags,
                    );
                    change += Self::cleanup_lane::<3, SHORT>(
                        zero_context,
                        &stripe,
                        &mut coder,
                        col,
                        lanes[3],
                        plane,
                        rows,
                        &mut column_flags,
                    );
                }
                stripe.here.mid[col].set(column_flags & !ALL_PI);
            }
        }
        let rows = partial.len() / width;
        if rows != 0 {
            let stripe = Self::stripe(self.flags, width, if SHORT { 0 } else { self.height / 4 });
            let real_pi = ALL_PI & !(u32::MAX << (21 + rows * 3));
            for (col, lanes) in partial.chunks_exact(rows).take(width).enumerate() {
                let mut column_flags = stripe.here.mid[col].get();
                if (column_flags | (column_flags >> PI_TO_SIGMA)) & ALL_SIGMA == ALL_SIGMA {
                    stripe.here.mid[col].set(column_flags & !real_pi);
                    continue;
                }
                let candidates = !((column_flags >> 4) | (column_flags >> 21)) & ALL_ROWS;
                change += Self::cleanup_lane::<0, SHORT>(
                    zero_context,
                    &stripe,
                    &mut coder,
                    col,
                    lanes[0],
                    plane,
                    candidates,
                    &mut column_flags,
                );
                if let Some(&sample) = lanes.get(1) {
                    change += Self::cleanup_lane::<1, SHORT>(
                        zero_context,
                        &stripe,
                        &mut coder,
                        col,
                        sample,
                        plane,
                        candidates,
                        &mut column_flags,
                    );
                }
                if let Some(&sample) = lanes.get(2) {
                    change += Self::cleanup_lane::<2, SHORT>(
                        zero_context,
                        &stripe,
                        &mut coder,
                        col,
                        sample,
                        plane,
                        candidates,
                        &mut column_flags,
                    );
                }
                stripe.here.mid[col].set(column_flags & !real_pi);
            }
        }
        let kept = coder.finish();
        registers.restore(kept);
        change
    }
}

/// Encode a viewer-profile code-block into `workspace` without copying to an owned `Block`.
/// Returns `(numbps, byte_len)`; active passes live in `workspace.encoded_passes()` and codeword bytes in
/// `workspace.encoded_bytes(byte_len)`.
pub(super) fn encode_raw(
    workspace: &mut Workspace,
    samples_i32: &[i32],
    width: usize,
    height: usize,
    params: T1Params,
    all_passes: bool,
) -> Result<(u32, usize), Error> {
    if all_passes {
        encode_in_place::<false>(workspace, samples_i32, width, height, params)
    } else {
        encode_in_place::<true>(workspace, samples_i32, width, height, params)
    }
}

/// Encode a viewer-profile code-block. The signed fixed-point input is in stripe-column order. Every pass carries
/// its weighted distortion decrease (the bench and oracle contract).
#[cfg(any(test, feature = "bench-internals"))]
pub(super) fn encode(
    workspace: &mut Workspace,
    samples_i32: &[i32],
    width: usize,
    height: usize,
    params: T1Params,
    output: &mut Block,
) -> Result<(), Error> {
    encode_with::<true>(workspace, samples_i32, width, height, params, output)
}

#[cfg(test)]
pub(super) fn encode_all_passes(
    workspace: &mut Workspace,
    samples_i32: &[i32],
    width: usize,
    height: usize,
    params: T1Params,
    output: &mut Block,
) -> Result<(), Error> {
    encode_with::<false>(workspace, samples_i32, width, height, params, output)
}

#[cfg(any(test, feature = "bench-internals"))]
fn encode_with<const DIST: bool>(
    workspace: &mut Workspace,
    samples_i32: &[i32],
    width: usize,
    height: usize,
    params: T1Params,
    output: &mut Block,
) -> Result<(), Error> {
    output.numbps = 0;
    output.data.clear();
    output.passes.clear();
    let (numbps, len) = encode_in_place::<DIST>(workspace, samples_i32, width, height, params)?;
    output.numbps = numbps;
    if len == 0 && workspace.passes.is_empty() {
        return Ok(());
    }
    output.data.try_reserve_exact(len).map_err(|_| memory_error())?;
    output
        .passes
        .try_reserve_exact(workspace.passes.len())
        .map_err(|_| memory_error())?;
    output.data.extend_from_slice(&workspace.bytes[1..1 + len]);
    output.passes.extend_from_slice(&workspace.passes);
    Ok(())
}

fn encode_in_place<const DIST: bool>(
    workspace: &mut Workspace,
    samples_i32: &[i32],
    width: usize,
    height: usize,
    params: T1Params,
) -> Result<(u32, usize), Error> {
    if width > MAX_SIDE || height > MAX_SIDE || samples_i32.len() != width * height || params.orientation > 3 {
        return Err(Error::new(
            ErrorKind::Argument,
            "Invalid encoder code-block dimensions or orientation\n",
        ));
    }
    workspace.passes.clear();
    reserve_buffer(&mut workspace.samples, samples_i32.len())?;
    let data = &mut workspace.samples[..samples_i32.len()];
    let mut maximum = 0;
    for (&value, dest) in samples_i32.iter().zip(data.iter_mut()) {
        let magnitude = value.unsigned_abs().min(0x7fff_ffff);
        maximum = maximum.max(magnitude);
        *dest = magnitude | (u32::from(value < 0) << 31);
    }
    if maximum == 0 {
        return Ok((0, 0));
    }
    // Fractions below one step retain OpenJPEG's wrapped numbps field but emit no passes.
    let numbps = (u32::BITS - maximum.leading_zeros()).wrapping_sub(FRACTIONAL_BITS);
    if !(1..=31 - FRACTIONAL_BITS).contains(&numbps) {
        return Ok((numbps, 0));
    }

    let flag_count = (width + 2) * (height.div_ceil(4) + 2);
    debug_assert!(flag_count <= MAX_FLAGS);
    let byte_cap = code_capacity(samples_i32.len());
    let pair_cap = pair_capacity(samples_i32.len());
    reserve_buffer(&mut workspace.flags, flag_count)?;
    reserve_buffer(&mut workspace.bytes, byte_cap)?;
    reserve_buffer(&mut workspace.pairs, pair_cap)?;
    let pairs = &mut workspace.pairs[..pair_cap];
    workspace
        .passes
        .try_reserve_exact(MAX_PASSES)
        .map_err(|_| memory_error())?;
    let mut coder = Encoder::new(&mut workspace.bytes[..byte_cap]);
    let mut passes = Passes::<DIST> {
        data,
        flags: &mut workspace.flags[..flag_count],
        width,
        height,
        zero_context: &ZERO_CONTEXT.as_chunks::<512>().0[usize::from(params.orientation)],
    };
    let short = height <= SHORT_HEIGHT;
    if short {
        passes.initialize::<true>();
    } else {
        passes.initialize::<false>();
    }
    let mut step_size = f64::from(params.step_size);
    if !params.reversible {
        step_size /= match params.orientation {
            0 => 1.0,
            3 => 4.0,
            _ => 2.0,
        };
    }
    let weight = if DIST {
        wavelet::colour_norm(params.component, params.reversible, params.mct)
            * wavelet::norm(params.level, params.orientation, params.reversible)
            * step_size
    } else {
        0.0
    };
    let mut total_distortion = 0.0;
    for plane in (0..numbps).rev() {
        let context = Plane::<DIST>::new(plane);
        let first = if plane == numbps - 1 { 2 } else { 0 };
        for pass_index in first..3 {
            let decrease = match (pass_index, short) {
                (0, true) => passes.significance::<true>(&mut coder, context),
                (0, false) => passes.significance::<false>(&mut coder, context),
                (1, _) => passes.refine(&mut coder, context, pairs),
                (_, true) => passes.cleanup::<true>(&mut coder, context),
                (_, false) => passes.cleanup::<false>(&mut coder, context),
            };
            if DIST {
                let mut weighted = weight * f64::from(1 << plane);
                weighted *= weighted * f64::from(decrease) / 8192.0;
                total_distortion += weighted;
            }
            let terminated = pass_index == 2 && plane == 0;
            let rate = if terminated {
                coder.flush();
                coder.rate()
            } else {
                coder.rate().wrapping_add(3)
            };
            workspace.passes.push(Pass {
                rate,
                len: 0,
                distortion_dec: total_distortion,
                terminated,
            });
        }
    }
    if coder.overflowed() {
        return Err(Error::new(
            ErrorKind::Limit,
            "The encoded code-block exceeds the Tier-1 buffer\n",
        ));
    }
    let total_rate = coder.rate();
    let mut bounded_rate = total_rate;
    for pass in workspace.passes.iter_mut().rev() {
        pass.rate = pass.rate.min(bounded_rate);
        bounded_rate = pass.rate;
    }
    let mut previous_rate = 0u32;
    for pass in &mut workspace.passes {
        if workspace.bytes[pass.rate as usize] == 0xff {
            pass.rate -= 1;
        }
        pass.len = pass.rate.wrapping_sub(previous_rate);
        previous_rate = pass.rate;
    }
    Ok((numbps, total_rate as usize))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codeword_and_pass_distortion_match_the_cpp() {
        let mut workspace = Workspace::default();
        let mut block = Block::default();
        for (case, side, expected) in [
            (23u32, 16, 6_790_654_518_683_636_029u64),
            (63, 64, 14_005_651_912_185_562_873),
        ] {
            let mut random = 0x2fa9_3c95 ^ case;
            let samples: Vec<i32> = (0..side * side)
                .map(|_| {
                    random ^= random << 13;
                    random ^= random >> 17;
                    random ^= random << 5;
                    (i32::try_from(random % 1913).unwrap() - 956) * 64
                })
                .collect();
            let params = T1Params {
                orientation: u8::try_from(case % 4).unwrap(),
                level: ((case / 7) % 10) as usize,
                component: (case % 5) as usize,
                reversible: !case.is_multiple_of(3),
                step_size: 0.125 * ((case % 23) + 1) as f32,
                mct: !case.is_multiple_of(7),
            };
            encode(&mut workspace, &samples, side, side, params, &mut block).unwrap();
            let mut hash = 1_469_598_103_934_665_603u64;
            let mut add = |value: u64| hash = (hash ^ value).wrapping_mul(1_099_511_628_211);
            add(u64::from(block.numbps));
            add(block.passes.len() as u64);
            add(block.data.len() as u64);
            for &byte in &block.data {
                add(u64::from(byte));
            }
            for pass in &block.passes {
                add(u64::from(pass.rate));
                add(u64::from(pass.len));
                add(pass.distortion_dec.to_bits());
                add(u64::from(pass.terminated));
            }
            assert_eq!(hash, expected, "encoder code-block case {case}");
        }
    }

    #[test]
    fn all_passes_encoding_differs_from_the_full_one_only_in_the_distortion() {
        let mut workspace = Workspace::default();
        let (mut full, mut lean) = (Block::default(), Block::default());
        for case in 0..12u32 {
            let (width, height) = [(64, 64), (64, 7), (13, 64), (1, 1), (5, 6), (64, 63)][case as usize % 6];
            let mut random = 0x1f2e_3d4c ^ case.wrapping_mul(0x9e37_79b9);
            let samples: Vec<i32> = (0..width * height)
                .map(|_| {
                    random ^= random << 13;
                    random ^= random >> 17;
                    random ^= random << 5;
                    (i32::try_from(random % (1 << (6 + case % 9))).unwrap() - (1 << (5 + case % 9))) * 64
                })
                .collect();
            let params = T1Params {
                orientation: u8::try_from(case % 4).unwrap(),
                level: (case % 6) as usize,
                component: (case % 3) as usize,
                reversible: case % 2 == 0,
                step_size: 0.25 * ((case % 7) + 1) as f32,
                mct: case % 5 == 0,
            };
            encode(&mut workspace, &samples, width, height, params, &mut full).unwrap();
            encode_all_passes(&mut workspace, &samples, width, height, params, &mut lean).unwrap();
            assert_eq!(full.numbps, lean.numbps, "case {case}");
            assert_eq!(full.data, lean.data, "case {case}");
            assert_eq!(full.passes.len(), lean.passes.len(), "case {case}");
            for (full, lean) in full.passes.iter().zip(&lean.passes) {
                assert_eq!(
                    (full.rate, full.len, full.terminated),
                    (lean.rate, lean.len, lean.terminated)
                );
                assert_eq!(lean.distortion_dec.to_bits(), 0.0f64.to_bits());
            }
        }
    }

    #[test]
    fn fractional_only_block_has_no_passes() {
        let mut workspace = Workspace::default();
        let mut block = Block::default();
        let params = T1Params {
            orientation: 0,
            level: 0,
            component: 0,
            reversible: false,
            step_size: 1.0,
            mct: false,
        };
        encode(&mut workspace, &[-16], 1, 1, params, &mut block).unwrap();
        assert_eq!(block.numbps, u32::MAX);
        assert!(block.passes.is_empty());
        assert!(block.data.is_empty());
    }
}
