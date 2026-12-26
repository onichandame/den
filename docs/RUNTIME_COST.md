# Inference runtime cost for the offline INT4 bundle

The initial runtime-only experiment with Candle saved **6.75 MB per download (7.6%)** on Linux ARM64.
It also added 196 ms to the first search with a ready worker over 370 new
files. The ONNX Runtime (ORT) control supports other revisions. Our
subsequent decision to ship a single fixed encoder removed that requirement.
See the [single-file measurements](#one-executable-with-a-fixed-model)
and [current packaging](MODEL_STORAGE.md).

## Where the bytes go

The control is a local Linux ARM64 release build of `b30f292` (v0.3.3).
The v0.3.4 release fix changes workflow syntax, version and documentation.
These numbers describe local archives, not published v0.3.4 artifacts.
Sizes use decimal MB and the [release benchmark](RELEASE_SIZE.md) method.
Archive lengths are exact. Per-file compressed sizes are approximate.

| Component | Download (MB) | Unpacked (MB) |
| --- | ---: | ---: |
| Bekko with block-32 INT4 token table | 66.45 | 92.21 |
| Tokenizer | 5.46 | 34.36 |
| den executable | 9.79 | 27.74 |
| ORT 1.22.0 shared library | 6.69 | 17.64 |
| Notices | 0.03 | 0.33 |
| **Total** | **88.43** | **172.28** |

Removing the library at zero replacement cost would leave about 81.73 MB.
The model and tokenizer alone account for 81% of the download. Reaching
80 MB on this target would require another change beyond the tested
runtime swaps.

The [six-platform fixture](../tests/fixtures/release_size_v0.3.2.json)
uses the same ORT release. It gives the following budgets for replacing the
library. The new executable size and net savings must be measured separately
on each target.

| Platform | ORT download (MB) | ORT unpacked (MB) |
| --- | ---: | ---: |
| Linux ARM64 | 6.69 | 17.64 |
| Linux x86_64 | 7.64 | 21.04 |
| macOS ARM64 | 9.34 | 33.48 |
| macOS x86_64 | 10.59 | 37.41 |
| Windows ARM64 | 4.75 | 12.68 |
| Windows x86_64 | 4.85 | 12.42 |

## Runnable prototypes

Each variant builds the den CLI in release mode, retains the tokenizer and
the exact signed INT4 codes, FP32 scales and FP32 transformer weights, and
runs with networking disabled. The alternatives decode only the requested
token rows in Rust. This replaces the Microsoft `GatherBlockQuantized`
extension without expanding the full table. Pooling and normalization
remain in den.

| CPU backend | Archive (bytes) | Saved (MB) | Unpacked (MB) | Compressed CLI (MB) |
| --- | ---: | ---: | ---: | ---: |
| ORT 1.22.0 | 88,425,679 | — | 172.28 | 9.79 |
| Candle Core 0.11.1 | 81,680,360 | 6.75 | 154.56 | 9.78 |
| matrixmultiply 0.3.11 + libm | 81,320,152 | 7.11 | 153.44 | 9.42 |
| RTen 0.28.0 | 83,075,335 | 5.35 | 158.98 | 11.16 |

- [Candle](https://github.com/huggingface/candle) runs a custom four-layer
  Bekko forward pass with CPU tensors, rotary embeddings, local and global
  attention. The prototype reads an ordered 92,124,800-byte weight file.
- The [matrixmultiply](https://github.com/bluss/matrixmultiply) variant
  uses the same weight file with custom attention, normalization and GELU.
- [RTen](https://github.com/robertknight/rten) loads a modified ONNX graph
  with the token vectors supplied as an extra input. The packed table,
  scales and remaining graph occupy 92,210,361 bytes.

These are estimates for a **bundled default model only**. The binaries
omit ORT initialization and runtime management paths. The archives omit
ORT notices and do not yet include a final dependency notice audit.
Shipping would require a versioned weight format, validation of malformed
inputs, index compatibility tests, and a plan for [other revision pins and
runtime overrides](MODEL_STORAGE.md). Bundling the full ORT library as a
fallback would consume nearly all of Candle's savings.

As a separate packaging control, GNU `strip --strip-unneeded` on copies of
the CLI brought the downloads to 87.46 MB (ORT), 80.71 MB (Candle),
80.40 MB (matrixmultiply) and 81.77 MB (RTen). The shipped ORT shared
library was already stripped. Only `--version` was checked on these copies.
Keep symbols separately if release diagnostics depend on them.

## Performance and retrieval

The [370-file benchmark](../tests/index_throughput.py) ran three times per
backend on an Apple M1 with eight cores running Linux ARM64, using rustc
1.98.1, automatic den worker counts and a network namespace with no network
access. The harness set `RAYON_NUM_THREADS=1` and `RTEN_NUM_THREADS=1`
to limit nested parallelism. den explicitly sets its own worker pool size.
Values are medians. First search includes initial indexing after readiness.
Warm search touches no files. RSS is the worker's resident memory in MiB.

| Backend | Ready (ms) | First (ms) | Warm (ms) | One edit (ms) | Bulk (ms) | Ready RSS | Peak RSS |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| ORT | 1,022 | 772 | 11.89 | 39.25 | 937 | 352 | 408 |
| Candle | 912 | 968 | 14.87 | 44.96 | 1,054 | 280 | 394 |
| matrixmultiply | 917 | 1,040 | 15.76 | 40.92 | 1,087 | 279 | 393 |
| RTen | 916 | 4,117 | 15.36 | 46.73 | 4,308 | 282 | 394 |

Candle starts about 110 ms faster. Adding the two stage medians gives
about 1.88 s to a first result versus 1.79 s for ORT. The 72 MiB RSS
advantage at readiness narrows to 14 MiB at peak. Three trials on one
host give a directional estimate, especially for short warm queries.

All three candidates matched ORT's entire ordered top ten on **25/25**
queries on each [project track](RETRIEVAL_QUALITY.md). Fixed passages
scored 0.5369 nDCG@10 and 21/25 Hit@5. End-to-end files scored 0.5248
and 19/25. A separate vector comparison used the 119 fixed passages, the
25 queries as documents and one long repeated-token input. For all 145
vectors of 384 dimensions, minimum cosine against ORT exceeded
0.99999999999 and maximum absolute coordinate error was below 2.2e-7.

On the public BEIR SciFact test split, Candle and ORT returned identical
ordered top tens for **300/300** queries over 5,183 documents and 9,546
chunks. Both scored 0.70569 nDCG@10, 0.7600 Hit@5 and 0.83578 Recall@10.
The other two prototypes were evaluated on the project tracks only.

## Other candidates and next experiment

1. [Reduced ORT](https://onnxruntime.ai/docs/build/custom.html) is worth
   testing first if retaining the ONNX path matters. A local fixed ARM
   conversion produced a 92,305,640-byte ORT model and an
   [operator and type list](https://onnxruntime.ai/docs/reference/operators/reduced-operator-config-file.html)
   that still requires `com.microsoft::FusedMatMul` and
   `com.microsoft::GatherBlockQuantized`. Keep those kernels. A minimal
   ORT-format build would change model loading and compatibility with
   other revisions. Try an operator-reduced ONNX-capable build separately.
   The runtime library has not been built or sized for either option.
   For scale, cutting compressed library bytes by 50% would bring the
   88.43 MB control to about 85.08 MB with everything else held constant.
   This is a sensitivity calculation, not an expected reduction.
2. [tract](https://github.com/sonos/tract) and
   [Burn ONNX](https://github.com/tracel-ai/burn-onnx) could reuse the
   RTen split to test graph import or Rust code generation. Both still
   need an end-to-end build and operator coverage check.
3. [Bekko GGUF](https://huggingface.co/hotchpotch/bekko-embedding-v1-a8m-GGUF/tree/main)
   for llama.cpp offers a 118.64 MB Q8_0 file. A comparison would need
   equivalent INT4 weights, tokenizer accounting and a linked executable.
   The existing GGUF file length alone cannot predict a download saving.

For the reduced build, regenerate the list per target and verify the
indicated operators before measuring a complete archive.

```sh
python -m onnxruntime.tools.convert_onnx_models_to_ort \
  target/package/den-assets-*/model.onnx --output_dir target/reduced \
  --optimization_style Fixed --target_platform arm --enable_type_reduction
```

## One executable with a fixed model

A follow-up Linux ARM64 prototype embedded the Candle weights and tokenizer
as Zstandard frames in two Rust statics. It also embedded the Bekko notice,
removed the model subcommands and pin handling, and stripped the CLI. Each
asset occurs once in the linked file. Verify this after linking. In an
earlier build the compiler emitted two copies of each inline byte literal.

| Metric | Local ORT bundle | Single Candle executable |
| --- | ---: | ---: |
| tar.gz download (bytes) | 88,425,679 | 73,554,533 |
| Installed files (bytes) | 172,283,883 | 87,009,416 |
| Worker ready (ms) | 1,023 | 694 |
| First result including startup (ms) | 1,807 | 2,020 |
| Warm search (ms) | 10.55 | 13.83 |
| Worker peak RSS (MiB) | 408 | 406 |

The combined savings include changes to compression and the CLI. The
executable contains 61,852,675 bytes of weights and 3,948,162 bytes of
tokenizer data, compressed with Zstandard level 18. Only the worker
decompresses them, in memory. The executable depends on Git for worktree
discovery and the Linux system libraries libc, libm and libgcc_s.
The prototype accepted the old data directory flag for benchmark compatibility
and ignored it. The integrated build removes that flag.

The table uses three alternating runs on the 370-file workload with default
threading. First result is the median of each trial's readiness plus first
search time. With the harness limiting global Rayon parallelism to one
thread and den's explicit pool still on auto, first results took 1,764 ms
for ORT and 1,661 ms for Candle. Recheck nested threading on every target.
Peak memory stayed close to ORT even with the smaller installed file.

Both project tracks matched all 25 ordered top tens from ORT. The single
file was also copied into an isolated directory with Git as the only other
program on PATH, no networking, and empty home and temporary directories.
It retrieved the unstaged D-018 text from docs/decisions.md with line
context, preserved the staged blob, and left no extracted assets or model
pin. The earlier SciFact run used the separate-file Candle prototype.

A second check started the old worker and connected using the new CLI.
The old worker continued serving its own model until stopped. After
restart the new worker rebuilt the index using the new weight digest.
Before shipping, negotiate model and protocol compatibility at connection
time. Identify the index by the actual model, tokenizer, preprocessing,
pooling and vector dimensions so unrelated CLI updates can reuse it.

This prototype is limited to one fixed artifact. The weight reader still
assumes known offsets and the CLI lacks migration handling for legacy pins.
It has no production installer, cross-platform validation or full notice
audit. Future models should be selected at build time and validated against
the same quality and size benchmarks.

## Integrated build

The subsequent [fixed-model implementation](MODEL_STORAGE.md) includes
integrity checks, worker compatibility negotiation and the installer
changes missing from the experiment. This local Linux ARM64 build used
the existing 0.3.4 manifest version. The published tag was not changed.

| Local measurement | ORT control | Integrated Candle |
| --- | ---: | ---: |
| Download (bytes) | 88,425,679 | 73,366,634 |
| Installed (bytes) | 172,283,883 | 86,878,640 |
| Ready (ms) | 1,023 | 969 |
| First result including startup (ms) | 1,807 | 2,225 |
| Warm search (ms) | 10.55 | 12.92 |
| Peak worker RSS (MiB) | 408 | 399 |

The integrated column uses three new runs of the same 370-file workload
at default thread settings. The ORT column is the earlier default-thread
control. Timing differences are indicative. The final executable contains
one copy each of the compressed weights (61,653,366 bytes) and tokenizer
(3,946,828 bytes). With networking disabled, the moved executable passed
the installer smoke test. A separate upgrade test started a real legacy
worker and verified one rebuild, preservation of its 210-token setting,
and index reuse after restart.

With the integrated encoder, ordered top tens matched the INT4 ORT control
on both 25-query project tracks and all 300 SciFact queries. SciFact ran
before final CLI help and compatibility metadata edits. Project checks
also passed on the final archive's executable. Only Linux ARM64 was
exercised locally.

### Follow-up latency check

Six interleaved runs per build on the same Linux ARM64 machine used
370 distinct short documents, automatic threading and no network access.
The median time from worker launch to the first result was 1.75 s for
ORT and 2.20 s for Candle. Worker startup was nearly identical (967 and
962 ms). With the worker ready, the first search built the index in
765 and 1,224 ms respectively. Encoding the same documents without Git,
SQLite or the CLI reproduced the slowdown.

For unchanged files, the median of each run's 20-search median was
12.54 ms for ORT and 12.96 ms for Candle. A single edit took 39.52 and
38.99 ms respectively. The warm timings varied across runs, so the
earlier three-run difference should not be treated as a fixed penalty.
Limiting inner parallelism in the Candle benchmark reduced initial
indexing and search to 1,024 ms but increased warm latency to 16.52 ms.
The integrated build keeps the default threading policy.
