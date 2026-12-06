// SPDX-License-Identifier: BSD-2-Clause
// Copyright (c) 2026, Anne Skydancer (neo-j2k)
//
// Tile geometry and dequantization follow OpenJPEG's tcd.c through src/tile.cpp.
// See LICENSE.OpenJPEG for OpenJPEG's notices.

use crate::geometry::{self, Rect, ceil_div_pow2};
use crate::header::{MainHeader, SizComponent, tile::TileComponentParams};
use crate::mem::{CType, WorkBudget};
use crate::t2::TagTree;
use crate::{Error, ErrorKind};
use core::ops::{DerefMut, Range};
use std::collections::TryReserveError;

const OPJ_PRECINCT_BYTES: u32 = 56;
const OPJ_BLOCK_BYTES: u32 = 88;
const HT_BLOCK: u8 = 0x40;

#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Segment {
    pub(crate) len: u32,
    pub(crate) numpasses: u32,
    pub(crate) real_num_passes: u32,
    pub(crate) maxpasses: u32,
    pub(crate) numnewpasses: u32,
    pub(crate) newlen: u32,
}

/// One node of a packet tag tree. The trees of every precinct share the tile pool's `nodes`.
/// Stored as `MAX_VALUE - value` in `i16` so that all-zero `Default` represents `UNSET`.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct TagNode {
    unset_minus_value: i16,
    low: i16,
}

impl TagNode {
    // OpenJPEG's sentinel also bounds how far an unterminated tag code is read.
    pub(crate) const MAX_VALUE: i32 = 999;
    pub(crate) const UNSET: Self = Self {
        unset_minus_value: 0,
        low: 0,
    };

    #[inline(always)]
    pub(crate) const fn value(self) -> i32 {
        Self::MAX_VALUE - (self.unset_minus_value as i32)
    }

    pub(crate) fn decode(&mut self, bio: &mut crate::t2::Bio<'_>, inherited_low: i32, threshold: i32) -> i32 {
        let mut low = inherited_low.max(i32::from(self.low));
        let mut value = self.value();
        while low < threshold && low < value {
            if bio.bit() != 0 {
                value = low;
                #[allow(
                    clippy::cast_possible_truncation,
                    reason = "0 <= value <= MAX_VALUE (999) fits in i16"
                )]
                {
                    self.unset_minus_value = (Self::MAX_VALUE - value) as i16;
                }
                break;
            }
            low += 1;
        }
        #[allow(
            clippy::cast_possible_truncation,
            reason = "clamped to 0..=MAX_VALUE (999) fits in i16"
        )]
        {
            self.low = low.clamp(0, Self::MAX_VALUE) as i16;
        }
        low
    }
}

/// A code-block's variable-length storage lives in the tile pool's `segs`/`chunks`; the block
/// keeps the ranges. `segs` covers the reserved capacity (its length is the segment capacity,
/// as the old per-block `Vec` had `len == capacity`), `chunks` the reserved chunk slots with
/// `numchunks` live ones.
#[derive(Clone, Debug, Default)]
pub(crate) struct CodeBlock {
    pub(crate) rect: Rect,
    pub(crate) segs: Range<u32>,
    pub(crate) chunks: Range<u32>,
    pub(crate) numchunks: u32,
    pub(crate) numbps: u32,
    pub(crate) numlenbits: u32,
    pub(crate) numsegs: u32,
    pub(crate) real_num_segs: u32,
    pub(crate) numnewpasses: u32,
    pub(crate) corrupted: bool,
}

impl CodeBlock {
    pub(crate) fn reset(&mut self, rect: Rect) {
        self.segs = 0..0;
        self.chunks = 0..0;
        self.numchunks = 0;
        self.rect = rect;
        self.numbps = 0;
        self.numlenbits = 0;
        self.numsegs = 0;
        self.real_num_segs = 0;
        self.numnewpasses = 0;
        self.corrupted = false;
    }

    /// The live codeword segments of this block, in the pool's `segs`.
    #[cfg(test)]
    pub(crate) fn segments<'a>(&self, segs: &'a [Segment]) -> &'a [Segment] {
        let start = self.segs.start as usize;
        &segs[start..start + self.real_num_segs as usize]
    }

    /// The live chunk ranges of this block, in the pool's `chunks`.
    pub(crate) fn chunk_ranges<'a>(&self, chunks: &'a [Range<usize>]) -> &'a [Range<usize>] {
        let start = self.chunks.start as usize;
        &chunks[start..start + self.numchunks as usize]
    }
}

#[derive(Clone, Debug, Default)]
pub(crate) struct Precinct {
    pub(crate) rect: Rect,
    pub(crate) cw: u32,
    pub(crate) ch: u32,
    pub(crate) cblks: Range<u32>,
    pub(crate) incl: TagTree,
    pub(crate) imsb: TagTree,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct Band {
    pub(crate) rect: Rect,
    pub(crate) bandno: u32,
    pub(crate) numbps: i32,
    pub(crate) stepsize: f32,
    pub(crate) precincts: Range<u32>,
}

impl Band {
    pub(crate) const fn empty(&self) -> bool {
        self.rect.width() == 0 || self.rect.height() == 0
    }

    pub(crate) fn area_of_interest(&self, rect: Rect, reversible: bool) -> bool {
        // This decoder works on whole tiles, so the area of interest in band
        // coordinates is precisely its bounds plus the wavelet filter margin.
        let margin = if reversible { 2 } else { 3 };
        rect.x0 < self.rect.x1.saturating_add(margin)
            && rect.y0 < self.rect.y1.saturating_add(margin)
            && rect.x1 > self.rect.x0.saturating_sub(margin)
            && rect.y1 > self.rect.y0.saturating_sub(margin)
    }
}

#[derive(Clone, Debug, Default)]
pub(crate) struct Resolution {
    pub(crate) rect: Rect,
    pub(crate) pw: u32,
    pub(crate) ph: u32,
    pub(crate) pdx: u32,
    pub(crate) pdy: u32,
    pub(crate) bands: Range<u32>,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct TileComp {
    pub(crate) dx: u32,
    pub(crate) dy: u32,
    pub(crate) rect: Rect,
    pub(crate) cblksty: u8,
    pub(crate) minimum_num_resolutions: u32,
    pub(crate) reversible: bool,
    pub(crate) roishift: u8,
    pub(crate) res: Range<u32>,
    /// The component's sample plane as a range of `i32` units in the pool's `samples`.
    pub(crate) samples: Range<usize>,
}

impl TileComp {
    /// The rect of this component's finest selected resolution, in the pool's `res`.
    pub(crate) fn selected_resolution(&self, res: &[Resolution]) -> Rect {
        res[self.res.start as usize + self.minimum_num_resolutions as usize - 1].rect
    }
}

/// The per-type storage pools of one tile. Every nested per-resolution/per-band/per-precinct/
/// per-code-block `Vec` of the old layout is one of these arrays, so a fresh decode allocates
/// one buffer per type instead of one per struct. Parent structs address their children with
/// ranges into the matching pool.
/// A small inline-first store for one pool array: elements up to `N` live in the struct
/// itself (no heap allocation), larger arrays spill to one heap `Vec`. Safe because every
/// pool element type is `Default`. Only the heap part counts as retained capacity.
pub(crate) struct PoolVec<T: Default, const N: usize> {
    inline: [T; N],
    len: usize,
    heap: Vec<T>,
}

impl<T: Default, const N: usize> Default for PoolVec<T, N> {
    #[inline]
    fn default() -> Self {
        Self {
            inline: [(); N].map(|_| T::default()),
            len: 0,
            heap: Vec::new(),
        }
    }
}

impl<T: Default + core::fmt::Debug, const N: usize> core::fmt::Debug for PoolVec<T, N> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        core::fmt::Debug::fmt(self.as_slice(), f)
    }
}

impl<T: Default, const N: usize> PoolVec<T, N> {
    /// Build a store from existing elements: inline when they fit, heap otherwise.
    pub(crate) fn from_vec(items: Vec<T>) -> Self {
        let len = items.len();
        let mut out = Self::default();
        if len > N || out.heap_mode() {
            out.heap = items;
        } else {
            for (slot, value) in out.inline.iter_mut().zip(items) {
                *slot = value;
            }
        }
        out.len = len;
        out
    }

    pub(crate) fn clear(&mut self) {
        if self.heap_mode() {
            self.heap.clear();
        } else {
            self.drop_inline(self.len, 0);
        }
        self.len = 0;
    }

    // Inactive owning slots must be empty. Non-owning metadata can simply be
    // overwritten on the next grow, without new default writes on every clear.
    fn drop_inline(&mut self, old_len: usize, new_len: usize) {
        if core::mem::needs_drop::<T>() {
            for slot in &mut self.inline[new_len..old_len] {
                *slot = T::default();
            }
        }
    }

    // Every caller reserves the complete destination before moving an owner.
    fn move_inline_to(&mut self, mut heap: Vec<T>) {
        for slot in &mut self.inline[..self.len] {
            heap.push(core::mem::take(slot));
        }
        self.heap = heap;
    }

    /// Whether the store has spilled to the heap (and keeps its capacity across clears).
    #[inline]
    fn heap_mode(&self) -> bool {
        self.heap.capacity() > 0 || (N == 0 && self.len > 0)
    }

    #[inline]
    pub(crate) fn len(&self) -> usize {
        self.len
    }

    #[inline]
    pub(crate) fn as_mut_slice(&mut self) -> &mut [T] {
        if self.heap_mode() {
            &mut self.heap
        } else {
            &mut self.inline[..self.len]
        }
    }

    pub(crate) fn push(&mut self, value: T) {
        let len = self.len;
        let next = len.checked_add(1).expect("PoolVec capacity overflow");
        if !self.heap_mode() && len == N {
            // Like Vec::push this fallback is infallible; production callers use
            // try_reserve first. Allocation completes before any inline move.
            self.move_inline_to(Vec::with_capacity(next));
        }
        if self.heap_mode() {
            self.heap.push(value);
        } else {
            self.inline[len] = value;
        }
        self.len = next;
    }

    pub(crate) fn extend(&mut self, iter: impl IntoIterator<Item = T>) {
        for value in iter {
            self.push(value);
        }
    }

    pub(crate) fn extend_from_slice(&mut self, slice: &[T])
    where
        T: Copy,
    {
        if slice.is_empty() {
            return;
        }
        let next = self.len.checked_add(slice.len()).expect("PoolVec capacity overflow");
        if !self.heap_mode() && next <= N {
            self.inline[self.len..next].copy_from_slice(slice);
            self.len = next;
            return;
        }
        if !self.heap_mode() {
            self.move_inline_to(Vec::with_capacity(next));
        }
        self.heap.extend_from_slice(slice);
        self.len = next;
    }

    pub(crate) fn truncate(&mut self, count: usize) {
        if count < self.len {
            if self.heap_mode() {
                self.heap.truncate(count);
            } else {
                self.drop_inline(self.len, count);
            }
            self.len = count;
        }
    }

    #[inline]
    pub(crate) fn as_slice(&self) -> &[T] {
        if self.heap_mode() {
            &self.heap
        } else {
            &self.inline[..self.len]
        }
    }

    /// Total element capacity, inline slots included.
    #[cfg(test)]
    pub(crate) fn capacity(&self) -> usize {
        if self.heap_mode() { self.heap.capacity() } else { N }
    }

    /// Heap capacity only, in bytes: inline storage belongs to the parent struct.
    pub(crate) fn capacity_bytes(&self) -> u64 {
        self.heap.capacity() as u64 * size_of::<T>() as u64
    }

    #[cfg(test)]
    pub(crate) fn inactive_inline(&self) -> &[T] {
        let start = if self.heap_mode() { 0 } else { self.len };
        &self.inline[start..]
    }

    /// Drop the heap buffer, returning the bytes freed.
    pub(crate) fn release(&mut self) -> u64 {
        let bytes = self.capacity_bytes();
        self.clear();
        self.heap = Vec::new();
        bytes
    }

    /// Make room for `additional` more elements, preserving all owners on refusal.
    pub(crate) fn try_reserve(&mut self, additional: usize) -> Result<(), TryReserveError> {
        let required = self.len.checked_add(additional).ok_or_else(reserve_overflow)?;
        if self.heap_mode() {
            return self.heap.try_reserve(additional);
        }
        if required <= N {
            return Ok(());
        }
        let mut heap = Vec::new();
        heap.try_reserve(required)?;
        self.move_inline_to(heap);
        Ok(())
    }

    pub(crate) fn try_reserve_exact(&mut self, additional: usize) -> Result<(), TryReserveError> {
        let required = self.len.checked_add(additional).ok_or_else(reserve_overflow)?;
        if self.heap_mode() {
            return self.heap.try_reserve_exact(additional);
        }
        if required <= N {
            return Ok(());
        }
        let mut heap = Vec::new();
        heap.try_reserve_exact(required)?;
        self.move_inline_to(heap);
        Ok(())
    }

    pub(crate) fn resize(&mut self, count: usize, value: T)
    where
        T: Clone,
    {
        self.resize_with(count, || value.clone());
    }

    pub(crate) fn resize_with(&mut self, count: usize, mut f: impl FnMut() -> T) {
        if !self.heap_mode() && count <= N {
            if count > self.len {
                for slot in &mut self.inline[self.len..count] {
                    *slot = f();
                }
            } else {
                self.drop_inline(self.len, count);
            }
            self.len = count;
            return;
        }
        if !self.heap_mode() {
            self.move_inline_to(Vec::with_capacity(count.max(self.len)));
        }
        self.heap.resize_with(count, &mut f);
        self.len = count;
    }
}

impl<T: Clone + Default, const N: usize> Clone for PoolVec<T, N> {
    fn clone(&self) -> Self {
        if self.heap_mode() {
            Self {
                inline: [(); N].map(|_| T::default()),
                len: self.len,
                heap: self.heap.clone(),
            }
        } else {
            let mut inline = [(); N].map(|_| T::default());
            for (slot, value) in inline[..self.len].iter_mut().zip(&self.inline[..self.len]) {
                *slot = value.clone();
            }
            Self {
                inline,
                len: self.len,
                heap: Vec::new(),
            }
        }
    }
}

impl<'a, T: Default, const N: usize> IntoIterator for &'a PoolVec<T, N> {
    type Item = &'a T;
    type IntoIter = core::slice::Iter<'a, T>;
    fn into_iter(self) -> Self::IntoIter {
        self.as_slice().iter()
    }
}

impl<'a, T: Default, const N: usize> IntoIterator for &'a mut PoolVec<T, N> {
    type Item = &'a mut T;
    type IntoIter = core::slice::IterMut<'a, T>;
    fn into_iter(self) -> Self::IntoIter {
        self.as_mut_slice().iter_mut()
    }
}

impl<T: Default, const N: usize> core::ops::Deref for PoolVec<T, N> {
    type Target = [T];
    #[inline]
    fn deref(&self) -> &[T] {
        self.as_slice()
    }
}

impl<T: Default, const N: usize> core::ops::DerefMut for PoolVec<T, N> {
    #[inline]
    fn deref_mut(&mut self) -> &mut [T] {
        self.as_mut_slice()
    }
}

impl<T: Default, const N: usize> core::ops::Index<usize> for PoolVec<T, N> {
    type Output = T;
    #[inline]
    fn index(&self, index: usize) -> &T {
        &self.as_slice()[index]
    }
}

impl<T: Default, const N: usize> core::ops::IndexMut<usize> for PoolVec<T, N> {
    #[inline]
    fn index_mut(&mut self, index: usize) -> &mut T {
        &mut self.deref_mut()[index]
    }
}

impl<T: Default, const N: usize> core::ops::Index<core::ops::RangeFull> for PoolVec<T, N> {
    type Output = [T];
    #[inline]
    fn index(&self, _: core::ops::RangeFull) -> &[T] {
        self.as_slice()
    }
}

impl<T: Default, const N: usize> core::ops::Index<core::ops::RangeFrom<usize>> for PoolVec<T, N> {
    type Output = [T];
    #[inline]
    fn index(&self, range: core::ops::RangeFrom<usize>) -> &[T] {
        &self.as_slice()[range]
    }
}

impl<T: Default, const N: usize> core::ops::Index<core::ops::RangeTo<usize>> for PoolVec<T, N> {
    type Output = [T];
    #[inline]
    fn index(&self, range: core::ops::RangeTo<usize>) -> &[T] {
        &self.as_slice()[range]
    }
}

impl<T: Default, const N: usize> core::ops::IndexMut<core::ops::RangeTo<usize>> for PoolVec<T, N> {
    #[inline]
    fn index_mut(&mut self, range: core::ops::RangeTo<usize>) -> &mut [T] {
        &mut self.deref_mut()[range]
    }
}

impl<T: Default, const N: usize> core::ops::Index<Range<usize>> for PoolVec<T, N> {
    type Output = [T];
    #[inline]
    fn index(&self, range: Range<usize>) -> &[T] {
        &self.as_slice()[range]
    }
}

impl<T: Default, const N: usize> core::ops::IndexMut<Range<usize>> for PoolVec<T, N> {
    #[inline]
    fn index_mut(&mut self, range: Range<usize>) -> &mut [T] {
        &mut self.deref_mut()[range]
    }
}

fn reserve_overflow() -> TryReserveError {
    Vec::<u8>::new()
        .try_reserve(usize::MAX)
        .expect_err("usize::MAX exceeds Vec byte capacity")
}

// Keep four initial segment/chunk slots for every inline code-block.
const INLINE_CODE_BLOCKS: usize = 48;

pub(crate) type CompPool = PoolVec<TileComp, 4>;
pub(crate) type ResPool = PoolVec<Resolution, 24>;
pub(crate) type BandPool = PoolVec<Band, 48>;
pub(crate) type PrecinctPool = PoolVec<Precinct, 48>;
pub(crate) type CblkPool = PoolVec<CodeBlock, INLINE_CODE_BLOCKS>;
pub(crate) type NodePool = PoolVec<TagNode, 96>;
pub(crate) type SegPool = PoolVec<Segment, { 4 * INLINE_CODE_BLOCKS }>;
pub(crate) type ChunkPool = PoolVec<Range<usize>, { 4 * INLINE_CODE_BLOCKS }>;
pub(crate) type SamplePool = PoolVec<i32, 16>;
/// One decoded image component's plane: tiny inline footprint so direct decodes skip 1 KiB clears.
pub(crate) type PlanePool = PoolVec<i32, 16>;

#[derive(Debug, Default)]
pub(crate) struct TilePool {
    pub(crate) comps: CompPool,
    pub(crate) res: ResPool,
    pub(crate) bands: BandPool,
    pub(crate) precincts: PrecinctPool,
    pub(crate) cblks: CblkPool,
    pub(crate) nodes: NodePool,
    pub(crate) segs: SegPool,
    pub(crate) chunks: ChunkPool,
    pub(crate) samples: SamplePool,
}

impl TilePool {
    /// Drop every element but keep the reserved capacity for the next decode.
    pub(crate) fn clear(&mut self) {
        self.comps.clear();
        self.res.clear();
        self.bands.clear();
        self.precincts.clear();
        self.cblks.clear();
        self.nodes.clear();
        self.segs.clear();
        self.chunks.clear();
        self.samples.clear();
    }
}

#[derive(Debug, Default)]
pub(crate) struct Tile {
    pub(crate) rect: Rect,
    pub(crate) pool: TilePool,
    /// The tile's components in the pool's `comps`.
    pub(crate) comps: Range<u32>,
}

impl Tile {
    pub(crate) fn comps(&self) -> &[TileComp] {
        &self.pool.comps[idx(self.comps.clone())]
    }

    pub(crate) fn configure(
        &mut self,
        main: &MainHeader,
        index: u32,
        params: &[TileComponentParams<'_>],
        reduce: u32,
        budget: &mut WorkBudget,
    ) -> Result<(), Error> {
        let bounds = geometry::tile_rect(main, index);
        if bounds.x1 > i32::MAX.unsigned_abs() || bounds.width() == 0 {
            return Err(unsupported("Tile X coordinates are not supported\n"));
        }
        if bounds.y1 > i32::MAX.unsigned_abs() || bounds.height() == 0 {
            return Err(unsupported("Tile Y coordinates are not supported\n"));
        }
        if params.iter().any(|p| p.style.cblksty & HT_BLOCK != 0) {
            return Err(unsupported("HT code-blocks (JPEG 2000 Part 15) are not supported\n"));
        }
        self.rect = bounds;
        budget.array(CType::TileComp, main.comps.len())?;
        let pool = &mut self.pool;
        pool.clear();
        self.comps = append(&mut pool.comps, main.comps.len())?;
        let comps = self.comps.clone();
        for (index, (&sampling, settings)) in main.comps.iter().zip(params).enumerate() {
            let context = CompContext {
                sampling,
                bounds,
                params: settings,
            };
            configure_component(pool, comps.clone(), index, &context, reduce, budget)?;
        }
        // Reserve each code-block's initial segment and chunk capacity (four slots, as the
        // per-block Vecs started with) in one allocation, so packet reading rarely grows the
        // pools. Huge block grids keep amortized growth instead of one large up-front reserve.
        let initial = (4 * pool.cblks.len()).min(1 << 16);
        pool.segs.try_reserve(initial).map_err(|_| no_memory())?;
        pool.chunks.try_reserve(initial).map_err(|_| no_memory())?;
        Ok(())
    }
}

/// Append `count` default elements to a pool array and return their range.
pub(crate) fn append<T: Clone + Default, const N: usize>(
    storage: &mut PoolVec<T, N>,
    count: usize,
) -> Result<Range<u32>, Error> {
    let start = storage.len();
    if count != 0 {
        storage.try_reserve(count).map_err(|_| no_memory())?;
        storage.resize_with(start + count, T::default);
    }
    let end = start + count;
    let start = u32::try_from(start).map_err(|_| no_memory())?;
    let end = u32::try_from(end).map_err(|_| no_memory())?;
    Ok(start..end)
}

/// Append `count` zeroed samples to the sample pool and return their range (in `i32` units).
pub(crate) fn append_samples(storage: &mut SamplePool, count: usize) -> Result<Range<usize>, Error> {
    let start = storage.len();
    if count != 0 {
        storage.try_reserve(count).map_err(|_| no_memory())?;
        storage.resize(start + count, 0);
    }
    let end = start + count;
    Ok(start..end)
}

/// A `Range<u32>` pool range as a slice index.
pub(crate) fn idx(range: Range<u32>) -> Range<usize> {
    range.start as usize..range.end as usize
}

pub(crate) fn too_few_resolutions(index: usize, reduce: u32, resolutions: u32) -> Error {
    Error::new(
        ErrorKind::Limit,
        format!(
            "Error decoding component {index}.\nThe number of resolutions to remove ({reduce}) is greater or equal \
             than the number of resolutions of this component ({resolutions})\nModify the cp_reduce parameter.\n\n"
        ),
    )
}

/// Per-component header inputs of `configure_component`.
struct CompContext<'a> {
    sampling: SizComponent,
    bounds: Rect,
    params: &'a TileComponentParams<'a>,
}

fn configure_component(
    pool: &mut TilePool,
    comps: Range<u32>,
    index: usize,
    context: &CompContext<'_>,
    reduce: u32,
    budget: &mut WorkBudget,
) -> Result<(), Error> {
    let CompContext {
        sampling,
        bounds,
        params,
    } = *context;
    let count = u32::from(params.style.numresolutions);
    if count <= reduce {
        return Err(too_few_resolutions(index, reduce, count));
    }
    let comp = comps.start as usize + index;
    pool.comps[comp].dx = u32::from(sampling.dx);
    pool.comps[comp].dy = u32::from(sampling.dy);
    pool.comps[comp].rect = geometry::component_rect(bounds, sampling);
    pool.comps[comp].cblksty = params.style.cblksty;
    pool.comps[comp].minimum_num_resolutions = count - reduce;
    pool.comps[comp].reversible = params.style.qmfbid == 1;
    pool.comps[comp].roishift = params.roishift;
    pool.comps[comp].samples = 0..0;
    budget.array(CType::Resolution, count as usize)?;
    let res = append(&mut pool.res, count as usize)?;
    pool.comps[comp].res = res.clone();
    let res_context = ResContext {
        component: pool.comps[comp].rect,
        precision: u32::from(sampling.prec),
        params,
    };
    for resno in 0..count {
        res_context.configure_resolution(
            pool,
            res.start as usize + resno as usize,
            resno,
            count - 1 - resno,
            budget,
        )?;
    }
    Ok(())
}

struct ResContext<'a> {
    component: Rect,
    precision: u32,
    params: &'a TileComponentParams<'a>,
}

impl ResContext<'_> {
    fn configure_resolution(
        &self,
        pool: &mut TilePool,
        res_index: usize,
        resno: u32,
        down: u32,
        budget: &mut WorkBudget,
    ) -> Result<(), Error> {
        let rect = band_bounds(self.component, down, 0);
        let precincts = self.params.style.precincts[resno as usize];
        let px = u32::from(precincts & 15);
        let py = u32::from(precincts >> 4);
        let gx = GridAxis::new(rect.x0, rect.x1, px)?;
        let gy = GridAxis::new(rect.y0, rect.y1, py)?;
        let count = from_count(
            gx.count(),
            gy.count(),
            OPJ_PRECINCT_BYTES,
            "Size of tile data exceeds system limits\n",
        )?;
        pool.res[res_index].rect = rect;
        pool.res[res_index].pdx = px;
        pool.res[res_index].pdy = py;
        pool.res[res_index].pw = gx.count();
        pool.res[res_index].ph = gy.count();

        let base = resno == 0;
        let band_count = if base { 1_u32 } else { 3 };
        let precinct_grid = if base { [gx, gy] } else { [gx.halve(), gy.halve()] };
        let block_exp = [
            u32::from(self.params.style.cblkw).min(precinct_grid[0].exp),
            u32::from(self.params.style.cblkh).min(precinct_grid[1].exp),
        ];
        let bands = append(&mut pool.bands, band_count as usize)?;
        pool.res[res_index].bands = bands.clone();
        for index in 0..band_count {
            let band_index = bands.start as usize + index as usize;
            let bandno = if base { 0 } else { index + 1 };
            let bounds = band_bounds(self.component, down, bandno);
            let step_index = if base { 0 } else { 3 * resno - 2 + index };
            let (exponent, mantissa) = self.params.quant.step(step_index);
            let gain = if self.params.style.qmfbid == 1 {
                [0, 1, 1, 2][bandno as usize]
            } else {
                0
            };
            pool.bands[band_index].rect = bounds;
            pool.bands[band_index].bandno = bandno;
            pool.bands[band_index].numbps = exponent.cast_signed() + i32::from(self.params.quant.numgbits) - 1;
            pool.bands[band_index].stepsize = step_size(self.precision + gain, exponent, mantissa);
            budget.array(CType::Precinct, count)?;
            let precincts = append(&mut pool.precincts, count)?;
            pool.bands[band_index].precincts = precincts.clone();
            if count == 1 {
                // The common single-precinct band: one grid cell, no iterator.
                let bounds = grid_cell(precinct_grid, 0, 0).clipped_to(bounds);
                configure_precinct(pool, precincts.start as usize, bounds, block_exp, budget)?;
            } else {
                for (cell, precinct_index) in
                    grid_cells(precinct_grid, gx.count(), gy.count()).zip(precincts.start as usize..)
                {
                    let bounds = cell.clipped_to(bounds);
                    configure_precinct(pool, precinct_index, bounds, block_exp, budget)?;
                }
            }
        }
        Ok(())
    }
}

fn configure_precinct(
    pool: &mut TilePool,
    precinct_index: usize,
    bounds: Rect,
    block_exp: [u32; 2],
    budget: &mut WorkBudget,
) -> Result<(), Error> {
    let gx = GridAxis::new(bounds.x0, bounds.x1, block_exp[0])?;
    let gy = GridAxis::new(bounds.y0, bounds.y1, block_exp[1])?;
    let cw = gx.grid_count();
    let ch = gy.grid_count();
    let count = from_count(
        cw,
        ch,
        OPJ_BLOCK_BYTES,
        "Size of code block data exceeds system limits\n",
    )?;
    let nodes = TagTree::node_count(cw, ch)?;
    {
        let precinct = &mut pool.precincts[precinct_index];
        precinct.rect = bounds;
        precinct.cw = cw;
        precinct.ch = ch;
        budget.array(CType::TagNode, nodes)?;
        precinct.incl.configure(cw, ch, nodes, &mut pool.nodes)?;
        budget.array(CType::TagNode, nodes)?;
        precinct.imsb.configure(cw, ch, nodes, &mut pool.nodes)?;
    }

    budget.array(CType::CodeBlock, count)?;
    let cblks = append(&mut pool.cblks, count)?;
    pool.precincts[precinct_index].cblks = cblks.clone();
    if count == 1 {
        // The common single-code-block precinct: one grid cell, no iterator.
        pool.cblks[cblks.start as usize].reset(grid_cell([gx, gy], 0, 0).clipped_to(bounds));
    } else {
        for (cell, block) in grid_cells([gx, gy], cw, ch).zip(&mut pool.cblks[idx(cblks.clone())]) {
            block.reset(cell.clipped_to(bounds));
        }
    }
    Ok(())
}

#[derive(Clone, Copy)]
struct GridAxis {
    start: u32,
    end: u32,
    exp: u32,
    empty: bool,
}

impl GridAxis {
    fn new(start: u32, end: u32, exp: u32) -> Result<Self, Error> {
        let bottom = ceil_div_pow2(end, exp) << exp;
        if bottom > i32::MAX.unsigned_abs() {
            return Err(unsupported("Integer overflow\n"));
        }
        Ok(Self {
            start: (start >> exp) << exp,
            end: bottom,
            exp,
            empty: start == end,
        })
    }

    const fn halve(self) -> Self {
        Self {
            start: self.start >> 1,
            end: self.end >> 1,
            exp: self.exp - 1,
            empty: self.empty,
        }
    }

    const fn grid_count(self) -> u32 {
        (self.end - self.start) >> self.exp
    }

    const fn count(self) -> u32 {
        if self.empty { 0 } else { self.grid_count() }
    }
}

fn grid_cell([gx, gy]: [GridAxis; 2], column: u32, row: u32) -> Rect {
    let x0 = gx.start + (column << gx.exp);
    let y0 = gy.start + (row << gy.exp);
    Rect {
        x0,
        y0,
        x1: x0 + (1 << gx.exp),
        y1: y0 + (1 << gy.exp),
    }
}

fn grid_cells(grid: [GridAxis; 2], columns: u32, rows: u32) -> impl Iterator<Item = Rect> {
    (0..rows).flat_map(move |row| (0..columns).map(move |column| grid_cell(grid, column, row)))
}

fn band_bounds(rect: Rect, down: u32, bandno: u32) -> Rect {
    let axis = |coordinate: u32, high: u32| {
        if bandno == 0 {
            ceil_div_pow2(coordinate, down)
        } else {
            let divisor = 1_i64 << (down + 1);
            let offset = i64::from(high) << down;
            let bound = (i64::from(coordinate) - offset + divisor - 1) >> (down + 1);
            u32::try_from(bound).expect("a subband bound is nonnegative")
        }
    };
    let x = bandno & 1;
    let y = bandno >> 1;
    Rect {
        x0: axis(rect.x0, x),
        y0: axis(rect.y0, y),
        x1: axis(rect.x1, x),
        y1: axis(rect.y1, y),
    }
}

#[allow(
    clippy::cast_possible_truncation,
    reason = "the stepsize is rounded to f32 as in C++"
)]
fn step_size(precision: u32, exponent: u32, mantissa: u32) -> f32 {
    let power = u64::from(1023 + precision - exponent);
    ((1.0 + f64::from(mantissa) / 2048.0) * f64::from_bits(power << 52)) as f32
}

fn from_count(width: u32, height: u32, memory: u32, message: &'static str) -> Result<usize, Error> {
    let count = u64::from(width) * u64::from(height);
    if count > u64::from(u32::MAX / memory) {
        return Err(Error::new(ErrorKind::Limit, message));
    }
    usize::try_from(count).map_err(|_| Error::new(ErrorKind::Limit, message))
}

pub(crate) fn resize<T: Default>(items: &mut Vec<T>, count: usize) -> Result<(), Error> {
    if let Some(additional) = count.checked_sub(items.len()) {
        items.try_reserve_exact(additional).map_err(|_| no_memory())?;
    }
    items.resize_with(count, T::default);
    Ok(())
}

/// `resize` for a `PoolVec`: inline slots need no reservation, heap growth maps to `no_memory`.
pub(crate) fn resize_pool<T: Clone + Default, const N: usize>(
    items: &mut PoolVec<T, N>,
    count: usize,
) -> Result<(), Error> {
    if let Some(additional) = count.checked_sub(items.len()) {
        items.try_reserve_exact(additional).map_err(|_| no_memory())?;
    }
    items.resize_with(count, T::default);
    Ok(())
}

fn unsupported(message: &'static str) -> Error {
    Error::new(ErrorKind::Unsupported, message)
}

fn no_memory() -> Error {
    Error::static_message(ErrorKind::NoMemory, "Not enough memory to decode\n")
}

#[cfg(test)]
mod pool_vec_tests {
    use super::*;
    use std::{cell::Cell, rc::Rc};

    #[derive(Debug, Default)]
    struct Counts {
        drops: Cell<usize>,
        clones: Cell<usize>,
    }
    #[derive(Debug, Default)]
    struct Owned {
        bytes: Vec<u8>,
        counts: Option<Rc<Counts>>,
    }
    impl Owned {
        fn new(value: u8, counts: &Rc<Counts>) -> Self {
            Self {
                bytes: vec![value; 17],
                counts: Some(Rc::clone(counts)),
            }
        }
    }
    impl Clone for Owned {
        fn clone(&self) -> Self {
            if let Some(counts) = &self.counts {
                counts.clones.set(counts.clones.get() + 1);
            }
            Self {
                bytes: self.bytes.clone(),
                counts: self.counts.clone(),
            }
        }
    }
    impl Drop for Owned {
        fn drop(&mut self) {
            if let Some(counts) = &self.counts {
                counts.drops.set(counts.drops.get() + 1);
            }
        }
    }

    #[test]
    fn owning_elements_move_and_drop_across_all_storage_transitions() {
        let counts = Rc::new(Counts::default());
        let a = Owned::new(1, &counts);
        let b = Owned::new(2, &counts);
        let pointers = [a.bytes.as_ptr(), b.bytes.as_ptr()];
        let mut inline = PoolVec::<Owned, 2>::from_vec(vec![a, b]);
        assert_eq!(counts.clones.get(), 0);
        assert_eq!([inline[0].bytes.as_ptr(), inline[1].bytes.as_ptr()], pointers);
        inline.try_reserve(0).unwrap();
        inline.try_reserve_exact(0).unwrap();
        assert!(inline.try_reserve(usize::MAX).is_err());
        assert!(inline.try_reserve_exact(usize::MAX).is_err());
        assert_eq!(inline.len(), 2);
        assert_eq!([inline[0].bytes.as_ptr(), inline[1].bytes.as_ptr()], pointers);
        assert_eq!(counts.drops.get(), 0);
        inline.try_reserve_exact(1).unwrap();
        assert!(inline.heap_mode());
        assert_eq!([inline[0].bytes.as_ptr(), inline[1].bytes.as_ptr()], pointers);
        assert!(inline.inactive_inline().iter().all(|item| item.counts.is_none()));
        assert_eq!(counts.clones.get(), 0);
        inline.push(Owned::new(3, &counts));
        inline.truncate(1);
        assert_eq!(counts.drops.get(), 2);
        let clone = inline.clone();
        assert_eq!(counts.clones.get(), 1);
        drop(clone);
        assert_eq!(counts.drops.get(), 3);
        let heap_bytes = inline.capacity_bytes();
        assert!(heap_bytes > 0);
        assert_eq!(inline.release(), heap_bytes);
        assert_eq!(counts.drops.get(), 4);
        assert_eq!(inline.len(), 0);
        assert_eq!(inline.capacity_bytes(), 0);

        let counts = Rc::new(Counts::default());
        let mut items = PoolVec::<Owned, 3>::from_vec(vec![Owned::new(4, &counts), Owned::new(5, &counts)]);
        items.resize_with(1, Owned::default);
        assert_eq!(counts.drops.get(), 1);
        assert!(items.inactive_inline().iter().all(|item| item.counts.is_none()));
        let clone = items.clone();
        assert_eq!(counts.clones.get(), 1, "only the active owner is cloned");
        drop(clone);
        items.clear();
        assert_eq!(counts.drops.get(), 3);
        assert!(items.inactive_inline().iter().all(|item| item.counts.is_none()));
        items.push(Owned::new(6, &counts));
        assert_eq!(items.release(), 0);
        assert_eq!(counts.drops.get(), 4);

        let counts = Rc::new(Counts::default());
        let mut items = PoolVec::<Owned, 1>::from_vec(vec![Owned::new(7, &counts), Owned::new(8, &counts)]);
        assert!(items.heap_mode());
        assert_eq!(counts.clones.get(), 0);
        items.clear();
        assert_eq!(counts.drops.get(), 2);
        assert!(
            items.capacity_bytes() > 0,
            "clear retains only the empty backing allocation"
        );
        items.release();
        assert!(items.inactive_inline().iter().all(|item| item.counts.is_none()));

        let counts = Rc::new(Counts::default());
        let mut items = PoolVec::<Owned, 1>::from_vec(vec![Owned::new(9, &counts)]);
        let pointer = items[0].bytes.as_ptr();
        items.resize_with(3, || Owned::new(10, &counts));
        assert_eq!(items[0].bytes.as_ptr(), pointer);
        assert_eq!(counts.clones.get(), 0);
        assert!(items.inactive_inline().iter().all(|item| item.counts.is_none()));
        items.release();
        assert_eq!(counts.drops.get(), 3);
    }
}
