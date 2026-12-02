// SPDX-License-Identifier: BSD-2-Clause
#![forbid(unsafe_code)]
use neo_j2k::{EncodeParams, Encoder, ImageSamples, ImageView};
use std::io::{BufRead, Write};

fn main() {
    if let Err(error) = run() {
        eprintln!("{error}");
        std::process::exit(1);
    }
}

fn run() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<_> = std::env::args().collect();
    if args.len() != 8 { return Err("usage: corpus-encode-worker INPUT.raw OUTPUT.j2k W H C lossless|lossy RATIO".into()); }
    let input = std::fs::read(&args[1])?;
    let width: u32 = args[3].parse()?;
    let height: u32 = args[4].parse()?;
    let components: u16 = args[5].parse()?;
    if width == 0 || height == 0 || width > 4096 || height > 4096 || !(1..=4).contains(&components)
        || input.len() != width as usize * height as usize * components as usize {
        return Err("invalid U8 input geometry".into());
    }
    let reversible = match args[6].as_str() { "lossless" => true, "lossy" => false, _ => return Err("invalid mode".into()) };
    let ratio: f32 = args[7].parse()?;
    if !ratio.is_finite() || (!reversible && ratio <= 1.0) { return Err("lossy ratio must exceed one".into()); }
    let view = ImageView { width, height, flip_vertical: false, samples: ImageSamples::Interleaved {
        samples: &input, components, row_stride: width as usize * components as usize,
    }};
    let mut params = EncodeParams::default();
    params.reversible = reversible;
    params.mct = components >= 3;
    params.layer_ratios = vec![if reversible { 0.0 } else { ratio }];
    params.resolutions = Some((32 - width.min(height).leading_zeros()).min(6) as u8);
    let encode = || -> Result<Vec<u8>, neo_j2k::Error> {
        // Fresh encoder; copy to the same caller-owned output contract as the DLL actor.
        let mut encoder = Encoder::new();
        Ok(encoder.encode(&view, &params)?.to_vec())
    };
    let reference = encode()?;
    std::fs::write(&args[2], &reference)?;
    println!("{{\"ready\":true,\"bytes\":{}}}", reference.len());
    std::io::stdout().flush()?;
    for line in std::io::stdin().lock().lines() {
        let values: Vec<usize> = line?.split_whitespace().map(str::parse).collect::<Result<_,_>>()?;
        if values.len() != 2 || !(1..=100000).contains(&values[0]) || values[1] > 1000 { return Err("invalid batch".into()); }
        if encode()? != reference { return Err("codestream changed before timing".into()); }
        for _ in 0..values[1] { std::hint::black_box(encode()?); }
        let start = std::time::Instant::now();
        for _ in 0..values[0] { std::hint::black_box(encode()?); }
        let us = start.elapsed().as_secs_f64() * 1e6 / values[0] as f64;
        if encode()? != reference { return Err("codestream changed after timing".into()); }
        println!("{{\"us\":{us:.9},\"validated\":true}}");
        std::io::stdout().flush()?;
    }
    Ok(())
}
