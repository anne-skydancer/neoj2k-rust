// SPDX-License-Identifier: BSD-2-Clause
// Copyright (c) 2026, Anne Skydancer (neo-j2k)

#![cfg(feature = "encode")]

use neo_j2k::{EncodeParams, Encoder, Executor, ImageSamples, ImageView};
use neo_j2k_testkit::pool::Pool;
use std::sync::atomic::{AtomicUsize, Ordering};

struct Host {
    pool: Pool,
    queries: AtomicUsize,
}

impl Host {
    fn new(concurrency: u32) -> Self {
        Self {
            pool: Pool::new(concurrency - 1),
            queries: AtomicUsize::new(0),
        }
    }
}

impl Executor for Host {
    fn concurrency(&self) -> usize {
        self.queries.fetch_add(1, Ordering::Relaxed);
        self.pool.concurrency() as usize
    }

    fn parallel_for(&self, count: usize, job: &(dyn Fn(usize) + Sync)) {
        self.pool
            .parallel_for(u32::try_from(count).unwrap(), &|index| job(index as usize));
    }
}

fn pixels(width: usize, height: usize, components: u16) -> Vec<u8> {
    let components = usize::from(components);
    let stride = width * components;
    (0..height * stride)
        .map(|index| {
            let x = (index % stride) / components;
            let y = index / stride;
            let component = index % components;
            (3 * x + 5 * y + 13 * (x ^ y) + 23 * component).to_le_bytes()[0]
        })
        .collect()
}

fn view(samples: &[u8], width: usize, height: usize, components: u16) -> ImageView<'_> {
    ImageView {
        width: u32::try_from(width).expect("the test image width fits u32"),
        height: u32::try_from(height).expect("the test image height fits u32"),
        flip_vertical: false,
        samples: ImageSamples::Interleaved {
            samples,
            components,
            row_stride: width * usize::from(components),
        },
    }
}

#[test]
fn small_encode_stays_serial() {
    // Both rectangular orientations are exactly one pixel below the area cutoff.
    check_shapes(&[(64, 64), (127, 129), (129, 127)], false);
}

#[test]
fn encode_threads_from_128x128_on() {
    // The cutoff is area, not a minimum side length. Include both rectangular
    // orientations at the cutoff and an odd size just above it.
    check_shapes(&[(128, 128), (64, 256), (256, 64), (128, 129)], true);
}

#[test]
fn threaded_encode_is_byte_identical_at_every_width() {
    // Retain coverage at the former cutoff as well as the newly threaded range.
    check_shapes(&[(256, 256)], true);
}

fn check_shapes(dimensions: &[(usize, usize)], dispatched: bool) {
    let hosts = [2, 4, 8, 16, 64].map(|concurrency| (concurrency, Host::new(concurrency)));
    for &(width, height) in dimensions {
        for components in [3, 4] {
            let samples = pixels(width, height, components);
            let image = view(&samples, width, height, components);
            for reversible in [true, false] {
                let mut params = EncodeParams::default();
                params.reversible = reversible;
                params.mct = true;
                if !reversible {
                    params.layer_ratios.push(20.0);
                }
                let expected = Encoder::new().encode(&image, &params).unwrap().to_vec();
                for (concurrency, host) in &hosts {
                    let before = host.pool.batches();
                    let queries = host.queries.load(Ordering::Relaxed);
                    let mut threaded = params.clone();
                    threaded.executor = Some(host);
                    let actual = Encoder::new().encode(&image, &threaded).unwrap().to_vec();
                    assert_eq!(
                        actual, expected,
                        "{width}x{height} c{components}, concurrency {concurrency}, reversible {reversible}"
                    );
                    assert_eq!(
                        host.pool.batches() > before,
                        dispatched,
                        "wrong dispatch for {width}x{height} c{components}, concurrency {concurrency}, reversible {reversible}"
                    );
                    assert_eq!(
                        host.queries.load(Ordering::Relaxed) > queries,
                        dispatched,
                        "wrong executor query for {width}x{height}, concurrency {concurrency}"
                    );
                }
            }
        }
    }
}
