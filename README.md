<!-- SPDX-License-Identifier: BSD-2-Clause -->
<!-- Copyright (c) 2026, Anne Skydancer (neo-j2k) -->

# neo-j2k in Rust

A JPEG 2000 codec library written natively in Rust: Part 1 decoding of J2K, JP2 and JPH, and encoding
with lossless 5/3 and irreversible 9/7 wavelets. It is the Rust counterpart of the C++ library
[neo-j2k](https://github.com/anne-skydancer/neo-j2k) and implements the same core codec. It is not a
wrapper: the crate `neo-j2k` has no build script, no C or C++, no `-sys` crate and no FFI, in itself or in
its dependency tree; it has no runtime dependency at all. The crate forbids `unsafe` code, including in
its `simd` module; its lane kernels use safe Rust arrays and slices.
The C++ library is the crate's oracle: the tests compare this crate's output against it, and the port
targets the same samples, statuses, messages and encoded bytes for the same inputs, on every executor and
at both CPU levels. The C++ appears only in the test-only crate `neo-j2k-oracle`, a dev-dependency that is
never published. The native-Rust check below verifies this directly.

The decoder's limits (`Limits`) bound the work and the memory a codestream can ask for; a limit set to zero
is unlimited. The encoder is a one-tile
encoder that the host can parallelize with a borrowed executor; the crate creates no private threads.

Licence: BSD-2-Clause ([License](#license)). Paths below are relative to the repository root.

## What it covers

| Crate | What | Published |
|---|---|---|
| `neo-j2k/` | native J2K and JP2/JPH decoding and the one-tile JPEG 2000 encoder | release crate |
| `neo-j2k-testkit/` | the Rust side of the C++ harness in `tests/common`: requests and outcomes, the host application's request rules, `nj2k_diff`'s digests and reference tables, the codestream scanner, the PGX and baseline TIFF conformance readers, a test pool executor. Pure Rust, no dependency | never |
| `neo-j2k-bench/` | the Tier-1 benchmark: TSC cycles of the decoder's and the encoder's code-block entry points, driven by `tools/bench_tier1.py` ([doc/bench.md](doc/bench.md)). It is, besides the oracle and the fuzz crate, a crate that holds `unsafe` (the cycle counter, thread affinity), and has no dependency but the codec and the test kit | never |
| `neo-j2k-oracle/` | the C++ neo-j2k, OpenJPEG at the oracle's pin and the C++ harness, built by CMake and linked through the test-only shim (`neo-j2k-oracle/shim`), behind a safe interface | never |

`archive/rust/` preserves the final embedded Rust workspace moved from the C++ repository. It is a
historical snapshot, not a workspace member; the maintained and publishable crate is `neo-j2k/`.

The decoder supports the five progression orders, POC, packed packet headers, reduced and
layer-limited output, and partial inputs. It can return reusable planar samples or write
into planar or interleaved caller buffers. JP2 palette and channel metadata can be applied
to planar output through `Jp2Channels::Apply`.
`Decoder::decode_into_i32` can decode a matching single tile directly into tight, top-down
caller planes, one per selected component, without allocating another image-sized plane.

`Decoder::decode_from` reads from `std::io::Read`. It validates the header and working-memory
limits before buffering the tile data. Set `StreamOptions::length` to the advertised byte length
and `StreamOptions::seekable` when the source allows codestream look-ahead. The buffer ends at
the declared stream length or the end of the JP2/JPH codestream box, whichever comes first.
Use `Decoder::read_header_from` to inspect the header or select a reduce factor before resuming
from the same reader with `DecodeStream::decode` or `DecodeStream::decode_into`.

The encoder takes planar or interleaved unsigned 8-bit samples. It writes a J2K codestream
with one tile, RLCP progression and 64 × 64 code-blocks, using lossless 5/3 or irreversible
9/7 wavelets with optional quality layers. Use `Encoder::encode_to` to write the codestream to a
`std::io::Write`, with a caller-chosen buffer size and support for short writes. A host executor can
parallelize component wavelets and Tier-1 code-block encoding; the crate creates no private threads.

## Build and use

### Toolchain

The workspace pins its compiler in `rust-toolchain.toml`:

```toml
[toolchain]
channel = "1.100.0"
components = ["rustfmt", "clippy"]
profile = "minimal"
```

Edition 2024, `rust-version = "1.100"`. From the workspace root, `rustup toolchain install` installs it.

Only Miri and the fuzzers use a nightly, pinned by date in `nightly-toolchain`
(`nightly-2026-11-03`, rustc 1.101.0-nightly 1c3a65069, Miri available for Linux and Windows); never
the library or its tests. The fuzz workspace uses cargo-fuzz 0.13.2.

```
rustup toolchain install nightly-2026-11-03 --profile minimal --component miri,rust-src
```

### Using the library

```rust
use neo_j2k::{Decoder, DecoderConfig, Error, Limits, ReducePolicy};

fn dimensions(codestream: &[u8]) -> Result<(u32, u32), Error> {
    let mut decoder = Decoder::new(DecoderConfig {
        limits: Limits {
            max_tiles: 1024,
            max_decoded_side: 2048,
            max_memory: 256 << 20,
            ..Limits::default()
        },
        reduce_policy: ReducePolicy::Clamp,
        ..DecoderConfig::default()
    });
    decoder.read_header(codestream)?;
    let components = decoder.decoded_dimensions()?;
    Ok((components[0].width, components[0].height))
}
```

The decoder reads up to the first tile-part and caches the validated header prefix. Use
`Format::Jp2` for JP2 and JPH containers. An incomplete header reports `ErrorKind::NeedData`
so the caller can retry with more bytes.

When comparing Rust and C++ decodes, set the same reduction policy on both sides.
`ReducePolicy::Exact` is the default and returns a limit error if the requested
factor is unavailable. Use `ReducePolicy::Clamp` on both sides for viewer-style
requests that may use the coarsest available resolution. Record the requested
factor from your configuration and the effective factor from the decoded
component's `ComponentInfo::reduce` (C++ `nj2k_image_comp_t::factor`).

For a `Read` input, use `Decoder::read_header_from` with `StreamOptions` to obtain a
`DecodeStream`. It keeps the reader positioned after the header and lets the caller inspect
dimensions or choose a reduce factor before decoding. Supply the byte length for a complete
decode or a JP2/JPH header read. `DecodeStream::decode_into` writes to caller buffers.

Use `decoded_dimensions_for` on `Decoder` or `DecodeStream` to check the working-memory estimate
for a component selection. It returns geometry for every codestream component. Pass the selection
again in `DecodeParams::components` when decoding.

After reading the header, `Decoder::codestream_coding` borrows the tile defaults and component
coding settings from the parsed header. Use `component(index)` to inspect the effective
code-block and precinct sizes, quantization, wavelet, and ROI shift for that codestream component.

```rust,no_run
use neo_j2k::{DecodeParams, Decoder, DecoderConfig, Error};

fn decode_first_component(data: &[u8]) -> Result<Vec<i32>, Error> {
    let mut decoder = Decoder::new(DecoderConfig::default());
    let image = decoder.decode(data, DecodeParams::default())?;
    Ok(image.components[0].samples().to_vec())
}
```

`Decoder::decode_into_i32` accepts tightly packed `I32Plane` buffers and can use them for
reconstruction of a single tile that matches the image. Those buffers may be partially modified
if decoding fails. `Decoder::decode_into` also accepts byte buffers with explicit row and
sample strides for U8, U16, and I32 output.

```rust,no_run
use neo_j2k::{EncodeParams, Encoder, Error, ImageSamples, ImageView};

fn encode_rgb(width: u32, height: u32, rgb: &[u8]) -> Result<Vec<u8>, Error> {
    let mut encoder = Encoder::new();
    let image = ImageView {
        width,
        height,
        flip_vertical: false,
        samples: ImageSamples::Interleaved {
            samples: rgb,
            components: 3,
            row_stride: width as usize * 3,
        },
    };
    Ok(encoder.encode(&image, &EncodeParams::default())?.to_vec())
}
```

Use `Encoder::encode_to` for a `Write` output. `encode_and_update` and `encode_to_and_update`
also return the effective layer ratios and codestream size cap through the caller's `EncodeParams`.

`EncodeParams::extra_options` accepts the core encoder's `PLT=NO`, `TLM=NO`, and `GUARD_BITS=2`.
The encoder checks these options after setup, before writing the main header.
Set `EncodeParams::executor` to a host scheduler to enable multi-core encoding. Images below
128 × 128 samples per component remain serial because dispatch overhead is not beneficial there.

`Decoder::set_limits` changes the resource limits for subsequent requests. The decoder checks the
header again under the new limits and can reuse its working buffers.
`Decoder::statistics` exposes the codec's budget and arena accounting. Use
`Decoder::set_retained_bytes` to cap the reusable native buffers that survive a decode and
`Decoder::retained_work_bytes` to read their live capacity. A host can lend its executor through
`DecodeParams::executor` for large tiles. Small requests stay serial.

`DecodeParams::default()` uses non-strict decoding for partial texture downloads. A cut
packet contribution discards the affected code-block's earlier contributions and those of
subsequent code-blocks in that packet, matching upstream OpenJPEG's partial reconstruction.
Set `DecodeParams::strict` to `true` when incomplete codestreams must be rejected.

`Limits` fields set to zero are unlimited, and `Limits::default()` has no limit. The crate also provides
named limit profiles; see [Example implementations](#example-implementations).

### Features

```
cargo build --release -p neo-j2k
cargo build --release -p neo-j2k --no-default-features --features std
```

| Feature | Default | What it does |
|---|---|---|
| `std` | yes | required in this version (reserved for a later `no_std` + `alloc` build) |
| `encode` | yes | the native JPEG 2000 encoder, including borrowed-executor parallelism |
| `simd` | yes | safe sample rounding and fixed-width lane kernels for x86-64 builds |
| `opensim` | yes | the OpenSim limit profile, as the C++'s `NJ2K_PROFILE_OPENSIM` |
| `bench-internals` | no | not API: the two Tier-1 entry points (decode a code-block, encode a code-block) that `neo-j2k-bench` times, hidden from the documentation; implies `encode` ([doc/bench.md](doc/bench.md)) |

The workspace's release profile (`lto = "fat"`, `codegen-units = 1`, `panic = "unwind"`) applies to
its tests, tools and benches; a program that depends on the crate uses its own profile.

### Target CPU

The crate selects kernels at compile time, as in the C++ (decision D8).

| Build | How | Kernels |
|---|---|---|
| baseline x86-64 | the default | scalar with safe sample rounding |
| x86-64-v3 (AVX2) | `RUSTFLAGS="-C target-cpu=x86-64-v3"`, or in the consumer's `.cargo/config.toml`: `[build] rustflags = ["-C", "target-cpu=x86-64-v3"]` | safe lane kernels in `mod simd`, optimized for the selected target |

The parity suite runs at both CPU levels. The port preserves the C++ floating-point operation order.
Calls into Rust, including jobs passed to a host executor, require the standard floating-point
control settings for the Rust target. On x86-64 this includes round-to-nearest-even and gradual
underflow.
`f32::mul_add` and `f64::mul_add` are denied (`clippy.toml`). Use separate target folders so the two
builds do not rebuild each other:

```
cargo test --release --workspace                                                    # baseline
RUSTFLAGS="-C target-cpu=x86-64-v3" CARGO_TARGET_DIR=target-v3 cargo test --release --workspace
```

(PowerShell: `$env:RUSTFLAGS = "-C target-cpu=x86-64-v3"; $env:CARGO_TARGET_DIR = "target-v3"`.)

### Windows and Linux

| | Windows | Linux |
|---|---|---|
| Rust target | `x86_64-pc-windows-msvc` | `x86_64-unknown-linux-gnu` |
| C++ for the oracle | Visual Studio 2026 (MSVC 14.5x) and CMake 4.2+ (the `windows-msvc` preset's generator); no developer prompt needed | GCC 15 (`CC=gcc-15 CXX=g++-15`), or Clang with `linux-clang`; Ninja; the LTS job: Ubuntu 24.04 with GCC 14 |
| C runtime | the dynamic CRT (`/MD`), as Rust's MSVC target; never `+crt-static` with the oracle | glibc; the link manifest adds `stdc++`, `m`, `pthread`, `dl` |
| Temporary files | `TEMP`/`TMP` and `NJ2K_TEST_TMP` | `TMPDIR` and `NJ2K_TEST_TMP` |
| Miri | works (it interprets; no oracle) | the CI job runs here |

CI (`.github/workflows/ci.yml`) runs formatting, Clippy, documentation, native-package checks, and the tests that do not need
the external C++ oracle. Differential tests use `NJ2K_ORACLE_DIR` or `NJ2K_CPP_SOURCE` as described
above. See the [Rust port design](doc/rust.md) for implementation notes.

## Standards conformity

The native Rust `neo-j2k` crate conforms to **ISO/IEC 15444-1 / ITU-T Rec. T.800** (JPEG 2000 Part 1 core coding
system) within its declared scope, qualified **directly in pure safe Rust** (`#![forbid(unsafe_code)]`, zero
runtime dependencies, `NJ2K_ORACLE_NO_BUILD=1`) under the procedures and tolerances of **ISO/IEC 15444-4:2024 /
ITU-T Rec. T.803 (02/2024)** (`neo-j2k/tests/conformance.rs`, [doc/compliance.md](doc/compliance.md)):

| Area | Standard / Clause | Conformity status |
|---|---|---|
| **Part 1 Decoder — Class 0** | ISO/IEC 15444-1; T.803:2024 Tables A.1, C.4 & C.5 | **Conforming — Profile 0 & Profile 1** (`26 / 26` test points pass directly in Rust) |
| **Part 1 Decoder — Class 1** | ISO/IEC 15444-1; T.803:2024 Tables A.1, C.6 & C.7 | **Conforming — Profile 0 & Profile 1** (`23 / 23` codestreams, 44 planes pass directly in Rust; `1T == 4T` `Executor` bit-exact) |
| **JP2 File-Format Reader** | ISO/IEC 15444-1 Annex I; T.803:2024 Annex G | **Conforming within declared scope** (`9 / 9` `file1..file9.jp2` box/codestream checks; `Peak = 0, MSE = 0.0000` vs Table G.1 limits `Peak <= 4, MSE <= 1.0` on sRGB, 8/12-bit greyscale & `pclr`/`cmap` palette; `cdef` channel mapping; raw ICC/`sYCC` metadata surfaced via `Decoder::color_profile` to the host colour pipeline) |
| **Part 1 Encoder (`encode`)** | ISO/IEC 15444-1; T.803:2024 Annex D | **Conforming within declared operating envelope** (single-tile RLCP, `64 × 64` code-blocks, 8-bit unsigned `1..=8` components up to `4,096 × 4,096`, reversible `5/3` & multi-layer irreversible `9/7`, RCT/ICT; `108 / 108` native Annex D matrix + OpenJPEG 2.5.4 byte-identity checks, `1T == 4T` byte-exact) |
| **Parts 2, 9 & 15 (Extensions, JPIP, HTJ2K)** | ISO/IEC 15444-2 / -9 / -15 | Outside current scope (cleanly refused with `ErrorKind::Unsupported`) |

- **Resource profiles**: Conformity is evaluated and claimed with `Limits::default()` (all resource caps `0` /
  unlimited), satisfying all T.803 Table A.1 Class 0 and Class 1 guarantees (`>= 2,048 × 2,048`, `>= 4` output
  components, `>= 255` quality layers, `>= 7` decomposition levels, `>= 12`-bit reversible precision, `>= 15` decoded
  bit-planes). Opt-in host profiles (`Limits::SECOND_LIFE`, `Limits::OPENSIM`) are application security caps for
  untrusted texture streaming and are kept separate from standards qualification.
- **Full ICS & measured error tables**: See [doc/compliance.md](doc/compliance.md) for the Annex E/F Implementation
  Compliance Statement, per-stream Class 0/1/Annex G Peak and MSE measurements, optional Class 1HF (`hifi_p1_02.j2k`)
  hook, and standards-oriented departures from OpenJPEG ([doc/departures.md](doc/departures.md)).

## Correctness evidence

### Tests and the C++ oracle

The tests that compare with the C++ link it through `neo-j2k-oracle`. Its `build.rs` finds the C++ in
this order:

1. `NJ2K_ORACLE_DIR`: an existing CMake build folder of the C++
   [neo-j2k repository](https://github.com/anne-skydancer/neo-j2k), configured with
   `-DNJ2K_BUILD_RUST_SHIM=ON` (off by default) and this repository's
   `neo-j2k-oracle/shim` supplied as `NJ2K_RUST_SHIM_SOURCE`, with the target `nj2k_rust_shim` built. The build
   folder's link manifest, `nj2k-rust-shim-<config>.txt`, names the libraries (`nj2k_rust_shim`,
   `nj2k_test_common`, `nj2k_oracle`, `neoj2k_static`) and, on Linux, the C++ runtime:

   ```
   cmake --preset windows-msvc -DNJ2K_BUILD_RUST_SHIM=ON -DNJ2K_RUST_SHIM_SOURCE=/path/to/neoj2k-rust/neo-j2k-oracle/shim
   cmake --build --preset windows-msvc --target nj2k_rust_shim    # /fp:precise /arch:AVX2; -ffp-contract=off -fno-fast-math
   NJ2K_ORACLE_DIR=/path/to/neo-j2k/build/windows-msvc cargo test --release --workspace
   ```

2. Otherwise set `NJ2K_CPP_SOURCE` to a checkout of the C++ repository. CMake configures and
   builds that checkout into the build script's `OUT_DIR`
   (`cmake-<preset>`), with the preset `NJ2K_ORACLE_PRESET` (default `windows-msvc` on Windows,
   `linux-gcc` elsewhere) and only the static library, the oracle, the harness and the shim
   (`-DNJ2K_BUILD_TESTS=OFF -DNJ2K_BUILD_TOOLS=OFF -DNJ2K_BUILD_BENCH=OFF -DNJ2K_BUILD_SHARED=OFF
   -DNJ2K_BUILD_RUST_SHIM=ON`). A change under `src/`, `include/`, `oracle/`, `tests/common/`,
   `cmake/` or the shim runs CMake again; it rebuilds what changed.

**The twin pins a specific C++ revision.** This crate is version 0.1.3 and its oracle is the C++ neo-j2k
0.1.3 API with the coordinated partial-input and sparse-decode fixes and the encode/decode hot-path and multi-threaded scaling optimizations of neo-j2k PRs #44–#48 (including T.803:2024 conformance and PGX CRLF parity), at commit
`672ef09d428fb92b1a3d4cf8a466edbf9d15622c`. CI checks out exactly that revision, so a later
C++ `main` cannot silently change the oracle. The `cpp_release` test checks the library version;
the size-table test checks the shared arena layouts. A local C++ checkout with the same version
can still differ from the pinned source, so reproducible comparisons must use the exact commit.
Update the workflow pins and this note together when coordinating another C++ change.

The default C++ test configuration is `RelWithDebInfo` (`NJ2K_ORACLE_CONFIG`), with the dynamic
C runtime (`/MD`) that Rust's MSVC target uses. The three-way benchmark below selects `Release`.

```
cargo test --release --workspace                                    # every test, the differential ones included
cargo test --release -p neo-j2k-testkit                             # the test kit alone: no C++
cargo test --release -p neo-j2k-oracle --test differential          # the test kit against the C++ harness, R0's gates
cargo clippy --workspace --all-targets --all-features -- -D warnings
cargo fmt --all --check
```

| Variable | Use |
|---|---|
| `NJ2K_ORACLE_DIR` | a CMake build folder holding the oracle libraries (above) |
| `NJ2K_CPP_SOURCE` | a checkout of the external C++ neo-j2k repository at the coordinated **0.1.3 API revision** (commit `672ef09d428fb92b1a3d4cf8a466edbf9d15622c`), used when `NJ2K_ORACLE_DIR` is not set |
| `NJ2K_ORACLE_PRESET` | the CMake preset `build.rs` uses when it builds the oracle itself |
| `NJ2K_ORACLE_CONFIG` | the configuration of the oracle's build (default `RelWithDebInfo`) |
| `NJ2K_ORACLE_NO_BUILD` | `1`: no C++ build and no link, for commands that compile without linking (`cargo clippy`, `cargo doc`, `cargo metadata`); a test build then fails to link |
| `NJ2K_TESTDATA` | the fetched conformance data (`python -I tools/fetch_testdata.py`). Add `--all` to fetch the non-regression data too. |
| `NJ2K_DAMAGED_FILES` | an optional local directory or text file list of damaged codestreams for differential replay |
| `NJ2K_TEST_TMP` | the folder for the tests' temporary files, e.g. the repository's Defender-excluded `.fixture-tmp`; also set `TEMP`/`TMP` (Windows) or `TMPDIR` (Linux) to it for the C++ |

The tests never open a dialog: panics and assertion output go to stderr, and the oracle sends the C
runtime's reports to the console (`console_reports()`) before its first call.

#### Header parity

`neo-j2k/tests/header_parity.rs` compares header and sizing results with the C++ on the generated
codestream corpus, selected prefixes and JP2 containers, including the conformance files when
`NJ2K_TESTDATA` is set. It checks the reference-grid bounds, tile layout, component geometry,
reduce policies, limits, and header arena reservations. Targeted cases also compare diagnostics
in order.

#### Pixel and byte parity

The release tests compare native Rust pixel planes and statuses against the C++ decoder on whole
codestreams, small prefixes, reduced and layer-limited output, and packed packet headers. They
compare the encoder's bytes against the C++ on the generated image and settings matrix.
The local [fuzz targets](fuzz/README.md) cover decode, round trips and differential comparison.

The native ISO/IEC 15444-4:2024 conformance suite (`neo-j2k/tests/conformance.rs`) qualifies the
pure-Rust codec directly against the normative Class 0 (26/26), Class 1 (23/23, 1T & 4T), in-scope
Annex G JP2, and Annex D encoder (108/108) checks without linking C or C++ (`NJ2K_ORACLE_NO_BUILD=1`;
see [doc/compliance.md](doc/compliance.md)):

```sh
python -I tools/fetch_testdata.py
NJ2K_ORACLE_NO_BUILD=1 NJ2K_TESTDATA=.testdata/openjpeg-data cargo test --release --locked -p neo-j2k --test conformance
```

The native reference replay compares hashes from Rust decoding against the committed OpenJPEG
tables. It checks the documented empty packed-header tile departure separately. Set
`NJ2K_ORACLE_NO_BUILD=1` to run the standard table without linking the C++ oracle.

```sh
cargo test --release --locked -p neo-j2k --test reference_replay
```

Use `-- --ignored --exact nightly_reference_cuts` with the same command for the extended table.

When `NJ2K_TESTDATA` points at the fetched OpenJPEG data, the pixel tests compare every conformance
and available non-regression codestream at reduce levels 0 to 5. The damage tests mutate the
generated corpus's headers and packet bodies, cut streams at decoder boundaries, and retry with
clean input in the same decoder. They compare exact statuses and decoded samples at reduce 0
and 5 in both strict and non-strict mode under the `Limits::SECOND_LIFE` profile (see [Example implementations](#example-implementations)).

Set `NJ2K_DAMAGED_FILES` to replay additional local inputs with the same options. Run from the workspace root:

```sh
cargo test --release --locked -p neo-j2k --test decode_options -- --nocapture
```

#### Tier-1 against the C++

The C++ Tier-1 is the oracle block by block and decision by decision, through the shim's Tier-1 entries
(`neo-j2k-oracle/shim/shim_t1.cpp`, `neo-j2k-oracle/src/tier1.rs`): the decoder's `t1_decode_cblk` and the store into a
tile buffer, the encoder's `enc_t1_encode` and its commit, and the MQ decoder's decision (`t1_mq.h`) and the MQ encoder
(`enc_mq.h`) driven on registers and byte strings the test sets. The tests are unit tests of the crate
(`cargo test --release -p neo-j2k --lib`) and need `NJ2K_CPP_SOURCE`, which also supplies the vectors:

- every committed decoder vector (3,927 code-blocks, `tests/vectors/t1`) and the six bench dumps (2,034 blocks,
  `tests/vectors/t1_bench`) of the C++ checkout, decoded by Rust and by the C++ and compared coefficient by coefficient,
  in both stores (5/3 and 9/7); the checkout is read, never copied here (`neo-j2k-testkit/src/mqng.rs` reads the
  "MQNG" files); with `NJ2K_T1_VECTORS` naming the C++'s full dump set (37,424 blocks, not committed) that is run too;
- the C++ decoder tests' other block sets: segments longer than the bytes (`test_overlong`, lengths up to 0xFFFFFFFF),
  a raw segment holding a cleanup pass (`test_raw_cleanup`), tiny blocks over every sign and significance pattern of a
  column (`test_split`, 5.8 million blocks here, 3.84 million in the C++, trimmed in the normal run and complete in
  nightly with the count of the patterns it must see), blocks stored into a tile buffer of another stride and offset,
  and the store alone around every ROI threshold; not mirrored: the table and AGG-run tests of the C++ (`test_tables`,
  `test_agg_run`), which check its own reformulations;
- generated code-blocks as `tests/unit/t1_unit.cpp` and `tests/unit/enc_t1_unit.cpp` draw them: every size 1..64 x 1..64
  (partial stripes included), the edge sizes in all 64 code-block styles and 4 orientations, the long shapes (1024 x 4
  and the like), hostile bit-planes and ROI shifts, segments longer than the bytes, split chunks, both wavelets; for the
  encoder blocks of every bit-plane count 0 to 25 with INT32_MIN, compared pass by pass (rate, length, termination,
  distortion bit for bit) and byte by byte;
- the MQ coders decision by decision: random streams (the decoder's bits and registers, the encoder's registers after
  every decision, at short buffer capacities too), the single decisions of the C++ unit tests, from every state at the
  intervals around the exchange and renormalisation edges, and the encoder's flush from registers around its boundary
  (`c | 0xFFFF == c + a`). The streams are compared with the shim's restatement of the C++'s start of a coder (INITDEC is
  local to `src/t1.cpp`; `shim_t1.cpp` says so), the code-block tests with the real one. The normal run takes the
  trimmed enumeration: 6.5 million decoder decisions (every 17th interval and the edges, as the C++ unit test's default)
  and 19 million encoder decisions (every 4th interval, and every combination at the edges), in a few seconds.

The long runs are `#[ignore]`d tests named `nightly_*`, run by `nightly.yml` (job `tier1-sweeps`, at both CPU levels)
or by hand:

```
NJ2K_CPP_SOURCE=/path/to/neo-j2k cargo test --release --locked -p neo-j2k --lib -- --ignored nightly_
```

They take every interval of the MQ decoder's single decisions (443 million; the C++'s count of 887 million visits each
interval twice) and every combination of the MQ encoder's (4.4 billion), on every thread, and many more generated
blocks. The fuzz target `t1` compares the decoder's Tier-1 with the C++ on inputs of any bytes
([fuzz/README.md](fuzz/README.md)). Not compared: the encoder's coefficient preprocessing alone over all 2^32 inputs
(the C++'s `enc_preprocess` is not in the shim; the extremes go through the encoder's blocks).

#### Oracle and harness checks

- **The size table** (`neo-j2k/src/mem/layout.rs`): the twin's copy of `sizeof` and `alignof` of the
  35 C++ types the arenas hold equals the C++ compiler's, row for row, on every CI platform (MSVC,
  GCC 15, GCC 14). Types defined inside a `.cpp` file (`decode.cpp`'s `TileWalk`, `t2.cpp`'s
  `PiResolution` and `PiComp`, `encode.cpp`'s `T1Job`) cannot be measured from outside it; the stage
  that transcribes their unit adds them with a C++ accessor.
- **The digests** (`neo-j2k-testkit/src/digest.rs`): three named lines of
  `corpus/generated/oracle-reference.tsv` (`cblk_32x16_97.j2k` whole in plain and viewer mode, and
  its cut digest at step 13), then every whole-file line of the table (every corpus file in plain and
  viewer mode at reduce 0-5), recomputed in Rust from the oracle's planes, and each hash equal to the
  C++ harness's own.
- **The harness's rules and readers**: the host application's request rules (the viewer's, see [Example implementations](#example-implementations)), the scanner (every corpus file, fuzz seed,
  regression and bomb, and every prefix of those up to 4 KB) and the PGX reader give the C++'s
  results.

#### The C++ harness's FNV basis

The harness's `Fnv64` starts from 1469598103934665603, FNV-1a's published offset basis
(14695981039346656037) with its last digit dropped. Every reference table and digest is built on it,
so the test kit keeps it; it is not a published FNV-1a hash.

### The native-Rust check

```
python -I tools/check_rust_native.py
```

From `cargo metadata` and `cargo package --list` it checks that `neo-j2k`'s normal and build
dependency graph (dev-dependencies left out) holds no crate with a build script, a `links` key, a
`-sys` name or a C/C++ build or binding helper, and not the oracle crate; that the crate itself has
no build script; that the package holds Rust sources, manifests, readme and licence files only; and
that the crate's sources hold no FFI (`extern "C"`, `#[link]`, `#[no_mangle]`, `#[export_name]`), no
`unsafe` anywhere in the crate's sources, no `static mut` and no `thread_local!`. The crate also
enforces `#![forbid(unsafe_code)]`, so a module cannot relax the compiler's safety-code lint.
`cargo deny check` (with
`deny.toml`, cargo-deny 0.20.2 in CI) checks the licences, advisories and sources of the whole
workspace's graph and bans the C/C++ helper crates outright.

### Miri

Miri checks the Rust unit tests, the host job dispatcher with two threads, and small decoder
requests across all reduce levels, including retries after incomplete input. The AVX2 pass
exercises the wavelet, colour, Tier-1 sample stores and packed output kernels. The oracle's
build script does nothing under Miri.

```
cargo +nightly-2026-11-03 miri setup
NJ2K_ORACLE_NO_BUILD=1 cargo +nightly-2026-11-03 miri test -p neo-j2k-testkit -p neo-j2k --lib
NJ2K_ORACLE_NO_BUILD=1 cargo +nightly-2026-11-03 miri test -p neo-j2k --test miri_decode --locked
NJ2K_ORACLE_NO_BUILD=1 RUSTFLAGS="-C target-feature=+avx2" CARGO_TARGET_DIR=target-miri-avx2 \
  cargo +nightly-2026-11-03 miri test -p neo-j2k --lib --locked -- avx2_ interleaved_targets_match_plane_writes_at_every_channel_count
```

## Performance

Measured on **2026-12-12** on an AMD Ryzen 9 9950X3D (Windows x64) across 1-thread (`1T`) and
4-thread (`4T`) execution:
- **`neoj2k-rust`** (`fc35c8f`, v0.1.3): `#![forbid(unsafe_code)]`, `rustc 1.100.0` Release
  (`target-cpu=x86-64-v3`, `lto = "fat"`, `codegen-units = 1`), `Decoder::decode_into` (`U8` planes)
  with a persistent 4-thread `rayon` executor.
- **`neo-j2k` C++** (`813408c`, v0.1.3): MSVC Release (`/O2 /arch:AVX2`), native `nj2k_*` API
  (`neoj2k_static.lib`) into preallocated planar `U8` buffers with a persistent 4-thread executor.
- **`OpenJPEG 2.5.4`**: pinned reference build (`nj2k_oracle.lib`, MSVC `/O2 /arch:AVX2`,
  `opj_codec_set_threads`).
- **`KDU 8.6.1`**: embedded Kakadu 8.6.1 (`set_fast` viewer path) recovered from upstream
  Firestorm 81788 (`LLImageJ2CKDU`). Upstream Firestorm runs single-threaded per image (`1T` only),
  so `4T` speedups vs KDU compare 4-thread `neoj2k-rust` / `neo-j2k` against KDU's `1T` per-image
  time.

All timings are **median milliseconds** across 5 timed batched rounds (3 rounds at `2,048²`–`4,096²`)
in persistent worker processes with rotated codec execution order per bucket; fresh codec instances
are created and destroyed on every iteration. Lower is faster.

### Decode (`strict = false`, planar `U8`)

| Input | Threads | OpenJPEG 2.5.4 | KDU 8.6.1 (1T) | neo-j2k C++ | neoj2k-rust | Rust vs OPJ / KDU |
|---|---:|---:|---:|---:|---:|---:|
| Synthetic 32 × 32 RGBA, 9/7 (20:1) | 1T | 0.0382 | 0.109 | 0.0167 | **0.0148** | 2.58× / 7.34× |
| Synthetic 64 × 64 RGBA, 9/7 (20:1) | 1T | 0.0829 | 0.139 | **0.0491** | 0.0550 | 1.51× / 2.53× |
| Synthetic 256 × 256 RGBA, 9/7 (20:1) | 1T | 1.949 | 1.595 | **1.154** | 1.304 | 1.49× / 1.22× |
| Synthetic 1,024 × 1,024 RGBA, 9/7 (20:1) | 1T | 35.66 | 22.21 | **18.81** | 20.33 | 1.75× / 1.09× |
| Synthetic 4,096 × 4,096 RGBA, 9/7 (20:1) | 1T | 625.48 | **338.53** | 352.72 | 340.34 | 1.84× / 0.99× |
| Synthetic 512 × 512 RGBA, 9/7 (20:1) | 4T | 5.129 | 6.090 | **1.955** | 2.206 | 2.32× / 2.76× |
| Synthetic 1,024 × 1,024 RGBA, 9/7 (20:1) | 4T | 17.77 | 22.21 | **6.500** | 8.247 | 2.16× / 2.69× |
| Synthetic 2,048 × 2,048 RGBA, 9/7 (20:1) | 4T | 74.60 | 85.99 | **28.60** | 31.76 | 2.35× / 2.71× |
| Synthetic 4,096 × 4,096 RGBA, 9/7 (20:1) | 4T | 305.90 | 338.53 | **127.55** | 139.53 | 2.19× / 2.43× |
| Synthetic 128 × 128 RGBA, 5/3 lossless | 1T | 3.614 | 3.602 | **2.249** | 2.488 | 1.45× / 1.45× |
| Synthetic 1,024 × 1,024 RGBA, 5/3 lossless | 1T | 195.08 | 188.69 | **122.86** | 134.22 | 1.45× / 1.41× |
| Synthetic 128 × 128 RGBA, 5/3 lossless | 4T | 1.689 | 3.602 | **0.722** | 0.888 | 1.90× / 4.06× |
| Synthetic 256 × 256 RGBA, 5/3 lossless | 4T | 4.577 | 12.99 | **2.462** | 3.108 | 1.47× / 4.18× |
| Synthetic 1,024 × 1,024 RGBA, 5/3 lossless | 4T | 54.48 | 188.69 | **33.60** | 41.04 | 1.33× / 4.60× |
| Synthetic 4,096 × 4,096 RGBA, 5/3 lossless | 4T | 885.07 | 2,849.25 | **557.30** | 635.12 | 1.39× / 4.49× |
| CC0 1,024 × 1,024 RGBA, 9/7 (20:1) | 1T / 4T | 40.17 / 18.43 | 25.83 | **19.23 / 6.368** | 21.81 / 9.231 | 2.00× / 2.80× (4T) |
| CC0 4,096 × 4,096 RGBA, 9/7 (20:1) | 1T / 4T | 688.50 / 311.83 | 394.98 | 352.98 / **119.87** | **347.06** / 147.57 | 2.11× / 2.68× (4T) |
| Viewer cache 256 × 256 RGBA | 1T / 4T | 2.118 / 1.656 | 1.551 | **1.265** / 0.931 | 1.283 / **0.886** | 1.87× / 1.75× (4T) |
| Viewer cache 1,024 × 1,024 RGBA | 1T / 4T | 43.35 / 19.71 | 25.84 | **20.21 / 6.810** | 22.84 / 9.844 | 2.00× / 2.62× (4T) |
| Viewer cache 2,048 × 2,048 RGBA | 1T / 4T | 277.66 / 88.89 | 116.59 | 113.84 / **36.92** | **107.00** / 55.16 | 1.61× / 2.11× (4T) |

CC0 RGBA inputs are Lanczos-scaled from Wikimedia Commons *Venus globe - transparent background*
(`4,096 × 4,096` RGBA, NASA public domain, SHA-256 `894aa18eda6c…`); viewer-cache rows report the
geometric mean across percentile-sampled RGBA textures from a local Second Life viewer cache.

### Encode (RLCP, 64 × 64 code-blocks, MCT, 1 layer)

`neoj2k-rust`, `neo-j2k` C++, and OpenJPEG 2.5.4 produce byte-identical codestreams.

| Input | Threads | OpenJPEG 2.5.4 | KDU 8.6.1 (1T) | neo-j2k C++ | neoj2k-rust | Rust vs OPJ / KDU |
|---|---:|---:|---:|---:|---:|---:|
| Synthetic 64 × 64 RGBA, 9/7 (20:1) | 1T | 1.469 | 1.350 | 0.888 | **0.744** | 1.97× / 1.81× |
| Synthetic 256 × 256 RGBA, 9/7 (20:1) | 1T | 13.85 | 11.50 | 8.668 | **8.095** | 1.71× / 1.42× |
| Synthetic 1,024 × 1,024 RGBA, 9/7 (20:1) | 1T | 201.50 | 163.81 | 134.10 | **122.12** | 1.65× / 1.34× |
| Synthetic 1,024 × 1,024 RGBA, 9/7 (20:1) | 4T | 58.06 | 163.81 | 38.43 | **35.11** | 1.65× / 4.67× |
| Synthetic 4,096 × 4,096 RGBA, 9/7 (20:1) | 4T | 920.74 | 2,405.80 | 601.77 | **553.92** | 1.66× / 4.34× |
| Synthetic 1,024 × 1,024 RGBA, 5/3 lossless | 1T | 207.88 | 172.94 | 135.51 | **128.32** | 1.62× / 1.35× |
| Synthetic 1,024 × 1,024 RGBA, 5/3 lossless | 4T | 58.41 | 172.94 | 38.48 | **36.54** | 1.60× / 4.73× |
| CC0 1,024 × 1,024 RGBA, 9/7 (20:1) | 1T | 112.49 | 84.25 | 84.46 | **73.96** | 1.52× / 1.14× |
| CC0 1,024 × 1,024 RGBA, 9/7 (20:1) | 4T | 35.40 | 84.25 | 26.96 | **22.80** | 1.55× / 3.70× |
| CC0 4,096 × 4,096 RGBA, 9/7 (20:1) | 4T | 421.92 | 736.41 | 315.84 | **265.86** | 1.59× / 2.77× |

Earlier Linux single-thread / strict-mode measurements and drivers remain in the
[November 27 benchmark report](doc/benchmarks/2026-11-27-strict-modes/README.md),
[three-way driver](tools/bench_three_way/README.md), [KDU driver](tools/kdu_bench/README.md), and
dated reports under `doc/benchmarks/`.

## Example implementations

The Second Life and OpenSim viewers are the first applications that use the library; the library's
built-in limit profiles and parts of its test harness follow their requests.

- **Decoder limit profiles.** `Limits::SECOND_LIFE` holds the Second Life viewer's texture limits (1,024
  tiles, 8 components, 64 layers, 2,048 px a side at the decoded resolution, 256 MiB of working memory).
  `Limits::OPENSIM`, behind the default `opensim` feature (as the C++'s `NJ2K_PROFILE_OPENSIM`), is the same
  with 16,384 px a side.
- **The encoder.** The one-tile JPEG 2000 encoder is the one used for viewer uploads.
- **The harness.** The test kit's request rules are the viewer's. The C++ library's "viewer" and "upload"
  suites measure those application requests; they are linked below.
- **Target CPU.** The x86-64-v3 (AVX2) build is the viewer's floor.

### Performance

This repository holds no viewer-specific benchmark. The viewer measurements of the C++ library are in the
[neo-j2k C++ README](https://github.com/anne-skydancer/neo-j2k#performance).

## Scope and roadmap

Part 1 of JPEG 2000 is the core today. The other parts are intended to arrive bit by bit as modules compiled
in or out, as optional Cargo features that are off by default (the C++ library does this with its
`NJ2K_MODULE_<NAME>` CMake options). No such module feature exists yet. HTJ2K (Part 15) is a candidate first
module. No dates, no promise.

## License

`neoj2k-rust` is licensed under the [BSD 2-Clause License](LICENSE). Portions derived from
OpenJPEG retain their notices in [LICENSE.OpenJPEG](neo-j2k/LICENSE.OpenJPEG) and
[NOTICE.md](neo-j2k/NOTICE.md).
