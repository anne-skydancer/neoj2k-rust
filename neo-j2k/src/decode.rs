// SPDX-License-Identifier: BSD-2-Clause
// Copyright (c) 2026, Anne Skydancer (neo-j2k)

//! The native memory decoder's tile walk and output assembly.

mod blocks;
mod output;
mod walk;

pub(crate) use output::validate as validate_targets;
pub use output::{DecodeTarget, I32Plane, OutputPlane, SampleType};

use crate::error::Diagnostics;
use crate::executor::{Executor, Jobs};
use crate::geometry::{self, Rect, ceil_div_pow2};
use crate::header::{
    MainHeader,
    tile::{TileComponentParams, TileOverrides, resolve_tile, resolve_tile_component},
};
use crate::mem::{CType, HeaderLedger, WorkBudget, capacity_bytes};
use crate::t1;
use crate::t2::{self, PacketInput};
use crate::tile::{Resolution, Tile, TileComp, TilePool, append_samples, idx, resize, resize_pool};
use crate::{ComponentInfo, Error, ErrorKind, Limits, dwt, mct};
use core::ops::Range;
use walk::{Pages, Walk, data_error, need_data};

use std::fmt;

// Let the Miri integration test exercise the same job paths on a tiny image.
const TILE_SAMPLE_FLOOR: u64 = if cfg!(miri) { 1 } else { 1 << 18 };
const DENSE_TILE_SAMPLE_FLOOR: u64 = if cfg!(miri) { 1 } else { 1 << 14 };
const DENSE_TILE_BYTE_FLOOR: usize = if cfg!(miri) { 1 } else { 16 * 1024 };
const OUTPUT_SAMPLE_FLOOR: usize = if cfg!(miri) { 1 } else { 1 << 16 };
const CLEAR_BYTE_FLOOR: usize = if cfg!(miri) { size_of::<i32>() } else { 1 << 22 };

/// Options for one decode. A zero layer limit decodes every quality layer.
#[derive(Clone, Copy, Default)]
pub struct DecodeParams<'a> {
    pub max_layers: u32,
    /// Reject truncated codestreams. Defaults to `false` for partial texture downloads.
    pub strict: bool,
    /// Original component indices. Supplying a selection disables the colour transform.
    pub components: Option<&'a [u32]>,
    /// How to handle a JP2 palette or channel definitions when decoding every component.
    pub jp2_channels: Jp2Channels,
    /// A scheduler borrowed for independent work on large images.
    pub executor: Option<&'a dyn Executor>,
}

impl fmt::Debug for DecodeParams<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DecodeParams")
            .field("max_layers", &self.max_layers)
            .field("strict", &self.strict)
            .field("components", &self.components)
            .field("jp2_channels", &self.jp2_channels)
            .field("has_executor", &self.executor.is_some())
            .finish()
    }
}

/// How to handle JP2 container metadata that changes the decoded component list.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum Jp2Channels {
    /// Return an unsupported error when the components would change.
    #[default]
    Reject,
    /// Apply palette and channel definitions to the decoder's planar output.
    Apply,
    /// Return the codestream components directly.
    Ignore,
}

/// One decoded component, in row-major order.
#[derive(Clone, Debug, Default)]
pub struct DecodedComponent {
    pub(crate) info: ComponentInfo,
    pub(crate) samples: crate::tile::PlanePool,
    pub(crate) resolution: u32,
    pub(crate) alpha: u16,
}

impl DecodedComponent {
    /// The component's geometry and sample representation.
    #[must_use]
    pub const fn info(&self) -> ComponentInfo {
        self.info
    }

    /// Its decoded samples, in row-major order.
    #[must_use]
    pub fn samples(&self) -> &[i32] {
        &self.samples
    }

    /// The highest resolution reached by the available packets of the last tile.
    #[must_use]
    pub const fn resolution(&self) -> u32 {
        self.resolution
    }

    /// The JP2 channel definition's alpha type, or zero for a colour channel.
    #[must_use]
    pub const fn alpha(&self) -> u16 {
        self.alpha
    }
}

/// The outcome of a decode, borrowed from the reusable decoder.
#[derive(Debug)]
pub struct DecodedImage<'a> {
    /// The decoded planes in the requested component order.
    pub components: &'a [DecodedComponent],
    /// The decoder reached the end of the available bytes before the end of the codestream.
    pub truncated: bool,
}

/// Arena accounting using the C++ decoder's reservation model.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct DecodeStatistics {
    /// Bytes reserved for the validated main header.
    pub header_reserved: u64,
    /// Bytes reserved for tile-part metadata.
    pub tile_reserved: u64,
    /// Bytes reserved for the modeled work arena.
    pub work_reserved: u64,
    /// Highest modeled work-arena use during the decode.
    pub work_high_water: u64,
}

pub(crate) struct Input<'a> {
    pub(crate) data: &'a [u8],
    pub(crate) stream: Option<crate::stream::StreamBounds>,
    pub(crate) header: &'a MainHeader,
    pub(crate) components: &'a [ComponentInfo],
    pub(crate) reduce: u32,
    pub(crate) limits: Limits,
    pub(crate) retain: u64,
}

pub(crate) struct TypedOutput<'targets, 'samples> {
    pub(crate) targets: &'targets mut [I32Plane<'samples>],
    direct: bool,
}

impl<'targets, 'samples> TypedOutput<'targets, 'samples> {
    pub(crate) fn new(targets: &'targets mut [I32Plane<'samples>]) -> Self {
        Self { targets, direct: false }
    }

    pub(crate) fn validate(&self, components: &[ComponentInfo], slots: &[Option<usize>]) -> Result<(), Error> {
        for (index, target) in self.targets.iter().enumerate() {
            let component = target.component as usize;
            if slots.get(component).is_none_or(Option::is_none) {
                return Err(Error::new(
                    ErrorKind::Output,
                    format!("nj2k_decode_memory: plane {index} does not fit the image\n"),
                ));
            }
            let info = components[component];
            if target.samples.len() < sample_count(info.width, info.height)? {
                return Err(Error::new(
                    ErrorKind::Output,
                    "The output plane does not fit its buffer\n",
                ));
            }
        }
        Ok(())
    }
}

#[derive(Debug, Default)]
pub(crate) struct Workspace {
    pub(crate) tile_ledger: HeaderLedger,
    pub(crate) budget: WorkBudget,
    pages: Pages,
    tile: Tile,
    serial: ComponentScratch,
    workers: Vec<WorkerScratch>,
    tier2: t2::Workspace,
    packed: Vec<u8>,
    combined: Vec<u8>,
    image: crate::tile::PoolVec<DecodedComponent, 4>,
    /// Storage taken out of `image` while a whole-image tile is reconstructed directly into
    /// the image planes; moved back afterwards. Retained so warmed decodes allocate nothing.
    taken: crate::tile::PoolVec<Option<crate::tile::PlanePool>, 4>,
    pub(crate) selection: crate::tile::PoolVec<u32, 4>,
    slot: crate::tile::PoolVec<Option<usize>, 4>,
    written: crate::tile::PoolVec<bool, 4>,
    pub(crate) truncated: bool,
    pub(crate) retained_work_bytes: u64,
}

impl Workspace {
    /// Return excess native buffer capacity, keeping the image only when it is borrowed by a caller.
    pub(crate) fn trim_retained(&mut self, limit: u64, keep_image: bool) {
        for worker in &mut self.workers {
            worker.diagnostics.clear();
            worker.result = None;
        }
        let image_bytes = if keep_image {
            0
        } else {
            image_capacity_bytes(&self.image)
        };
        let taken_bytes = taken_capacity_bytes(&self.taken);
        let worker_bytes = capacity_bytes(&self.workers)
            + self
                .workers
                .iter()
                .map(|worker| worker.component.retained_bytes() + worker.diagnostics.retained_bytes())
                .sum::<u64>();
        let mut bytes = image_bytes
            + worker_bytes
            + self.serial.retained_bytes()
            + self.budget.retained_bytes()
            + self.pages.retained_bytes()
            + tile_capacity_bytes(&self.tile)
            + self.tier2.retained_bytes()
            + capacity_bytes(&self.packed)
            + capacity_bytes(&self.combined)
            + taken_bytes
            + self.selection.capacity_bytes()
            + self.slot.capacity_bytes()
            + self.written.capacity_bytes();

        if bytes > limit {
            release_vec(&mut self.combined, &mut bytes);
            release_vec(&mut self.packed, &mut bytes);
        }
        if bytes > limit {
            if !keep_image {
                self.image = crate::tile::PoolVec::default();
                bytes -= image_bytes;
            }
            bytes -= self.tile.pool.samples.release();
            bytes -= taken_bytes;
            self.taken = crate::tile::PoolVec::default();
        }
        if bytes > limit {
            bytes -= self.serial.wavelet.retained_bytes();
            self.serial.wavelet = dwt::Workspace::default();
        }
        if bytes > limit {
            self.workers = Vec::new();
            bytes -= worker_bytes;
        }
        if bytes > limit {
            bytes -= self.serial.tier1.retained_bytes();
            self.serial.tier1 = t1::Scratch::default();
        }
        if bytes > limit {
            self.pages = Pages::default();
            self.tile = Tile::default();
            self.tier2 = t2::Workspace::default();
            self.budget = WorkBudget::default();
            self.tile_ledger = HeaderLedger::default();
            self.selection = crate::tile::PoolVec::default();
            self.slot = crate::tile::PoolVec::default();
            self.written = crate::tile::PoolVec::default();
            self.taken = crate::tile::PoolVec::default();
            bytes = 0;
        }
        self.retained_work_bytes = bytes;
    }

    pub(crate) fn image(&self) -> DecodedImage<'_> {
        DecodedImage {
            components: &self.image,
            truncated: self.truncated,
        }
    }

    pub(crate) fn slots(&self) -> &[Option<usize>] {
        &self.slot
    }

    #[cfg(all(test, feature = "encode"))]
    pub(crate) fn inactive_plane_capacity_bytes(&self) -> u64 {
        self.image
            .inactive_inline()
            .iter()
            .map(|component| component.samples.capacity_bytes())
            .sum::<u64>()
            + self
                .taken
                .inactive_inline()
                .iter()
                .map(|plane| plane.as_ref().map_or(0, |plane| plane.capacity_bytes()))
                .sum::<u64>()
    }

    pub(crate) fn image_mut(&mut self) -> &mut crate::tile::PoolVec<DecodedComponent, 4> {
        &mut self.image
    }

    pub(crate) fn write_targets(&self, sample: SampleType, targets: &mut [DecodeTarget<'_>]) {
        for target in targets {
            if output::write_interleaved(&self.image, &self.slot, sample, target) {
                continue;
            }
            for plane in target.planes {
                if let Some(slot) = self.slot[plane.component as usize] {
                    output::write(&self.image[slot], sample, target.bytes, *plane);
                }
            }
        }
    }

    pub(crate) fn write_i32_targets(&self, output: &mut TypedOutput<'_, '_>) {
        if !output.direct {
            for target in &mut *output.targets {
                let slot = self.slot[target.component as usize].expect("the target component was validated");
                let samples = self.image[slot].samples();
                target.samples[..samples.len()].copy_from_slice(samples);
            }
        }
    }

    pub(crate) fn reset_selection(&mut self, count: usize, selection: Option<&[u32]>) -> Result<(), Error> {
        resize_pool(&mut self.slot, count)?;
        self.selection.clear();
        self.selection
            .try_reserve_exact(selection.map_or(count, <[u32]>::len))
            .map_err(|_| no_memory())?;
        if let Some(indices) = selection {
            self.slot.fill(None);
            for &component in indices {
                let Some(slot) = self.slot.get_mut(component as usize) else {
                    let message = format!("Invalid component index: {component}\n");
                    return Err(Error::new(ErrorKind::Argument, message));
                };
                if slot.is_some() {
                    let message = format!("Component index {component} used several times\n");
                    return Err(Error::new(ErrorKind::Argument, message));
                }
                *slot = Some(self.selection.len());
                self.selection.push(component);
            }
        } else {
            for (component, slot) in (0_u32..).zip(&mut self.slot) {
                *slot = Some(component as usize);
                self.selection.push(component);
            }
        }
        Ok(())
    }

    pub(crate) fn decode(
        &mut self,
        input: Input<'_>,
        params: DecodeParams<'_>,
        mut output: Option<&mut TypedOutput<'_, '_>>,
        diagnostics: &mut Diagnostics,
    ) -> Result<(), Error> {
        let begin = stage_start!();
        let main = input.header;
        // Account for the previous decode's retained working memory before charging this one.
        self.budget.reset(input.retain, input.limits.max_memory);
        self.tile_ledger.reset(input.retain, input.limits.max_memory);
        self.budget.array(CType::OutComp, main.comps.len())?;
        let single = single_tile_image(main);
        self.prepare_image(input.components, single, params.executor)?;
        self.truncated = false;

        let mut walk = Walk::new(
            input.data,
            main,
            &mut self.pages,
            input.limits,
            input.reduce,
            params.strict,
            input.stream,
        );
        let mut ppm = (!main.ppm_data.is_empty()).then_some(main.ppm_data.as_slice());
        let mut decoded = 0;
        stage_stop!(crate::stage::Stage::Begin, begin);
        while let Some(index) = timed!(
            crate::stage::Stage::TileScan,
            walk.next_tile(&mut self.budget, &mut self.tile_ledger, diagnostics)
        )? {
            let mark = self.budget.mark();
            let work = TileDecode {
                header: main,
                reduce: input.reduce,
                limits: input.limits,
                index,
                params,
            };
            let mut target = TileOutput {
                tile: &mut self.tile,
                serial: &mut self.serial,
                workers: &mut self.workers,
                tier2: &mut self.tier2,
                packed: &mut self.packed,
                combined: &mut self.combined,
                budget: &mut self.budget,
                slot: &self.slot,
                image: &mut self.image,
                taken: &mut self.taken,
                written: &mut self.written,
            };
            let result = target.decode(work, &mut walk, ppm.as_mut(), output.as_deref_mut(), diagnostics);
            self.budget.rewind(mark);
            if let Err(error) = result {
                diagnostics.error(error.message());
                return Err(Error::formatted(
                    error.kind(),
                    format_args!("Failed to decode tile {}/{}\n", index + 1, main.tile_count()),
                    "Failed to decode tile\n",
                ));
            }
            if single {
                self.truncated = walk.cut_or_incomplete();
                return Ok(());
            }
            diagnostics.info_fmt(format_args!(
                "Tile {}/{} has been decoded.\n",
                index + 1,
                main.tile_count()
            ));
            decoded += 1;
            if walk.past_cut() || decoded == main.tile_count() {
                break;
            }
        }
        if single {
            return Err(need_data("Failed to decode tile 1/1\n"));
        }
        if self.written.iter().any(|&written| !written) {
            for (&component, &written) in self.selection.iter().zip(&self.written) {
                if !written {
                    diagnostics.warn_fmt(format_args!("Failed to decode component {component}\n"));
                }
            }
            let message = "Failed to decode all used components\n";
            return Err(if walk.saw_cut() {
                need_data(message)
            } else {
                data_error(message)
            });
        }
        self.truncated = walk.cut_or_incomplete();
        Ok(())
    }

    fn prepare_image(
        &mut self,
        components: &[ComponentInfo],
        single: bool,
        executor: Option<&dyn Executor>,
    ) -> Result<(), Error> {
        resize_pool(&mut self.image, self.selection.len())?;
        self.written
            .try_reserve(self.selection.len())
            .map_err(|_| no_memory())?;
        self.written.resize(self.selection.len(), false);
        self.written.fill(false);
        for (plane, &component) in self.image.iter_mut().zip(&self.selection) {
            plane.info = components[component as usize];
            plane.resolution = 0;
            plane.alpha = 0;
            if !single {
                let count = sample_count(plane.info.width, plane.info.height)?;
                resize_pool(&mut plane.samples, count)?;
                clear_plane(&mut plane.samples, plane.info.height as usize, executor);
            }
        }
        Ok(())
    }
}

struct TileDecode<'a> {
    header: &'a MainHeader,
    reduce: u32,
    limits: Limits,
    index: u32,
    params: DecodeParams<'a>,
}

#[derive(Debug, Default)]
struct ComponentScratch {
    tier1: t1::Scratch,
    wavelet: dwt::Workspace,
}

impl ComponentScratch {
    fn retained_bytes(&self) -> u64 {
        self.tier1.retained_bytes() + self.wavelet.retained_bytes()
    }
}

fn release_vec<T>(storage: &mut Vec<T>, total: &mut u64) {
    *total -= capacity_bytes(storage);
    *storage = Vec::new();
}

fn image_capacity_bytes(image: &crate::tile::PoolVec<DecodedComponent, 4>) -> u64 {
    image.capacity_bytes()
        + image
            .iter()
            .map(|component| component.samples.capacity_bytes())
            .sum::<u64>()
}

fn taken_capacity_bytes(taken: &crate::tile::PoolVec<Option<crate::tile::PlanePool>, 4>) -> u64 {
    taken.capacity_bytes()
        + taken
            .iter()
            .map(|plane| plane.as_ref().map_or(0, |plane| plane.capacity_bytes()))
            .sum::<u64>()
}

fn tile_capacity_bytes(tile: &Tile) -> u64 {
    let pool = &tile.pool;
    pool.comps.capacity_bytes()
        + pool.res.capacity_bytes()
        + pool.bands.capacity_bytes()
        + pool.precincts.capacity_bytes()
        + pool.cblks.capacity_bytes()
        + pool.nodes.capacity_bytes()
        + pool.segs.capacity_bytes()
        + pool.chunks.capacity_bytes()
        + pool.samples.capacity_bytes()
}

#[derive(Debug, Default)]
struct WorkerScratch {
    component: ComponentScratch,
    diagnostics: Diagnostics,
    result: Option<Result<(), Error>>,
}

struct Components<'a, 'samples> {
    comps: &'a mut [TileComp],
    blocks: blocks::Blocks<'a>,
    samples: &'a mut [i32],
    resolutions: &'a [u32],
    slots: &'a [Option<usize>],
    direct: Option<&'a mut [Option<&'samples mut [i32]>]>,
    /// Whether the `direct` planes (or the pool planes) are decoder-owned and zeroed.
    direct_owned: bool,
}

impl Components<'_, '_> {
    fn take(&mut self, selected: usize) -> Self {
        let end = self
            .slots
            .iter()
            .enumerate()
            .filter(|(_, slot)| slot.is_some())
            .nth(selected - 1)
            .map_or(self.slots.len(), |(index, _)| index + 1);
        let (comps, remaining) = core::mem::take(&mut self.comps).split_at_mut(end);
        self.comps = remaining;
        // The components' sample ranges are contiguous, so the split is the first `end` lengths.
        let split = comps
            .iter()
            .map(|comp| comp.samples.end - comp.samples.start)
            .sum::<usize>();
        let (samples, remaining) = core::mem::take(&mut self.samples).split_at_mut(split);
        self.samples = remaining;
        let (resolutions, remaining) = self.resolutions.split_at(end);
        self.resolutions = remaining;
        let (slots, remaining) = self.slots.split_at(end);
        self.slots = remaining;
        let direct = self.direct.take().map(|planes| {
            let (planes, remaining) = planes.split_at_mut(end);
            self.direct = Some(remaining);
            planes
        });
        Self {
            comps,
            blocks: self.blocks,
            samples,
            resolutions,
            slots,
            direct,
            direct_owned: self.direct_owned,
        }
    }

    fn inverse(
        &mut self,
        data: &[u8],
        scratch: &mut ComponentScratch,
        diagnostics: &mut Diagnostics,
    ) -> Result<(), Error> {
        let mut rest = core::mem::take(&mut self.samples);
        for (index, ((component, &resolution), slot)) in
            self.comps.iter().zip(self.resolutions).zip(self.slots).enumerate()
        {
            let len = component.samples.end - component.samples.start;
            let (head, tail) = rest.split_at_mut(len);
            rest = tail;
            if slot.is_some() {
                let direct = self
                    .direct
                    .as_deref_mut()
                    .and_then(|planes| planes[index].as_deref_mut());
                let zero = direct.is_some() && self.direct_owned;
                let destination = direct.unwrap_or(head);
                let owned = self.direct_owned;
                let mut plane = timed!(
                    crate::stage::Stage::PlanePrep,
                    Reconstruction::prepare(component.clone(), self.blocks, destination, owned, zero)
                )?;
                inverse_component(&mut plane, resolution, data, scratch, diagnostics)?;
            }
        }
        Ok(())
    }

    fn parallel_inverse(
        &mut self,
        jobs: Jobs<'_>,
        workers: &mut Vec<WorkerScratch>,
        serial: &mut ComponentScratch,
        data: &[u8],
        diagnostics: &mut Diagnostics,
    ) -> Option<Result<(), Error>> {
        let selected = self.slots.iter().filter(|slot| slot.is_some()).count();
        // Independent components fill a small pool. A wider pool benefits from
        // splitting the code-block and wavelet work within large components.
        let staged_limit = (2 * jobs.width()).min(crate::executor::MAX_JOBS);
        if (2..=staged_limit).contains(&selected) {
            return self.inverse_staged(selected, jobs, workers, serial, data, diagnostics);
        }
        if selected < jobs.width() {
            return Some(self.inverse_components_with_jobs(jobs, workers, serial, data, diagnostics));
        }
        let max_jobs = selected.min(jobs.width());
        if max_jobs < 2 {
            return None;
        }
        let each = selected.div_ceil(max_jobs);
        let count = selected.div_ceil(each);
        if workers.len() < count && resize(workers, count).is_err() {
            *workers = Vec::new();
            serial.wavelet.release_parallel_scratch();
            return None;
        }
        let mut components = Components {
            comps: self.comps,
            blocks: self.blocks,
            samples: self.samples,
            resolutions: self.resolutions,
            slots: self.slots,
            direct: self.direct.as_deref_mut(),
            direct_owned: self.direct_owned,
        };
        let tasks = workers[..count].iter_mut().map(|worker| {
            worker.diagnostics.configure_like(diagnostics);
            (components.take(each), worker)
        });
        jobs.run(tasks, |(mut batch, worker)| {
            worker.result = Some(batch.inverse(data, &mut worker.component, &mut worker.diagnostics));
        });

        if workers[..count].iter().any(|worker| {
            worker
                .result
                .as_ref()
                .and_then(|result| result.as_ref().err())
                .is_some_and(|error| error.kind() == ErrorKind::NoMemory)
        }) {
            *workers = Vec::new();
            serial.wavelet.release_parallel_scratch();
            return None;
        }
        // Replay jobs in component order, stopping at the first failure as the serial walk does.
        for worker in &mut workers[..count] {
            diagnostics.append(&mut worker.diagnostics);
            let result = worker.result.take().expect("each component job completed");
            if result.is_err() {
                return Some(result);
            }
        }
        Some(Ok(()))
    }

    fn inverse_staged(
        &mut self,
        count: usize,
        jobs: Jobs<'_>,
        workers: &mut Vec<WorkerScratch>,
        serial: &mut ComponentScratch,
        data: &[u8],
        diagnostics: &mut Diagnostics,
    ) -> Option<Result<(), Error>> {
        let mut planes = Vec::new();
        if planes.try_reserve_exact(count).is_err() {
            *workers = Vec::new();
            serial.wavelet.release_parallel_scratch();
            return None;
        }
        let mut rest = core::mem::take(&mut self.samples);
        let direct = self
            .direct
            .as_deref_mut()
            .into_iter()
            .flatten()
            .map(Option::as_deref_mut)
            .chain(core::iter::repeat_with(|| None));
        for (((component, &resolution), slot), samples) in
            self.comps.iter().zip(self.resolutions).zip(self.slots).zip(direct)
        {
            let len = component.samples.end - component.samples.start;
            let (head, tail) = rest.split_at_mut(len);
            rest = tail;
            if slot.is_some() {
                let zero = samples.is_some() && self.direct_owned;
                let destination = samples.unwrap_or(head);
                match Reconstruction::prepare(component.clone(), self.blocks, destination, self.direct_owned, zero) {
                    Ok(plane) => planes.push((plane, resolution)),
                    Err(error) if error.kind() == ErrorKind::NoMemory => {
                        *workers = Vec::new();
                        serial.wavelet.release_parallel_scratch();
                        return None;
                    }
                    Err(error) => return Some(Err(error)),
                }
            }
        }

        // All coded regions share an executor batch. A threaded refusal is replayed in
        // codestream order for the same diagnostic and status as a serial Tier-1 decode.
        let mut starts = [0; crate::executor::MAX_JOBS];
        let parallel_t1_ok = blocks::parallel_decode_tile(&mut planes, jobs, workers, data);
        if !parallel_t1_ok {
            serial.wavelet.release_parallel_scratch();
            for (plane, _) in &mut planes {
                if let Err(error) = blocks::decode(plane, data, &mut serial.tier1, diagnostics) {
                    return Some(Err(error));
                }
            }
        }
        // When we have at least as many components as threads (e.g. 4 RGBA components on 4T),
        // run each component's full inverse wavelet in parallel with zero inter-level barriers!
        if planes.len() >= jobs.width() && workers.len() >= planes.len() {
            let mut results = [const { Ok(()) }; crate::executor::MAX_JOBS];
            let tasks = planes.iter_mut().zip(&mut *workers).zip(&mut results).map(
                |(((plane, resolution), worker), result)| {
                    (plane, *resolution as usize + 1, &mut worker.component.wavelet, result)
                },
            );
            jobs.run(tasks, |(plane, end, workspace, result)| {
                *result = inverse_wavelet(plane, 0..end, workspace, None);
            });
            for result in results.into_iter().take(planes.len()) {
                if let Err(error) = result {
                    if error.kind() == ErrorKind::NoMemory {
                        *workers = Vec::new();
                        serial.wavelet.release_parallel_scratch();
                        return None;
                    }
                    return Some(Err(error));
                }
            }
            return Some(Ok(()));
        }
        if parallel_t1_ok
            && planes.len() <= jobs.width()
            && let Err(error) = inverse_coarse_wavelets(&mut planes, &mut starts, jobs, workers, &mut serial.wavelet)
        {
            return Some(Err(error));
        }
        Some(
            planes
                .iter_mut()
                .zip(starts)
                .try_for_each(|((plane, resolution), start)| {
                    inverse_scheduled_wavelet(
                        plane,
                        start..(*resolution as usize + 1),
                        &mut serial.wavelet,
                        jobs,
                        workers,
                    )
                }),
        )
    }

    fn inverse_components_with_jobs(
        &mut self,
        jobs: Jobs<'_>,
        workers: &mut Vec<WorkerScratch>,
        serial: &mut ComponentScratch,
        data: &[u8],
        diagnostics: &mut Diagnostics,
    ) -> Result<(), Error> {
        let mut rest = core::mem::take(&mut self.samples);
        for (index, ((component, &resolution), slot)) in
            self.comps.iter().zip(self.resolutions).zip(self.slots).enumerate()
        {
            let len = component.samples.end - component.samples.start;
            let (head, tail) = rest.split_at_mut(len);
            rest = tail;
            if slot.is_none() {
                continue;
            }
            let rect = component.selected_resolution(self.blocks.res);
            let direct = self
                .direct
                .as_deref_mut()
                .and_then(|planes| planes[index].as_deref_mut());
            let zero = direct.is_some() && self.direct_owned;
            let destination = direct.unwrap_or(head);
            let mut plane =
                Reconstruction::prepare(component.clone(), self.blocks, destination, self.direct_owned, zero)?;
            let area = u64::from(rect.width()) * u64::from(rect.height());
            if area < TILE_SAMPLE_FLOOR && !(area >= DENSE_TILE_SAMPLE_FLOOR && data.len() >= DENSE_TILE_BYTE_FLOOR) {
                inverse_component(&mut plane, resolution, data, serial, diagnostics)?;
                continue;
            }
            if !blocks::parallel_decode(&mut plane, jobs, workers, data) {
                serial.wavelet.release_parallel_scratch();
                blocks::decode(&mut plane, data, &mut serial.tier1, diagnostics)?;
            }
            inverse_scheduled_wavelet(
                &mut plane,
                0..(resolution as usize + 1),
                &mut serial.wavelet,
                jobs,
                workers,
            )?;
        }
        Ok(())
    }
}

struct TileOutput<'a> {
    tile: &'a mut Tile,
    serial: &'a mut ComponentScratch,
    workers: &'a mut Vec<WorkerScratch>,
    tier2: &'a mut t2::Workspace,
    packed: &'a mut Vec<u8>,
    combined: &'a mut Vec<u8>,
    budget: &'a mut WorkBudget,
    slot: &'a [Option<usize>],
    image: &'a mut [DecodedComponent],
    taken: &'a mut crate::tile::PoolVec<Option<crate::tile::PlanePool>, 4>,
    written: &'a mut [bool],
}

impl TileOutput<'_> {
    fn decode(
        &mut self,
        input: TileDecode<'_>,
        walk: &mut Walk<'_, '_>,
        ppm: Option<&mut &[u8]>,
        output: Option<&mut TypedOutput<'_, '_>>,
        diagnostics: &mut Diagnostics,
    ) -> Result<(), Error> {
        let setup = stage_start!();
        let main = input.header;
        let index = input.index;
        self.budget.array(CType::TileComponentParams, main.comps.len())?;
        let override_settings = walk.overrides.find(index);
        let settings = TileParams::resolve(main, override_settings)?;
        let settings = settings.as_slice();

        if input.limits.max_memory != 0 && walk.overrides.find(index).is_some_and(|tile| tile.has_own_coding()) {
            let need = geometry::working_memory_for_tile(main, index, input.reduce, settings, self.slot);
            if need > input.limits.max_memory {
                let limit = input.limits.max_memory;
                return Err(Error::new(
                    ErrorKind::Limit,
                    format!(
                        "Tile {index} needs {need} bytes of working memory with its own coding, above the decoder's limit of {limit}\n"
                    ),
                ));
            }
        }
        let coding = *settings[0].coding;
        self.tile
            .configure(main, index, settings, input.reduce, self.budget)
            .map_err(|error| {
                diagnostics.error(error.message());
                Error::static_message(error.kind(), "Cannot decode tile, memory error\n")
            })?;

        if !walk.decodable(index) {
            return Err(data_error(""));
        }
        let ppt = walk.merge_ppt(index, self.packed, self.budget, diagnostics)?;
        let data = walk.tile_bytes(index, self.combined, self.budget)?;
        let pocs = walk.overrides.find(index).map(|tile| tile.poc.as_slice());
        let pocs = pocs.filter(|list| !list.is_empty()).unwrap_or(&main.poc);
        let packet_input = PacketInput {
            coding,
            pocs,
            layers: input.params.max_layers,
            strict: input.params.strict,
            cut: walk.tile_cut(index),
            data,
            ppm,
            ppt,
        };
        stage_stop!(crate::stage::Stage::TileSetup, setup);

        let whole = single_tile_image(main);

        let direct = if let Some(output) = output.filter(|_| whole) {
            let planes = DirectPlanes::new(
                output.targets,
                self.slot,
                self.tile.comps(),
                &self.tile.pool.res,
                self.image,
            )?;
            output.direct = planes.is_some();
            planes
        } else {
            None
        };
        // Planes reconstructed outside the sample pool: the caller's I32 planes, or (when the
        // tile is the whole image) the decoder's own image planes, as the old buffer swap did.
        let caller_direct = direct.is_some();
        if caller_direct {
            // The destination replaces both usual locations for this tile's sample storage.
            for &slot in self.slot.iter().flatten() {
                self.image[slot].samples.release();
            }
        }
        let slot_dims: [Option<(u32, u32)>; 3] = core::array::from_fn(|index| {
            self.slot.get(index).copied().flatten().map(|slot| {
                let info = self.image[slot].info;
                (info.width, info.height)
            })
        });
        let into_image = whole
            && !caller_direct
            && self.tile.comps().iter().zip(self.slot).all(|(component, slot)| {
                slot.is_none_or(|slot| {
                    let bounds = component.selected_resolution(&self.tile.pool.res);
                    let info = self.image[slot].info;
                    bounds.width() == info.width && bounds.height() == info.height
                })
            });
        let mut planes = direct;
        // Decide where this tile's reconstructed samples live: when the tile is the whole image,
        // the image planes' own storage is taken out and reconstructed directly, then moved
        // back (the old buffer swap); otherwise one samples arena in the pool holds every
        // component plane of this tile.
        let taken = &mut self.taken;
        {
            let pool = &mut self.tile.pool;
            let comps = self.tile.comps.clone();
            pool.samples.clear();
            if into_image {
                resize_pool(taken, pool.comps[idx(comps.clone())].len())?;
            }
            for (index, component) in pool.comps[idx(comps.clone())].iter_mut().enumerate() {
                let selected = self.slot.get(index).copied().flatten();
                let count = if caller_direct || selected.is_none() {
                    0
                } else {
                    let finest =
                        pool.res[component.res.start as usize + component.minimum_num_resolutions as usize - 1].rect;
                    sample_count(finest.width(), finest.height())?
                };
                if into_image {
                    if let Some(slot) = selected {
                        // Sized here; zeroed in `Reconstruction::prepare` (the PlanePrep stage),
                        // which runs inside the worker jobs on the staged parallel path.
                        let mut plane = core::mem::take(&mut self.image[slot].samples);
                        resize_pool(&mut plane, count)?;
                        taken[index] = Some(plane);
                    }
                    component.samples = 0..0;
                } else {
                    // `append_samples` extends the pool with zeros, so the plane is already cleared.
                    component.samples = append_samples(&mut pool.samples, count)?;
                }
            }
        }
        // Nothing borrows `self.image` itself: the image planes' storage was taken out above
        // and is moved back after reconstruction, so the decode chain only borrows `taken`.
        if into_image {
            planes = Some(DirectPlanes::from_owned(taken));
        }
        let jobs = input
            .params
            .executor
            .filter(|_| {
                self.tile.comps().iter().zip(self.slot).any(|(component, slot)| {
                    let rect = component.selected_resolution(&self.tile.pool.res);
                    let area = u64::from(rect.width()) * u64::from(rect.height());
                    slot.is_some()
                        && (area >= TILE_SAMPLE_FLOOR
                            || (input.reduce == 0
                                && area >= DENSE_TILE_SAMPLE_FLOOR
                                && data.len() >= DENSE_TILE_BYTE_FLOOR))
                })
            })
            .and_then(Jobs::new);
        let mut fused_mct = None;
        let decoded = timed!(
            crate::stage::Stage::Packets,
            t2::read_packets(self.tier2, self.tile, packet_input, self.budget, diagnostics)
        );
        // Each stage is a separate statement so the closures (and the plane borrows they take)
        // end before the next stage starts.
        let decoded = decoded.and_then(|decoded| {
            let pool = &mut self.tile.pool;
            let comps = self.tile.comps.clone();
            let blocks = blocks::Blocks {
                res: &pool.res,
                bands: &pool.bands,
                precincts: &pool.precincts,
                cblks: &pool.cblks,
                segs: &pool.segs,
                chunks: &pool.chunks,
            };
            let mut components = Components {
                comps: &mut pool.comps[idx(comps.clone())],
                blocks,
                samples: &mut pool.samples,
                resolutions: decoded,
                slots: self.slot,
                direct: planes.as_mut().map(DirectPlanes::as_mut),
                direct_owned: !caller_direct,
            };
            if let Some(result) =
                jobs.and_then(|jobs| components.parallel_inverse(jobs, self.workers, self.serial, data, diagnostics))
            {
                result?;
            } else {
                components.inverse(data, self.serial, diagnostics)?;
            }
            Ok(decoded)
        });
        let decoded = decoded.and_then(|decoded| {
            if coding.mct != 0 && input.params.components.is_none() {
                if whole {
                    fused_mct = whole_mct_rect(self.tile.comps(), &self.tile.pool.res, decoded).filter(|rect| {
                        self.slot[..3].iter().zip(slot_dims).all(|(slot, dims)| {
                            slot.is_some_and(|_| {
                                dims.is_some_and(|(width, height)| width == rect.width() && height == rect.height())
                            })
                        })
                    });
                }
                if fused_mct.is_none() {
                    timed!(
                        crate::stage::Stage::Colour,
                        transform_colour(
                            &mut self.tile.pool,
                            self.tile.comps.clone(),
                            planes.as_mut().map(DirectPlanes::as_mut),
                            decoded,
                            diagnostics,
                            jobs,
                        )
                    )?;
                }
            }
            Ok(decoded)
        });
        let decoded = decoded.map_err(|error| {
            if !error.message().is_empty() {
                diagnostics.error(error.message());
            }
            Error::static_message(error.kind(), "Failed to decode.\n")
        })?;
        walk.after_tile(index, diagnostics)?;

        if let Some(rect) = fused_mct {
            let reversible = self.tile.comps()[0].reversible;
            let finishes = std::array::from_fn(|index| {
                let sampling = main.comps[index];
                mct::Finish::new(sampling.prec, sampling.sgnd != 0, self.tile.comps()[index].reversible)
            });
            let planes: [&mut [i32]; 3] = if let Some(planes) = &mut planes {
                let [Some(y), Some(u), Some(v), ..] = planes.as_mut() else {
                    unreachable!("the three MCT components have validated planes")
                };
                [y, u, v]
            } else {
                let comps = self.tile.comps.clone();
                let pool = &mut self.tile.pool;
                let [a, b, c, ..] = &pool.comps[idx(comps)] else {
                    unreachable!("the tile has three compatible MCT components")
                };
                sample_slices3(
                    &mut pool.samples,
                    [a.samples.clone(), b.samples.clone(), c.samples.clone()],
                )
            };
            timed!(
                crate::stage::Stage::Colour,
                finish_whole_mct(planes, reversible, finishes, rect, jobs)
            );
        }
        // The two modes are separate loops so the caller-plane borrow (`planes`) never overlaps
        // the taken-image-plane moves below.
        if caller_direct {
            for (index, (&resolution, slot)) in decoded.iter().zip(self.slot).enumerate() {
                let Some(slot) = *slot else { continue };
                let pool = &mut self.tile.pool;
                let comps = self.tile.comps.clone();
                let component = &pool.comps[comps.start as usize + index];
                if fused_mct.is_some() && index < 3 {
                    self.image[slot].resolution = resolution;
                    self.written[slot] = true;
                    continue;
                }
                let sampling = main.comps[index];
                let finish = mct::Finish::new(sampling.prec, sampling.sgnd != 0, component.reversible);
                let samples = planes
                    .as_mut()
                    .and_then(|planes| planes.as_mut().get_mut(index).and_then(Option::as_deref_mut))
                    .expect("selected components have direct planes");
                self.written[slot] |= timed!(
                    crate::stage::Stage::Finish,
                    finish_tile_component(component, &pool.res, resolution, samples, finish, jobs)
                );
            }
        } else {
            for (index, (&resolution, slot)) in decoded.iter().zip(self.slot).enumerate() {
                let Some(slot) = *slot else { continue };
                let pool = &mut self.tile.pool;
                let comps = self.tile.comps.clone();
                let component = &pool.comps[comps.start as usize + index];
                if fused_mct.is_some() && index < 3 {
                    self.image[slot].resolution = resolution;
                    if into_image {
                        // Move the reconstructed plane back into the image; no samples are copied.
                        self.image[slot].samples = taken[index].take().expect("into-image components hold their plane");
                    } else {
                        let samples = &pool.samples[component.samples.clone()];
                        let target = &mut self.image[slot];
                        resize_pool(&mut target.samples, samples.len())?;
                        target.samples.copy_from_slice(samples);
                    }
                    self.written[slot] = true;
                    continue;
                }
                if into_image {
                    // Move the reconstructed plane back into the image; no samples are copied.
                    self.image[slot].samples = taken[index].take().expect("into-image components hold their plane");
                }
                let sampling = main.comps[index];
                let finish = mct::Finish::new(sampling.prec, sampling.sgnd != 0, component.reversible);
                let plane = CompPlane {
                    comp: component,
                    res: &pool.res,
                    samples: &pool.samples[component.samples.clone()],
                };
                self.written[slot] |= timed!(
                    crate::stage::Stage::Finish,
                    copy_component(
                        &plane,
                        resolution,
                        finish,
                        &mut self.image[slot],
                        whole,
                        into_image,
                        jobs
                    )
                )?;
            }
        }
        Ok(())
    }
}

/// Split the samples pool into the three contiguous component ranges of a fused MCT.
fn sample_slices3(samples: &mut [i32], ranges: [Range<usize>; 3]) -> [&mut [i32]; 3] {
    let base = ranges[0].start;
    let rest = &mut samples[base..];
    let (a, rest) = rest.split_at_mut(ranges[0].end - ranges[0].start);
    let (b, rest) = rest.split_at_mut(ranges[1].end - ranges[1].start);
    let (c, _) = rest.split_at_mut(ranges[2].end - ranges[2].start);
    [a, b, c]
}

/// One component's decoded plane in the tile pool.
struct CompPlane<'a> {
    comp: &'a TileComp,
    res: &'a [Resolution],
    samples: &'a [i32],
}

// The Second Life and OpenSim profiles both admit eight components at most.
const INLINE_COMPONENTS: usize = 8;

#[allow(clippy::large_enum_variant, reason = "the normal component counts fit on the stack")]
enum DirectPlanes<'a> {
    Inline {
        planes: [Option<&'a mut [i32]>; INLINE_COMPONENTS],
        count: usize,
    },
    Heap(Vec<Option<&'a mut [i32]>>),
}

impl<'a> DirectPlanes<'a> {
    fn new(
        targets: &'a mut [I32Plane<'_>],
        slots: &[Option<usize>],
        components: &[TileComp],
        res: &[Resolution],
        image: &[DecodedComponent],
    ) -> Result<Option<Self>, Error> {
        if targets.len() != image.len()
            || slots.iter().zip(components).any(|(slot, component)| {
                slot.is_some_and(|slot| {
                    let bounds = component.selected_resolution(res);
                    let info = image[slot].info;
                    bounds.width() != info.width || bounds.height() != info.height
                })
            })
        {
            return Ok(None);
        }
        let count = slots.len();
        let mut map = if count <= INLINE_COMPONENTS {
            Self::Inline {
                planes: std::array::from_fn(|_| None),
                count,
            }
        } else {
            let mut planes = Vec::new();
            resize(&mut planes, count)?;
            Self::Heap(planes)
        };
        let planes = map.as_mut();
        for target in targets {
            let index = target.component as usize;
            let plane = &mut planes[index];
            if plane.is_some() {
                return Ok(None);
            }
            let slot = slots[index].expect("output components are validated before attaching samples");
            let info = image[slot].info;
            let len = sample_count(info.width, info.height)?;
            *plane = Some(&mut target.samples[..len]);
        }
        Ok(Some(map))
    }

    fn as_mut(&mut self) -> &mut [Option<&'a mut [i32]>] {
        match self {
            Self::Inline { planes, count } => &mut planes[..*count],
            Self::Heap(planes) => planes,
        }
    }

    /// One plane per component, borrowed from storage taken out of the decoder's own image
    /// buffers. Used when the tile is the whole image, so reconstruction writes the image planes
    /// directly; the storage is moved back into the image afterwards, without copying samples.
    fn from_owned(taken: &'a mut [Option<crate::tile::PlanePool>]) -> Self {
        let count = taken.len();
        let mut map = if count <= INLINE_COMPONENTS {
            Self::Inline {
                planes: std::array::from_fn(|_| None),
                count,
            }
        } else {
            let mut planes = Vec::new();
            planes.resize_with(count, || None);
            Self::Heap(planes)
        };
        let planes = map.as_mut();
        for (plane, taken) in planes.iter_mut().zip(taken) {
            *plane = taken.as_mut().map(|plane| plane.as_mut_slice());
        }
        map
    }
}

#[allow(
    clippy::large_enum_variant,
    reason = "the small-image path keeps its component parameters on the stack"
)]
enum TileParams<'a> {
    Inline {
        params: [TileComponentParams<'a>; INLINE_COMPONENTS],
        len: usize,
    },
    Heap(Vec<TileComponentParams<'a>>),
}

impl<'a> TileParams<'a> {
    fn resolve(main: &'a MainHeader, overrides: Option<&'a TileOverrides<'_>>) -> Result<Self, Error> {
        let len = main.comps.len();
        if len > INLINE_COMPONENTS {
            return resolve_tile(main, overrides).map(Self::Heap);
        }
        let first = resolve_tile_component(main, overrides, 0)?;
        let mut params = [first; INLINE_COMPONENTS];
        for (index, target) in (1_u32..).zip(&mut params[1..len]) {
            *target = resolve_tile_component(main, overrides, index)?;
        }
        Ok(Self::Inline { params, len })
    }

    fn as_slice(&self) -> &[TileComponentParams<'a>] {
        match self {
            Self::Inline { params, len } => &params[..*len],
            Self::Heap(params) => params,
        }
    }
}

fn single_tile_image(main: &MainHeader) -> bool {
    main.tile_count() == 1
        && main.x0 == 0
        && main.y0 == 0
        && main.tx0 == 0
        && main.ty0 == 0
        && main.x1 == main.tdx
        && main.y1 == main.tdy
}

fn inverse_component(
    component: &mut Reconstruction<'_>,
    decoded: u32,
    data: &[u8],
    scratch: &mut ComponentScratch,
    diagnostics: &mut Diagnostics,
) -> Result<(), Error> {
    timed!(
        crate::stage::Stage::Tier1,
        blocks::decode(component, data, &mut scratch.tier1, diagnostics)
    )?;
    timed!(
        crate::stage::Stage::Wavelet,
        inverse_wavelet(component, 0..(decoded as usize + 1), &mut scratch.wavelet, None)
    )
}

struct Reconstruction<'a> {
    res: &'a [Resolution],
    blocks: blocks::Blocks<'a>,
    stride: usize,
    reversible: bool,
    roishift: u8,
    cblksty: u8,
    // Initialized for this block walk, not inferred from retained allocation capacity.
    known_zero: bool,
    samples: &'a mut [i32],
}

impl<'a> Reconstruction<'a> {
    /// `samples` is this component's destination plane (a pool slice, an image plane or a
    /// caller-owned plane), already sized. `zero` marks decoder-owned direct planes whose
    /// storage still holds old samples; pool planes are zeroed when appended to the pool.
    fn prepare(
        component: TileComp,
        blocks: blocks::Blocks<'a>,
        samples: &'a mut [i32],
        owned: bool,
        zero: bool,
    ) -> Result<Self, Error> {
        let finest = component.selected_resolution(blocks.res);
        let count = sample_count(finest.width(), finest.height())?;
        debug_assert_eq!(samples.len(), count);
        if zero {
            samples.fill(0);
        }
        // Caller-owned I32 planes may contain old samples; the block walk covers the plane,
        // writing zeros for blocks with no packet data.
        let known_zero = owned;
        Ok(Self {
            res: &blocks.res[component.res.start as usize
                ..component.res.start as usize + component.minimum_num_resolutions as usize],
            blocks,
            stride: finest.width() as usize,
            reversible: component.reversible,
            roishift: component.roishift,
            cblksty: component.cblksty,
            known_zero,
            samples,
        })
    }
}

fn inverse_wavelet(
    component: &mut Reconstruction<'_>,
    levels: core::ops::Range<usize>,
    workspace: &mut dwt::Workspace,
    jobs: Option<Jobs<'_>>,
) -> Result<(), Error> {
    let mut rects = [Rect::default(); 33];
    let end = levels.end.min(component.res.len());
    let resolutions = &component.res[levels.start.min(end)..end];
    let rects = &mut rects[..resolutions.len()];
    for (rect, res) in rects.iter_mut().zip(resolutions) {
        *rect = res.rect;
    }
    if let Some(jobs) = jobs {
        return dwt::inverse_parallel(
            component.samples,
            component.stride,
            rects,
            component.reversible,
            workspace,
            jobs,
        );
    }
    dwt::inverse(
        component.samples,
        component.stride,
        rects,
        component.reversible,
        workspace,
    )
}

fn inverse_scheduled_wavelet(
    component: &mut Reconstruction<'_>,
    levels: core::ops::Range<usize>,
    workspace: &mut dwt::Workspace,
    jobs: Jobs<'_>,
    workers: &mut Vec<WorkerScratch>,
) -> Result<(), Error> {
    match inverse_wavelet(component, levels.clone(), workspace, Some(jobs)) {
        Err(error) if error.kind() == ErrorKind::NoMemory => {
            // Required wavelet scratch is reserved before changing coefficients.
            *workers = Vec::new();
            inverse_wavelet(component, levels, workspace, None)
        }
        result => result,
    }
}

fn inverse_coarse_wavelets(
    planes: &mut [(Reconstruction<'_>, u32)],
    starts: &mut [usize],
    jobs: Jobs<'_>,
    workers: &mut Vec<WorkerScratch>,
    serial: &mut dwt::Workspace,
) -> Result<(), Error> {
    for ((plane, decoded), start) in planes.iter().zip(&mut *starts) {
        let count = (*decoded as usize + 1).min(plane.res.len());
        *start = plane.res[..count]
            .iter()
            .take_while(|level| {
                let area = u64::from(level.rect.width()) * u64::from(level.rect.height());
                area < dwt::PARALLEL_LEVEL_AREA as u64
            })
            .count()
            .saturating_sub(1);
    }
    if starts.iter().filter(|&&start| start > 0).count() < 2 {
        starts.fill(0);
        return Ok(());
    }

    // The lower levels can use different workers without synchronizing between rows and columns.
    let mut results = [const { Ok(()) }; crate::executor::MAX_JOBS];
    let tasks = planes
        .iter_mut()
        .zip(starts.iter().copied())
        .zip(&mut *workers)
        .zip(&mut results)
        .filter_map(|((((plane, _), start), worker), result)| {
            (start > 0).then_some((plane, start, &mut worker.component.wavelet, result))
        });
    jobs.run(tasks, |(plane, start, workspace, result)| {
        *result = inverse_wavelet(plane, 0..(start + 1), workspace, None);
    });
    if results.iter().any(|result| result.is_err()) {
        *workers = Vec::new();
        serial.release_parallel_scratch();
        for (((plane, _), &start), result) in planes.iter_mut().zip(starts.iter()).zip(results) {
            match result {
                Err(error) if error.kind() == ErrorKind::NoMemory => {
                    inverse_wavelet(plane, 0..(start + 1), serial, None)?;
                }
                result => result?,
            }
        }
    }
    Ok(())
}

fn whole_mct_rect(components: &[TileComp], res: &[Resolution], resolutions: &[u32]) -> Option<Rect> {
    let [a, b, c, ..] = components else { return None };
    let [ra, rb, rc, ..] = resolutions else { return None };
    let rect = a.selected_resolution(res);
    let requested = a.minimum_num_resolutions - 1;
    // A reduced or differently shaped plane needs the existing separate finish path.
    (*ra == *rb
        && *ra == *rc
        && *ra >= requested
        && a.minimum_num_resolutions == b.minimum_num_resolutions
        && a.minimum_num_resolutions == c.minimum_num_resolutions
        && rect == b.selected_resolution(res)
        && rect == c.selected_resolution(res)
        && rect.width() != 0
        && rect.height() != 0)
        .then_some(rect)
}

fn finish_whole_mct(
    [y, u, v]: [&mut [i32]; 3],
    reversible: bool,
    finishes: [mct::Finish; 3],
    rect: Rect,
    jobs: Option<Jobs<'_>>,
) {
    let apply = |planes| mct::inverse_and_finish(planes, reversible, finishes);
    let (width, rows) = (rect.width() as usize, rect.height() as usize);
    if let Some(jobs) = output_jobs(jobs, width, rows) {
        let span = rows.div_ceil(jobs.width()) * width;
        jobs.run(
            y.chunks_mut(span)
                .zip(u.chunks_mut(span))
                .zip(v.chunks_mut(span))
                .map(|((y, u), v)| [y, u, v]),
            apply,
        );
    } else {
        apply([y, u, v]);
    }
}

fn transform_colour(
    pool: &mut TilePool,
    comps: Range<u32>,
    direct: Option<&mut [Option<&mut [i32]>]>,
    resolutions: &[u32],
    diagnostics: &mut Diagnostics,
    jobs: Option<Jobs<'_>>,
) -> Result<(), Error> {
    let count = (comps.end - comps.start) as usize;
    let [a, b, c, ..] = &pool.comps[idx(comps)] else {
        diagnostics.error_fmt(format_args!(
            "Number of components ({count}) is inconsistent with a MCT. Skip the MCT step.\n"
        ));
        return Ok(());
    };
    let rect = a.selected_resolution(&pool.res);
    let [y, u, v]: [&mut [i32]; 3] = if let Some([Some(y), Some(u), Some(v), ..]) = direct {
        [y, u, v]
    } else {
        sample_slices3(
            &mut pool.samples,
            [a.samples.clone(), b.samples.clone(), c.samples.clone()],
        )
    };
    if resolutions[0] != resolutions[1]
        || resolutions[0] != resolutions[2]
        || a.minimum_num_resolutions != b.minimum_num_resolutions
        || a.minimum_num_resolutions != c.minimum_num_resolutions
        || y.len() != u.len()
        || y.len() != v.len()
    {
        return Err(data_error(
            "Tiles don't all have the same dimension. Skip the MCT step.\n",
        ));
    }
    let reversible = a.reversible;
    let apply = |planes| mct::inverse(planes, reversible);
    let rows = rect.height() as usize;
    if let Some(jobs) = jobs.filter(|_| y.len() >= OUTPUT_SAMPLE_FLOOR && rows > 1) {
        let span = rows.div_ceil(jobs.width()) * rect.width() as usize;
        jobs.run(
            y.chunks_mut(span)
                .zip(u.chunks_mut(span))
                .zip(v.chunks_mut(span))
                .map(|((y, u), v)| [y, u, v]),
            apply,
        );
    } else {
        apply([y, u, v]);
    }
    Ok(())
}

fn finish_tile_component(
    source: &TileComp,
    res: &[Resolution],
    resolution: u32,
    samples: &mut [i32],
    finish: mct::Finish,
    jobs: Option<Jobs<'_>>,
) -> bool {
    if samples.is_empty() {
        return false;
    }
    let actual = res[(source.res.start + resolution.min(source.minimum_num_resolutions - 1)) as usize].rect;
    finish_whole(
        samples,
        source.selected_resolution(res).width() as usize,
        actual,
        finish,
        jobs,
    );
    true
}

fn finish_whole(samples: &mut [i32], stride: usize, actual: Rect, finish: mct::Finish, jobs: Option<Jobs<'_>>) {
    let rows = actual.height() as usize;
    let width = actual.width() as usize;
    let apply = |band: &mut [i32]| {
        if width == stride {
            finish.apply(band);
        } else {
            for row in band.chunks_exact_mut(stride) {
                finish.apply(&mut row[..width]);
            }
        }
    };
    let samples = &mut samples[..rows * stride];
    if let Some(jobs) = output_jobs(jobs, width, rows) {
        jobs.run(samples.chunks_mut(rows.div_ceil(jobs.width()) * stride), apply);
    } else {
        apply(samples);
    }
}

fn copy_component(
    plane: &CompPlane<'_>,
    resolution: u32,
    finish: mct::Finish,
    target: &mut DecodedComponent,
    whole: bool,
    into_target: bool,
    jobs: Option<Jobs<'_>>,
) -> Result<bool, Error> {
    let CompPlane {
        comp: source,
        res,
        samples,
    } = *plane;
    target.resolution = resolution;
    if into_target {
        // The tile is the image and was reconstructed straight into the target plane.
        if target.samples.is_empty() {
            return Ok(false);
        }
        let requested = source.selected_resolution(res);
        let actual = res[(source.res.start + resolution.min(source.minimum_num_resolutions - 1)) as usize].rect;
        finish_whole(&mut target.samples, requested.width() as usize, actual, finish, jobs);
        return Ok(true);
    }
    if samples.is_empty() {
        // An empty tile component must not discard the shared image plane:
        // later tiles can still write into it, including at reduced resolutions.
        if whole {
            target.samples.clear();
        }
        return Ok(false);
    }
    let requested = source.selected_resolution(res);
    let actual = res[(source.res.start + resolution.min(source.minimum_num_resolutions - 1)) as usize].rect;
    let stride = requested.width() as usize;
    if whole && requested.width() == target.info.width && requested.height() == target.info.height {
        resize_pool(&mut target.samples, samples.len())?;
        target.samples.copy_from_slice(samples);
        finish_whole(&mut target.samples, stride, actual, finish, jobs);
        return Ok(true);
    }

    let info = target.info;
    let x0 = ceil_div_pow2(info.x0, info.reduce);
    let y0 = ceil_div_pow2(info.y0, info.reduce);
    let bounds = Rect {
        x0,
        y0,
        x1: x0.checked_add(info.width).ok_or_else(invalid_output)?,
        y1: y0.checked_add(info.height).ok_or_else(invalid_output)?,
    };
    let area = actual.clipped_to(bounds);
    if area.width() == 0 || area.height() == 0 {
        return Ok(true);
    }
    let source_x = (area.x0 - actual.x0) as usize;
    let source_y = (area.y0 - actual.y0) as usize;
    let width = area.width() as usize;
    let target_x = (area.x0 - x0) as usize;
    let target_y = (area.y0 - y0) as usize;
    let target_stride = info.width as usize;
    let rows = area.height() as usize;
    let input = &samples[source_y * stride..(source_y + rows) * stride];
    let output = &mut target.samples[target_y * target_stride..(target_y + rows) * target_stride];
    let copy = |(input, output): (&[i32], &mut [i32])| {
        for (src, dst) in input.chunks_exact(stride).zip(output.chunks_exact_mut(target_stride)) {
            let src = &src[source_x..source_x + width];
            let dst = &mut dst[target_x..target_x + width];
            for (output, &input) in dst.iter_mut().zip(src) {
                *output = finish.sample(input);
            }
        }
    };
    if let Some(jobs) = output_jobs(jobs, width, rows) {
        let band_rows = rows.div_ceil(jobs.width());
        jobs.run(
            input
                .chunks(band_rows * stride)
                .zip(output.chunks_mut(band_rows * target_stride)),
            copy,
        );
    } else {
        copy((input, output));
    }
    Ok(true)
}

fn output_jobs(jobs: Option<Jobs<'_>>, width: usize, rows: usize) -> Option<Jobs<'_>> {
    jobs.filter(|_| rows > 1 && width * rows >= OUTPUT_SAMPLE_FLOOR)
}

fn clear_plane(samples: &mut [i32], rows: usize, executor: Option<&dyn Executor>) {
    if rows > 1
        && samples.len() >= CLEAR_BYTE_FLOOR / size_of::<i32>()
        && let Some(jobs) = executor.and_then(Jobs::new)
    {
        let span = rows.div_ceil(jobs.width()) * (samples.len() / rows);
        jobs.run(samples.chunks_mut(span), |rows| rows.fill(0));
        return;
    }
    samples.fill(0);
}

fn sample_count(width: u32, height: u32) -> Result<usize, Error> {
    (width as usize)
        .checked_mul(height as usize)
        .filter(|&size| size <= isize::MAX as usize / size_of::<i32>())
        .ok_or_else(invalid_output)
}

fn invalid_output() -> Error {
    Error::new(ErrorKind::Output, "The decoded component does not fit in memory\n")
}

fn no_memory() -> Error {
    Error::static_message(ErrorKind::NoMemory, "Not enough memory to decode\n")
}

#[cfg(all(test, not(miri)))]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

    #[test]
    fn empty_tile_component_preserves_the_assembled_image_plane() {
        let source = TileComp {
            minimum_num_resolutions: 1,
            res: 0..1,
            ..TileComp::default()
        };
        let resolutions = [Resolution {
            rect: Rect {
                x0: 2,
                y0: 0,
                x1: 4,
                y1: 2,
            },
            ..Resolution::default()
        }];
        let empty = CompPlane {
            comp: &source,
            res: &resolutions,
            samples: &[],
        };
        let populated = CompPlane {
            comp: &source,
            res: &resolutions,
            samples: &[1, 2, 3, 4],
        };
        // Exercise inline and spilled image storage without external test data.
        for height in [2, 128] {
            let mut target = DecodedComponent {
                info: ComponentInfo {
                    width: 4,
                    height,
                    ..ComponentInfo::default()
                },
                samples: crate::tile::PlanePool::from_vec(vec![0; 4 * height as usize]),
                ..DecodedComponent::default()
            };
            assert!(
                !copy_component(
                    &empty,
                    0,
                    mct::Finish::new(8, true, true),
                    &mut target,
                    false,
                    false,
                    None
                )
                .unwrap()
            );
            assert_eq!(target.samples.len(), 4 * height as usize);
            assert!(
                copy_component(
                    &populated,
                    0,
                    mct::Finish::new(8, true, true),
                    &mut target,
                    false,
                    false,
                    None
                )
                .unwrap()
            );
            assert_eq!(&target.samples[..8], &[0, 0, 1, 2, 0, 0, 3, 4]);
            assert!(target.samples[8..].iter().all(|&sample| sample == 0));
            assert!(
                !copy_component(
                    &empty,
                    0,
                    mct::Finish::new(8, true, true),
                    &mut target,
                    true,
                    false,
                    None
                )
                .unwrap()
            );
            assert!(target.samples.is_empty());
        }
    }

    #[derive(Default)]
    struct Host {
        queries: AtomicUsize,
        calls: AtomicUsize,
    }

    impl Executor for Host {
        fn concurrency(&self) -> usize {
            self.queries.fetch_add(1, Relaxed);
            4
        }

        fn parallel_for(&self, count: usize, work: &(dyn Fn(usize) + Sync)) {
            self.calls.fetch_add(1, Relaxed);
            for index in (0..count).rev() {
                work(index);
            }
        }
    }

    #[test]
    fn plane_clear_uses_the_host_at_four_mebibytes() {
        let host = Host::default();
        let mut samples = vec![17; 1024 * 1024];
        let below = &mut samples[..1024 * 1023];
        clear_plane(below, 1023, Some(&host));
        assert!(below.iter().all(|&sample| sample == 0));
        assert_eq!(host.queries.load(Relaxed), 0);

        samples.fill(19);
        clear_plane(&mut samples, 1024, Some(&host));
        assert!(samples.iter().all(|&sample| sample == 0));
        assert_eq!(host.queries.load(Relaxed), 1);
        assert_eq!(host.calls.load(Relaxed), 1);
    }
}
