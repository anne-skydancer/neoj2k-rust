# Corpus-wide four-actor decode benchmark

This extends, rather than replaces, `compare.py` and its original five lossless fixtures.
Production codecs are unchanged. `corpus_worker.cpp` and the safe Rust `corpus_worker`
keep processes alive across files, but create and destroy a decoder on every request.

## Build

```powershell
cmake -S tools/kdu_bench -B target-kdu-bench -A x64 -DNEOJ2K_CPP_SOURCE=C:/source/neo-j2k
cmake --build target-kdu-bench --config Release --target kdu_corpus_worker
$env:RUSTFLAGS='-C target-cpu=x86-64-v3'
cargo build --release --manifest-path tools/kdu_bench/reference/Cargo.toml --target-dir target-kdu-bench/rust-v3 --bin corpus_worker
python -m unittest discover -s tools/kdu_bench -p test_corpus_compare.py
```

The native worker links neo-j2k and its pinned OpenJPEG oracle. Kakadu is the same
hash-pinned Firestorm 81788 embedded engine and verified startup subset as `ABI.md`;
this is not a general Kakadu SDK benchmark. Use the EXE and matching dependency DLLs
from the same installer extraction. The viewer is never launched or installed.
C++ and OpenJPEG are explicitly non-strict, matching Rust's default and the viewer's
partial-input policy; the primary suite still inventories only terminal-EOC inputs.

## Inventory and run

```powershell
python tools/kdu_bench/corpus_compare.py --source local=C:/textures --source generated=C:/source/neo-j2k/corpus/generated --out target-kdu-bench/inventory --inventory-only
python tools/kdu_bench/corpus_compare.py --source local=C:/textures --out target-kdu-bench/local-run --viewer C:/extracted/Firestorm-Releasex64.exe --dependencies C:/extracted
python tools/kdu_bench/corpus_compare.py --source dtd-lossless=target-corpus-data/dtd-prepared/lossless --source dtd-lossy20=target-corpus-data/dtd-prepared/lossy20 --originals target-corpus-data/dtd-prepared/originals.json --lossless-source dtd-lossless --out target-kdu-bench/dtd-run --viewer C:/extracted/Firestorm-Releasex64.exe --dependencies C:/extracted
```

Each `--source LABEL=PATH` accepts a directory, stream, or newline-separated path list.
Pass `--preparation-manifest target-corpus-data/dtd-prepared/inputs.json` to freeze the
public preparation provenance and include category strata. `--validate-only --trials 1`
runs complete initial pixel/guard/repeatability checks without collecting timings.
Deduplication uses SHA-256 with every source alias preserved. The inventory conservatively
scans SIZ/COD/COC and tile-part headers; it is not a conformance validator. It excludes
containers, missing terminal EOC, multiple tiles, subsampling, high precision, signed
components, more than four components, sides over 8192, HT and Part 2 markers from the
current common adapter scope. Excluded files are not called unsupported by Kakadu itself.
No codestream is rewritten. JP2 extraction, reduced resolution and partial decodes are
not implemented in this first milestone. All eligible inputs are attempted; decode
failures, timeouts, bounds/repeatability failures and cross-trial changes are recorded.

## Measurement contract

Four actors: `kdu,cpp,rust,opj`. One actor executes at a time, pinned to the requested
logical CPU (`--cpu 0` default). Each trial starts fresh processes, rotates creation
order, and shuffles files by a recorded seed. Eight batches rotate forward and reverse
actor order, balancing positions and immediate carryover. There are three independent
trials by default. Calibration warms once (32 requests for <=64 KiB output, otherwise
four) and targets 25 ms per batch, capped at 2048 requests. Timed batches have no extra
warmups: each checks the prior output, poisons the preallocated output, times requests,
then checks every output byte and both guards against the actor's own repeatable output.
These validations are outside timing. Every intermediate timed decode must succeed;
the final timed output of each batch is compared in full.

The timer includes create, setup, headers, geometry validation, decode, U8 conversion,
and full decoder teardown. File IO, output allocation, startup, dispatch initialization,
and pixel comparison are excluded. The OpenJPEG API allocates intermediate I32 planes
and copies to U8; the native neo-j2k APIs write U8 directly. This is an application U8
request comparison, not an isolated entropy-kernel measurement. Warm input caches,
fresh decoder: it is neither a cold-cache nor a retained-decoder test.

System busy fraction (including this benchmark) is diagnostic and sampled around every
batch. No runs are discarded or automatically repeated. The default 3% win/tie/loss
band is a practical reporting band, **not** a confidence interval. Run an identical
build control separately with `--actors cpp,control` on a fixed representative list.
Full protocol on thousands of inputs takes hours; `--limit`, `--trials` and `--batch-ms`
are explicit exploratory overrides and are recorded. Do not present those as the default
protocol. During timing stop other builds, encoding preparation and benchmarks.

## Correctness and outputs

Each actor must agree with itself across two initial decodes and at batch boundaries;
all guards and statuses are checked. Cross-codec output equality is separate: pairwise
changed-sample count, maximum error, MAE, RMSE and component metrics are retained.
The first ten Kakadu/OpenJPEG differences get an absolute-error PNG amplified 32x.
No lossy tolerance silently converts a difference into correctness. Without originals,
agreement is differential evidence. `--originals` maps stream hashes to original U8
paths; `--lossless-source` requires those originals to match exactly. Lossy inputs also
get original-relative metrics, without imposing lossless equality.

`manifest.json` freezes protocol, revisions, dirty status, harness source, executable,
runtime DLL and input provenance. `inventory.json` accounts for every discovery and
deduplication. `rounds.jsonl` journals each successful batch immediately; errors and
comparison checkpoints update every 50 cases and at trial end. `summary.json` uses
median batch time per trial, then median across trials. Only cases with every expected
batch in every actor and trial enter common cohorts. The byte-identical cohort and
the all-successful cohort whose output may differ are explicitly separate. Failed
original lossless reconstruction and unstable cross-trial output cannot enter the
byte-identical cohort. Keep all errors visible even when an aggregate excludes them.

Aggregates contain estimated corpus time (sum of per-file medians), geometric mean,
median and p10/p90 speedups, win/tie/loss counts and source/size/components/wavelet/shape
strata. Inspect per-image regressions as well as averages. Peak memory and multithreaded
throughput require separate passes; they are not inferred from these latency results.

Private runtime images, textures and U8 buffers remain in ignored output directories.
Do not redistribute the private image or dataset originals in benchmark reports.
The public DTD suite is prepared by `encode/prepare_public.py` with a fixed OpenJPEG
recipe, source/JPEG/pixel/codestream hashes and no resize. Dataset source:
https://www.robots.ox.ac.uk/~vgg/data/dtd/ (research dataset, not asserted CC0).
