# Corpus encode benchmark

This is an isolated, Windows x64 encoding companion to the embedded-Kakadu
decode comparison. It times **neo-j2k's OpenJPEG-ABI module, native safe Rust,
and the pinned OpenJPEG shared oracle** from original packed U8 samples.
Production codec sources and the existing decode adapter are unchanged.

**Kakadu encoding is explicitly unavailable.** The recovered, hash-pinned
Firestorm adapter verifies decoding only. This tool neither calls unverified
encoder addresses nor labels another codec as Kakadu. A future verified Kakadu
SDK encoder can join the protocol, but no Kakadu encoding performance is claimed.

## Build

Run from the `neoj2k-rust` checkout, substituting your C++ source path:

```powershell
cmake -S tools/kdu_bench/encode -B target-kdu-encode/native -A x64 -DNEOJ2K_CPP_SOURCE=C:/source/neo-j2k
cmake --build target-kdu-encode/native --config Release
$env:RUSTFLAGS = '-C target-cpu=x86-64-v3'
cargo build --release --manifest-path tools/kdu_bench/encode/rust/Cargo.toml --target-dir target-kdu-encode/rust
cmake -S C:/source/neo-j2k -B target-kdu-encode/oracle -A x64 -DNJ2K_BUILD_TESTS=OFF -DNJ2K_BUILD_TOOLS=OFF -DNJ2K_BUILD_BENCH=ON -DNJ2K_BUILD_SHARED=OFF -DNJ2K_BENCH_OPENJP2_DLL=ON -DNJ2K_MODULE_OPENJP2=ON -DNJ2K_INSTALL=OFF -DNJ2K_MSVC_STATIC_RUNTIME=ON
cmake --build target-kdu-encode/oracle --config Release --target nj2k_oracle_openjp2 neoj2k_openjp2 --parallel 4
```

The comparison DLL is the C++ checkout's **pinned patched OpenJPEG fork**, not a
stock release. The two DLLs use their respective project flags; hashes and CMake
caches and generated compiler descriptions are preserved. Rust uses release,
x86-64-v3, fat LTO and one codegen unit. Proprietary viewer binaries are unnecessary
for encoding.

## Original input contract

`--manifest inputs.json` accepts:

```json
{"schema":1,"cases":[{"id":"example_rgb","raw":"example.raw","width":128,"height":128,"components":3,"provenance":"Original source and exact preprocessing recipe","sha256":"optional SHA-256 of packed bytes"}]}
```

Paths are absolute or relative to the manifest. Inputs are **top-down packed
unsigned U8**, dimensions 1..4096, components 1..4, no subsampling. Input size and
optional SHA-256 must match. IDs are unique ASCII filename-safe tokens.
Do not describe decoded JPEG inputs as lossless camera/source originals: their
baseline is the frozen **JPEG-decoded RGB** samples.

The tool includes lossless 5/3 and configurable irreversible 9/7 target-bpp rows.
All actors use one tile, RLCP, 64x64 blocks, up to six resolutions, MCT for three
or four components, and a single quality layer. Lossless keeps all passes;
lossy compression ratio is `components * 8 / target_bpp`. Layers and RGB/RGBA
alpha treatment are identical across actors; alpha quality is reported separately.

## Smoke and corpus runs

```powershell
python tools/kdu_bench/encode/compare.py --make-fixtures target-kdu-encode/smoke-inputs
python tools/kdu_bench/encode/compare.py --manifest target-kdu-encode/smoke-inputs/inputs.json --native target-kdu-encode/native/Release/encode_native.exe --rust target-kdu-encode/rust/release/corpus-encode-worker.exe --cpp-dll target-kdu-encode/oracle/modules/openjp2/Release/openjp2.dll --openjpeg-dll target-kdu-encode/oracle/oracle/openjp2-shared/Release/openjp2.dll --cpp-source C:/source/neo-j2k --rust-source . --out target-kdu-encode/results --trials 3 --rounds 6 --bpp 1,2,4
```

The generated smoke corpus contains two RGB sizes and an odd rectangular RGBA
image, with original bytes independent of any decoder. `--bpp ''` runs lossless
only. Defaults target 30 ms per batch, three process trials, six balanced-order
batches, a recorded shuffled case order, and one calling thread pinned to the
first allowed logical CPU. No host executor is supplied and `OPJ_NUM_THREADS` is
cleared by native workers. Each actor is a separate long-lived process **for one
input/mode/trial**, with only one actor receiving work at a time.

Each request creates and destroys its encoder and includes setup, any API-required
U8-to-planar-I32 conversion, coding and output collection. Rust copies the borrowed
codestream into an owned vector; DLL actors use a seekable growable memory stream.
Output allocation is included; process/library startup, file IO, independent
decode and output comparisons are excluded. Input file reads are outside timing.
These are native-API integration costs, not isolated Tier-1 arithmetic timings.

Initial, pre-batch, post-batch and cross-trial codestreams must agree within an
actor. Samples are independently decoded through the OpenJPEG DLL after timing.
Every lossless result must reproduce the original samples exactly. Lossy output
reports achieved bpp and per-component differing samples, maximum absolute error,
MAE, RMSE and PSNR (null means infinity). Cross-actor SHA-256 equality is recorded.

Identical nominal rates do not guarantee equivalent quality. A lossy row receives
a speedup claim only if encoded bytes match across all three actors. Other lossy
rows retain timing, achieved bitrate/quality and the actual rate spread; a <=1%
rate-spread flag alone does **not** authorize an equivalent-quality speed claim.
Future codecs require rate/quality matching rather than silently widening this rule.

`results.json` keeps every batch, per-trial median, binary/harness hashes, source
revisions/status, build caches, coverage and all worker/quality failures. Aggregates
use only common-success, equivalent-output rows. No failed actor is silently
removed from a headline cohort. System-wide CPU is sampled every second (including
the benchmark actor); this is not an estimate of other-process CPU. There is no
automatic rerun or load gate: avoid other builds/preparation, retain raw variation, and repeat controlled timing on a
quiet machine before publishing narrow margins. Smoke values prove operation,
not performance. This initial harness does not yet measure memory or threading.

## Public DTD preparation for both decode and encode

The Oxford Describable Textures Dataset (DTD) is public at
<https://www.robots.ox.ac.uk/~vgg/data/dtd/>; download the authors' archive and
extract it with an archive reader that rejects traversal (Python's
`tarfile.extractall(..., filter='data')`). Preserve the downloaded archive.
`prepare_public.py` does not download or extract archives.

```powershell
python tools/kdu_bench/encode/prepare_public.py --images target-corpus-data/dtd/dtd/images --out target-corpus-data/dtd-prepared --native target-kdu-encode/native/Release/encode_native.exe --openjpeg-dll target-kdu-encode/oracle/oracle/openjp2-shared/Release/openjp2.dll --source-url https://www.robots.ox.ac.uk/~vgg/data/dtd/ --archive target-corpus-data/dtd-r1.0.1.tar.gz --jobs 4
```

Every JPEG is decoded once with the recorded Pillow/libjpeg version and converted
to RGB without resize, EXIF rotation or ICC transformation. The original JPEG,
pixel buffer and emitted stream each have SHA-256 hashes. Prepared streams are
fixed OpenJPEG 5/3 lossless and 9/7 ratio20, both in the settings above. Every
lossless stream is decoded back and compared with the frozen RGB pixels.

Outputs:

- `inputs.json`: original RGB cases for the encode harness, all stream metadata,
  source URL/archive hash, preprocessing, and explicit exclusions.
- `raw/`: frozen RGB bytes.
- `lossless/`, `lossy20/`: complete decode corpora, one stream of each kind per JPEG.
- `originals.json`: `{codestream_sha256: absolute_original_raw_path}` for decode
  checks; a lossy stream maps to the original for **quality measurement**, not
  an exact-reconstruction assertion.
- `sources.txt`: two `LABEL=directory` source arguments for the decode inventory.

`--limit N` produces an explicitly labelled smoke subset. `--jobs 1..8` controls
preparation concurrency only; never overlap preparation with benchmark timing.
Preparation timings are not benchmark measurements. Corpus bytes remain in ignored
output directories; publish manifests/results in accordance with dataset terms,
not proprietary binaries or private texture bytes.

On 2026-11-27, the initial smoke ran 3 generated originals x 2 modes x 3 actors,
six batches per cell: all streams matched byte for byte, every lossless roundtrip
matched original samples, and there were zero failures. A separate DTD smoke
prepared 3 JPEG originals and 6 streams without exclusion.
