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
#[derive(Debug, Clone, Copy)]
pub(crate) struct TagNode {
    pub(crate) value: i32,
    pub(crate) low: i32,
}

impl Default for TagNode {
    fn default() -> Self {
        Self::UNSET
    }
}

impl TagNode {
    // OpenJPEG's sentinel also bounds how far an unterminated tag code is read.
    pub(crate) const MAX_VALUE: i32 = 999;
    pub(crate) const UNSET: Self = Self {
        value: Self::MAX_VALUE,
        low: 0,
    };

    pub(crate) fn decode(&mut self, bio: &mut crate::t2::Bio<'_>, inherited_low: i32, threshold: i32) -> i32 {
        let mut low = inherited_low.max(self.low);
        while low < threshold && low < self.value {
            if bio.bit() != 0 {
                self.value = low;
                break;
            }
            low += 1;
        }
        self.low = low;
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
/// pool element type is `Clone + Default`. Only the heap part counts as retained capacity.
pub(crate) struct PoolVec<T: Clone + Default, const N: usize> {
    inline: [T; N],
    len: usize,
    heap: Vec<T>,
}

impl<T: Clone + Default, const N: usize> Default for PoolVec<T, N> {
    fn default() -> Self {
        Self {
            inline: [(); N].map(|_| T::default()),
            len: 0,
            heap: Vec::new(),
        }
    }
}

impl<T: Clone + Default + core::fmt::Debug, const N: usize> core::fmt::Debug for PoolVec<T, N> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        core::fmt::Debug::fmt(self.as_slice(), f)
    }
}

impl<T: Clone + Default, const N: usize> PoolVec<T, N> {
    /// Build a store from existing elements: inline when they fit, heap otherwise.
    pub(crate) fn from_vec(mut items: Vec<T>) -> Self {
        let len = items.len();
        let mut out = Self::default();
        if len > N {
            out.heap = items;
        } else {
            out.inline[..len].clone_from_slice(&items);
            items.clear();
        }
        out.len = len;
        out
    }

    pub(crate) fn clear(&mut self) {
        self.len = 0;
        // Keep the heap capacity: a spilled pool stays in heap mode across decodes.
        self.heap.clear();
    }

    /// Whether the store has spilled to the heap (and keeps its capacity across clears).
    fn heap_mode(&self) -> bool {
        self.heap.capacity() > 0
    }

    pub(crate) fn len(&self) -> usize {
        self.len
    }

    pub(crate) fn as_mut_slice(&mut self) -> &mut [T] {
        if self.heap_mode() {
            &mut self.heap
        } else {
            &mut self.inline[..self.len]
        }
    }

    pub(crate) fn push(&mut self, value: T) {
        let len = self.len;
        if !self.heap_mode() && len == N {
            let mut heap = Vec::new();
            heap.extend_from_slice(&self.inline[..len]);
            self.heap = heap;
        }
        if self.heap_mode() {
            self.heap.push(value);
        } else {
            self.inline[len] = value;
        }
        self.len = len + 1;
    }

    pub(crate) fn extend(&mut self, iter: impl IntoIterator<Item = T>) {
        for value in iter {
            self.push(value);
        }
    }

    pub(crate) fn truncate(&mut self, count: usize) {
        if count < self.len {
            self.len = count;
            if self.heap_mode() {
                self.heap.truncate(count);
            }
        }
    }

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

    /// Drop the heap buffer, returning the bytes freed.
    pub(crate) fn release(&mut self) -> u64 {
        let bytes = self.capacity_bytes();
        self.heap = Vec::new();
        self.len = 0;
        bytes
    }

    /// Make room for `additional` more elements.
    pub(crate) fn try_reserve(&mut self, additional: usize) -> Result<(), TryReserveError> {
        if !self.heap_mode() && self.len + additional <= N {
            return Ok(());
        }
        if !self.heap_mode() {
            let mut heap = Vec::new();
            heap.try_reserve(self.len + additional)?;
            heap.extend_from_slice(&self.inline[..self.len]);
            self.heap = heap;
        }
        self.heap.try_reserve(additional)
    }

    pub(crate) fn try_reserve_exact(&mut self, additional: usize) -> Result<(), TryReserveError> {
        if !self.heap_mode() && self.len + additional <= N {
            return Ok(());
        }
        if !self.heap_mode() {
            let mut heap = Vec::new();
            heap.try_reserve_exact(self.len + additional)?;
            heap.extend_from_slice(&self.inline[..self.len]);
            self.heap = heap;
        }
        self.heap.try_reserve_exact(additional)
    }

    pub(crate) fn resize(&mut self, count: usize, value: T) {
        self.resize_with(count, || value.clone());
    }

    pub(crate) fn resize_with(&mut self, count: usize, mut f: impl FnMut() -> T) {
        if !self.heap_mode() && count <= N {
            if count > self.len {
                for slot in &mut self.inline[self.len..count] {
                    *slot = f();
                }
            }
            self.len = count;
            return;
        }
        if !self.heap_mode() {
            let mut heap = Vec::with_capacity(count.max(self.len));
            heap.extend_from_slice(&self.inline[..self.len]);
            self.heap = heap;
        }
        self.heap.resize_with(count, &mut f);
        self.len = count;
    }
}

impl<T: Clone + Default, const N: usize> Clone for PoolVec<T, N> {
    fn clone(&self) -> Self {
        Self {
            inline: self.inline.clone(),
            len: self.len,
            heap: self.heap.clone(),
        }
    }
}

impl<'a, T: Clone + Default, const N: usize> IntoIterator for &'a PoolVec<T, N> {
    type Item = &'a T;
    type IntoIter = core::slice::Iter<'a, T>;
    fn into_iter(self) -> Self::IntoIter {
        self.as_slice().iter()
    }
}

impl<'a, T: Clone + Default, const N: usize> IntoIterator for &'a mut PoolVec<T, N> {
    type Item = &'a mut T;
    type IntoIter = core::slice::IterMut<'a, T>;
    fn into_iter(self) -> Self::IntoIter {
        self.as_mut_slice().iter_mut()
    }
}

impl<T: Clone + Default, const N: usize> core::ops::Deref for PoolVec<T, N> {
    type Target = [T];
    fn deref(&self) -> &[T] {
        self.as_slice()
    }
}

impl<T: Clone + Default, const N: usize> core::ops::DerefMut for PoolVec<T, N> {
    fn deref_mut(&mut self) -> &mut [T] {
        if self.heap_mode() {
            &mut self.heap
        } else {
            &mut self.inline[..self.len]
        }
    }
}

impl<T: Clone + Default, const N: usize> core::ops::Index<usize> for PoolVec<T, N> {
    type Output = T;
    fn index(&self, index: usize) -> &T {
        &self.as_slice()[index]
    }
}

impl<T: Clone + Default, const N: usize> core::ops::IndexMut<usize> for PoolVec<T, N> {
    fn index_mut(&mut self, index: usize) -> &mut T {
        &mut self.deref_mut()[index]
    }
}

impl<T: Clone + Default, const N: usize> core::ops::Index<core::ops::RangeFull> for PoolVec<T, N> {
    type Output = [T];
    fn index(&self, _: core::ops::RangeFull) -> &[T] {
        self.as_slice()
    }
}

impl<T: Clone + Default, const N: usize> core::ops::Index<core::ops::RangeFrom<usize>> for PoolVec<T, N> {
    type Output = [T];
    fn index(&self, range: core::ops::RangeFrom<usize>) -> &[T] {
        &self.as_slice()[range]
    }
}

impl<T: Clone + Default, const N: usize> core::ops::Index<core::ops::RangeTo<usize>> for PoolVec<T, N> {
    type Output = [T];
    fn index(&self, range: core::ops::RangeTo<usize>) -> &[T] {
        &self.as_slice()[range]
    }
}

impl<T: Clone + Default, const N: usize> core::ops::Index<Range<usize>> for PoolVec<T, N> {
    type Output = [T];
    fn index(&self, range: Range<usize>) -> &[T] {
        &self.as_slice()[range]
    }
}

impl<T: Clone + Default, const N: usize> core::ops::IndexMut<Range<usize>> for PoolVec<T, N> {
    fn index_mut(&mut self, range: Range<usize>) -> &mut [T] {
        &mut self.deref_mut()[range]
    }
}

pub(crate) type CompPool = PoolVec<TileComp, 8>;
pub(crate) type ResPool = PoolVec<Resolution, 32>;
pub(crate) type BandPool = PoolVec<Band, 64>;
pub(crate) type PrecinctPool = PoolVec<Precinct, 64>;
pub(crate) type CblkPool = PoolVec<CodeBlock, 64>;
pub(crate) type NodePool = PoolVec<TagNode, 128>;
pub(crate) type SegPool = PoolVec<Segment, 256>;
pub(crate) type ChunkPool = PoolVec<Range<usize>, 256>;
pub(crate) type SamplePool = PoolVec<i32, 64>;
/// One decoded image component's plane: inline up to 16x16 so small decodes never allocate.
pub(crate) type PlanePool = PoolVec<i32, 256>;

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
