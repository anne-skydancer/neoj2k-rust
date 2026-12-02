# Embedded Firestorm encoder adapter: bounded runtime validation

This isolated adapter reuses the **same pinned Kakadu 8.6.1 core** as the decode
harness. A bounded 50-cell functional matrix passed on 28 November 2026, after
the previous corpus benchmark was retired. It is still an exact-build adapter,
not a general Kakadu SDK interface. No encoder performance timings were taken.
The fresh benchmark's persistent warm/cold worker still needs integration and
validation before those measurements can begin.

The exact original viewer is SHA-256
`c3a3b5483b9778aa64b2cb48f7e61e5aafa1c2550a04b14a9740e97c4a2bfb6e`.
The private copy uses the existing decode harness's DLL-flag and zero-entry-RVA
changes only; SHA-256
`dcd2a3726a3ad382681d55c14eec0120fbc5ba4c93279440cc7089f3ec4927da`.
Unknown images are refused before loading. Original bytes are never modified.

## Why the reverse path exists

`indra/llkdu/llimagej2ckdu.cpp` contains Firestorm's texture-upload encoder in
`LLImageJ2CKDU::encodeImpl`. Its public class interface orders metadata, decode,
encode, initDecode, initEncode and engineInfo after the virtual destructor.
The pinned binary's vtable at RVA `0x2dfbbc8` places decode in slot 2 at
`0x1cd37d0` (the existing recovered path) and **encode in slot 3 at `0x1cd3ee0`**.
There is no exported `LLImage` factory. Calling that whole method would also
require exact viewer image objects, allocators and error-state integration.

The new adapter instead follows the encoder beneath that wrapper: `siz_params`,
`LLKDUMemIn`, `LLKDUMemTarget`, encoder `kdu_codestream::create`, multi-analysis
line exchanges, `flush`, and full teardown. No SDK/source implementation is copied
into the adapter; line conversion and actual coding execute the original routines.

## Verified binary edges and layouts

RVA values refer only to this hash-pinned build:

| Evidence | RVA / layout |
|---|---|
| encodeImpl's SIZ constructor call | `0x1cd3f3e -> 0x220fa30` |
| encoder codestream-create call | `0x1cd425b -> 0x21d8e70` |
| viewer colour-weights helper call | `0x1cd429b -> 0x1cd4980` |
| coding-parameter finalization | `0x1cd45eb -> 0x22263e0` |
| original flow constructor | `0x1cd4629 -> 0x1cd5980` |
| flow constructor's multi-analysis create | `0x1cd5b0b -> 0x21fa180` |
| line exchange in encodeImpl | implementation vtable slot 3, calls `0x1cd4678` and `0x1cd46d9` |
| flush call | `0x1cd471e -> 0x21e05a0` |
| codestream teardown | `0x1cd475a -> 0x21ddb70` |
| input teardown | `0x1cd4822 -> 0x1cd6460` |
| SIZ storage | `0xa0` bytes: adjacent stack objects at `rsp+0xb0` and `rsp+0x150`; deleting-destructor size corroborates `0xa0` |
| LLKDUMemIn | `0x50` bytes; vtable `0x2dfbd30`, get slot 1 -> `0x1cd6580` |
| LLKDUMemIn fields | data `+8`, first component `+0x10`, component count `+0x14`, rows/cols `+0x18/+0x1c`, incomplete/free lines `+0x30/+0x38`, unread rows `+0x40`, position `+0x44`, raw size `+0x48` |
| LLKDUMemTarget | `0x20` bytes; vtable `0x2dfbb48`, write slot 2 -> `0x1cd1d70`; data `+8`, capacity `+0x10`, position `+0x14`, produced-size pointer `+0x18` |

Mangled exports and original call-site register/stack usage establish the Windows
x64 signatures. The shared multi-analysis/synthesis destroy export is folded to
the same RVA in this binary. Every used exported function is checked against its
pinned RVA after mapping. Non-exported input conversion, input destructor, output
vtable and colour weighting are protected by the whole-image digest and static
edges. `verify_binary.py` checks those edges without loading any image.

The adapter reconstructs equal-geometry line scheduling rather than calling an
unknown wrapper with guessed viewer-wide objects. It uses the same line-exchange
slot observed in the original encoder and the original `LLKDUMemIn::get` to fill
lines. The original input destructor releases its original line allocations.
Object and output guards detect writes beyond supplied storage.

## Requested scope and differences from viewer policy

The initial scope is top-down packed unsigned U8, 1..4 equal-size components,
one tile, sides 1..4096, one quality layer, RLCP, 64x64 code-blocks, at most six
resolutions, 5/3 lossless or 9/7 with a byte target derived from compression ratio.
The emitted COD is checked to reject HT code-blocks, wrong progression, transform
or block sizes. Lossless means an all-passes flush target of zero.

The Firestorm upload wrapper normally constructs logarithmically spaced layers,
uses bottom-up viewer raw and asks for a vertical flip, and guesses an output
buffer from raw byte size. This experimental benchmark path uses a single common
layer, top-down raw/no flip, and a bounded `2*raw_bytes+65536` output capacity.
It follows encoder machinery, rather than claiming identical viewer upload policy.
Default colour weights use the original viewer helper.

The previously verified isolated decoder startup subset is followed by the
encoder-specific original CRT entry at RVA `0xf3890`, present at raw array offset
`0x288da10`. Its jump target `0x22bbc50` builds the Part-1 MQ encoder transition
table. `verify_binary.py` checks both edges before loading. Without this entry,
the initial RGB 5/3 smoke faulted at RVA `0x22addb3` on a null MQ transition
pointer. That failed attempt remains in the evidence archive; adding this examined
initializer fixed it. The viewer entry point and full application CRT array
remain disabled. This is not an assumption of complete Kakadu initialization.

## Runtime coverage

The validation matrix uses 25 independent originals, each in both 5/3 lossless
and 9/7 ratio-20 mode. It includes 1/2/3/4 components; 1-pixel, odd and narrow
geometries; generated patterns, flat fields and noise; 4,096² grayscale; and four
public DTD originals. Each cell requires two identical fresh Kakadu encodes,
guard checks, exact COD settings and independent SIZ geometry checks, followed
by pinned OpenJPEG decoding. All 25 lossless cells exactly reproduce the original
samples. Lossy bitrate and per-component errors are recorded rather than requiring
byte or pixel equality with another encoder.

Evidence is under the task workspace's `work/kakadu-encode-validation/`, including
`matrix-summary.json`, per-cell `smoke.json` files and the retained first failure.
The matrix is finite and Windows/build specific. It does not validate arbitrary
subsampling, multithreading, multiple tiles/layers, errors, larger images or a
timed warm/cold worker. Original viewer bytes are unchanged and are not published.

No `kdu_compress` process is involved. If validated, this path can support the same
fresh-codec, in-memory request timing as the other encode actors. An official CLI
would instead be an end-to-end process/file-I/O benchmark unless a separate,
documented internal timing contract were available; those figures must not be
mixed with persistent-worker native API latencies.

## Deferred build and smoke

After other performance measurements have stopped:

```powershell
cmake -S tools/kdu_bench/encode/embedded -B target-kdu-encode/embedded -A x64
cmake --build target-kdu-encode/embedded --config Release
python tools/kdu_bench/encode/embedded/run_smoke.py --viewer C:/extracted/Firestorm-Releasex64.exe
python tools/kdu_bench/encode/embedded/run_smoke.py --viewer C:/extracted/Firestorm-Releasex64.exe --run-experimental-smoke --dependencies C:/extracted --worker target-kdu-encode/embedded/Release/kdu_encode_smoke.exe --input target-kdu-encode/smoke-inputs/original_32x32x3.raw --out target-kdu-encode/embedded-smoke-rgb32 --width 32 --height 32 --components 3 --mode lossless --ratio 20 --reference-native target-kdu-encode/native/Release/encode_native.exe --openjpeg-dll target-kdu-encode/oracle/oracle/openjp2-shared/Release/openjp2.dll
```

The smoke performs two fresh encodes, requires identical bytes within Kakadu,
checks guards and COD settings, then independently decodes through pinned
OpenJPEG. Lossless samples must exactly match original raw. Lossy differences are
reported as quality metrics, never required to equal another encoder's bytes.
Exercise grayscale/RGB/RGBA, one-pixel and odd/rectangular sizes, flat and noise,
then both wavelets on public originals before adding a timed worker mode. Runtime
failure leaves an explicit failed smoke record; it must not be reported as Kakadu
encoding support or silently removed from the comparison.
