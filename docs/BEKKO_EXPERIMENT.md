# Bekko ONNX experiment

## Scope

This prototype validates local inference using Bekko a8m and ONNX Runtime.
The optional example uses explicit local files. The default CLI uses Candle.

Source model: `hotchpotch/bekko-embedding-v1-a8m`, pinned revision
`c721113d59a1d91b447450324f51c4b3332c924a`.

Use the author's recommended `onnx/model.onnx` and `tokenizer.json` from that
revision. The model file is 130,099,079 bytes; tokenizer is 34,363,442 bytes.
Their sum is 164,462,521 bytes before adding the runtime and executable. This
does not meet the earlier sub-100-MB packaging objective.

The model's 8M active-parameter description excludes a large multilingual
embedding table. Do not infer download size or total memory from that name.

## Run

The following assumes an official Linux ARM64
ONNX Runtime 1.22.0 library, compatible with the pinned `ort` rc.10 binding.
Other platforms need their matching runtime binary.

```sh
cargo run --release --features ort-probe --example bekko -- \
  --runtime /path/to/libonnxruntime.so.1.22.0 \
  --model target/den-model/model.onnx --tokenizer target/den-model/tokenizer.json \
  --document docs/decisions.md \
  --cases tests/fixtures/bekko_cases.json \
  --threads 1 --max-tokens 512 --dimensions 384 --iterations 5 \
  --report .den/reports/bekko.json
```

Repeat `--document` to add distractor documents. Use `--json` for JSON stdout.
All paths, CPU threads, token limits, and output dimensions are CLI arguments.
Explicit `--model` and `--tokenizer` paths remain available for experiments
without HF downloads.
Use `--help` for the complete interface.

## Encoding contract

- Both queries and documents are raw text, without prefixes.
- Use the pinned tokenizer's special-token processing.
- Maximum length includes special tokens; report truncation explicitly.
- Inputs are int64 `input_ids` and `attention_mask`.
- Output must have shape `[1, tokens, 384]`.
- Compute attention-mask-weighted mean pooling, excluding padding.
- Optionally retain the first 64, 128, or 256 dimensions, then L2-normalize.
- Rank by dot product of unit vectors, equivalent to cosine similarity.

For this small experiment, Markdown is split only at level-two headings.
That is a test harness, not the final production chunker. The fixtures use
hand-assigned expected headings from den's own decision document. No
frontmatter or metadata gates are used.

## Interpretation

The harness reports per-query rankings, Top-1, Recall@3, MRR, model load time,
document encoding time, first query encoding time, repeated query encoding
time, and file sizes. First query timing occurs after document encoding, so
it is not a cold inference measurement. Load timing is one process run and
does not establish cold disk-cache performance.

The small self-document test is a smoke test. It does not establish broad
multilingual retrieval quality or parity with PyTorch. A production decision
also needs representative larger repositories, a trusted reference-output
comparison, and platform-specific packaging and memory measurements.

## Measured results: 2026-10-20

These results used the decision text and queries of the original experiment.
The live smoke test now asks about the retirement of pre-commit indexing.
The mixed corpus included the former handoff document. For a fixed
comparison across builds, use the [pinned quality baseline](RETRIEVAL_QUALITY.md).

Linux ARM64, release build, CPU only, one inference thread, 384 dimensions,
512-token maximum, eight fixed queries (six Chinese and two English), five
repeated query passes. The downloaded ONNX SHA-256 matches the model
repository's published LFS object ID:
`96d8cc6199e96357b21b2fb12f6d7ffd2d4abc7b182fe94b5468fbd6dc819af7`.

| Corpus | Chunks | Load | Encode documents | Mean repeated query | Expected heading at rank 1 | Expected heading in top 3 | MRR |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| decisions.md | 9 | 591.9 ms | 132.3 ms | 3.64 ms | 6/8 | 7/8 | 0.823 |
| decisions.md + AGENTS.md + HANDOFF.md | 24 | 587.2 ms | 647.9 ms | 3.64 ms | 4/8 | 5/8 | 0.598 |

Peak process RSS measured with `/usr/bin/time -v`: 492,352 KiB for the
decision-only run, 491,392 KiB for the mixed corpus. No input was truncated in
the first run; one large HANDOFF section was truncated in the mixed run.

These scores measure retrieval of one preassigned decision heading per query.
They are not answer accuracy: another section may contain the same correct
answer. For example, the mixed-corpus query about the canonical data source
ranked AGENTS.md's `Source of truth` section first. The query about missing
frontmatter ranked the decisions preamble first, which also addresses it.
Do not interpret the larger corpus's lower exact-heading score as proof of
inferior answer retrieval without judging alternate relevant sections.

Measured uncompressed components:

| Component | Bytes |
| --- | ---: |
| Recommended ONNX model | 130,099,079 |
| tokenizer.json | 34,363,442 |
| ARM64 ONNX Runtime shared library | 17,643,256 |
| Release probe executable | 6,609,704 |
| Sum of these four files | 188,715,481 |

The executable size is for this prototype, not a final bundled den binary.
The runtime also relies on platform system libraries. The model is not
embedded into the executable. This experiment establishes that Rust/ORT
inference works locally, not that sub-100-MB distribution is possible.

The original experiment wrote local reports to ignored `.den/reports/bekko.json` and
`.den/reports/bekko-mixed.json`. No large model assets enter Git.

## Sources

- Model card and pooling config: Hugging Face model repository above.
- ONNX Runtime: `microsoft/onnxruntime`, official 1.22.0 Linux ARM64 release.
- Rust binding: `pykeio/ort`, pinned `2.0.0-rc.10`.
- Original tokenizer implementation: Hugging Face `tokenizers`, Rust `0.22` series.
  See [Cargo.toml](../Cargo.toml) for current dependency versions.
