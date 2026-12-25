# Smaller offline embeddings for den

This is an experiment against the [v0.3.2 size baseline](RELEASE_SIZE.md)
and [retrieval baseline](RETRIEVAL_QUALITY.md). Keep the complete model,
tokenizer and ONNX Runtime in every download. The release build now uses the block-32 variant. The measurements below
use the v0.3.2 executable to isolate changes to the model and tokenizer.

## What the sizes mean

All numbers are decimal MB on Linux ARM64. I used the published executable,
native library and notices, substituted each actual ONNX file and its
tokenizer in a disposable directory, and measured the output of
`tar -czf - den den-assets-*`. The control repack was 127,936,981 bytes
versus 127,940,465 published. Savings are against the published archive.
Unpacked is the sum of file lengths. These estimates exclude changes to
adapter code, licenses and manifests that shipping a different model requires.
The repacks are for measurement only. Release binaries verify asset digests.

### Same encoder and vocabulary

The current 130.10 MB model already stores its 256,000 × 384 token table
as row-scaled INT8. That table accounts for 91.27 MB of compressed data.
Changing the output vector length leaves all of these weights in the bundle.

| Bekko A8M variant | ONNX | Download | Saved | Unpacked | Fixed nDCG@10 | CLI nDCG@10 | CLI Hit@5 | SciFact nDCG@10 |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| v0.3.2 | 130.10 | 127.94 | — | 209.97 | 0.5307 | 0.5274 | 19/25 | 0.7058 |
| Upstream ARM64 QINT8 | 106.22 | 94.97 | 32.97 | 186.09 | 0.5183 | 0.5250 | 19/25 | 0.6869 |
| INT4 table, block 32 | 92.21 | 88.34 | 39.60 | 172.08 | 0.5369 | 0.5248 | 19/25 | 0.7057 |
| INT4 table, block 64 | 86.07 | 83.17 | 44.77 | 165.94 | 0.5382 | 0.5426 | 19/25 | 0.6984 |
| INT4 table, block 128 | 82.99 | 79.97 | 47.97 | 162.87 | 0.5378 | 0.5506 | 20/25 | 0.6976 |

The [upstream ARM64 experiment](https://huggingface.co/hotchpotch/bekko-embedding-v1-a8m/tree/c721113d59a1d91b447450324f51c4b3332c924a/onnx)
is named `model_qint8_arm64_not_recommended.onnx`. It changes both the
transformer weights and the lookup table scaling. It uses one scale for
the entire table. Its download savings cannot be attributed to quantizing
the transformer alone.

The three INT4 models are local conversions of the default ONNX artifact.
Each uses [ONNX Runtime's GatherBlockQuantized](https://onnxruntime.ai/docs/how-to/quantization.html#quantize-to-int4uint4).
Each block of consecutive entries within a row gets a separate FP32 scale.
The original row scale is folded into it. The table uses 49.15 MB of
packed weights plus 3.07 MB of scales at block 128. The transformer,
tokenizer, mean pooling and all 384 output dimensions stay intact.

For these runs I used a copy of the published CLI without adjacent assets,
the published ORT 1.22.0 library via `--runtime`, and a separate temporary
model store for each variant with checksums of the candidate weights.
Networking was disabled. Each run started from a fresh project index.
The reference and candidates had identical chunk boundaries. The project
tests use 25 queries over 119 fixed passages and the original eight files.
SciFact uses all 300 test queries over 5,183 English documents.

Block 32 preserved the same 19 CLI top-five hits and gained one fixed
passage hit. SciFact nDCG@10 changed by −0.00008, with 16 queries down
and 19 up. Three queries lost a top-five hit and two gained one. The
paired 95% bootstrap interval for the mean nDCG change was −0.0061 to
+0.0061. A near-zero mean does not establish equivalence.

At block 128 the CLI gained one top-five project hit (`offline/en`) and
lost none. On SciFact two queries lost a top-five hit and three gained
one. The first relevant result moved down often enough to lower nDCG@10.
A paired bootstrap of the 300 per-query nDCG differences gave a 95%
percentile interval of −0.0167 to −0.0007 for the mean change (10,000
resamples, NumPy default_rng seed 42, original query order). This is
exploratory, with multiple candidates screened on the same set. Treat
the small project result as regression evidence only.

A control kept one INT8 byte per weight and reduced its range. For
`--row-bits 4`, `5` and `6`, gzip downloads were 82.58, 96.31 and
105.32 MB. All three still unpack to 209.97 MB. This can help when a
runtime lacks the packed INT4 operator. The 5-bit control scored 0.6993
on SciFact and 0.5177 on project CLI nDCG@10. It lost one top-five
project hit (`metadata/zh`). Only the 5-bit control ran on SciFact.

### Alternative encoders

These rows use the same 119 passages and relevance judgments with direct
ONNX inference and cosine ranking. The control reproduced the CLI fixed
passage score. Chinese queries search English documentation. Hit@5 counts
queries whose first five results contain direct evidence.

| Model | ONNX | Tokenizer | Download | Saved | Unpacked | Fixed nDCG@10 | Hit@5 | Chinese Hit@5 |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Bekko A8M control | 130.10 | 34.36 | 127.94 | — | 209.97 | 0.5307 | 20/25 | 9/9 |
| Granite 97M multilingual R2 INT8 | 97.86 | 25.30 | 87.55 | 40.39 | 168.67 | 0.5258 | 19/25 | 7/9 |
| Multilingual E5 small INT8 | 118.31 | 17.08 | 101.49 | 26.45 | 180.90 | 0.3861 | 15/25 | 5/9 |
| Paraphrase multilingual MiniLM L12 INT8 | 118.31 | 17.08 | 93.43 | 34.51 | 180.90 | 0.2954 | 13/25 | 6/9 |
| Bekko Static INT8 256d | 52.00 | 5.10 | 66.12 | 61.82 | 102.61 | 0.4368 | 17/25 | 6/9 |
| Bekko Static INT8 128d | 26.40 | 5.10 | 42.47 | 85.47 | 77.01 | 0.3941 | 16/25 | 6/9 |
| Bekko Static INT8 64d | 13.60 | 5.10 | 30.53 | 97.41 | 64.21 | 0.3438 | 15/25 | 6/9 |
| BGE small zh v1.5 INT8 | 24.01 | 0.44 | 32.80 | 95.14 | 69.96 | 0.1925 | 9/25 | 3/9 |
| All MiniLM L6 v2 INT8 | 22.97 | 0.71 | 32.85 | 95.09 | 69.19 | 0.3241 | 15/25 | 1/9 |

These are initial screens. Replacing an encoder changes token boundaries,
pooling, and potentially prompts, input names and dimensions. No file-level
CLI or SciFact scores are inferred for these models. The multilingual
MiniLM screen truncated 94 inputs at its 128-token limit. BGE zh and
English MiniLM illustrate the cost of specializing by language on a
cross-language workload. This says little about Chinese-only search.

### Pinned artifacts and encoding

Use each repository's `tokenizer.json` and `onnx/model_quantized.onnx`
except for the two Bekko families. All output vectors are L2-normalized.

| Screen name | Source | Encoding |
| --- | --- | --- |
| bekko | [Bekko A8M](https://huggingface.co/hotchpotch/bekko-embedding-v1-a8m/tree/c721113d59a1d91b447450324f51c4b3332c924a) | Default `onnx/model.onnx`, mean |
| granite | [Granite 97M](https://huggingface.co/onnx-community/granite-embedding-97m-multilingual-r2-ONNX/tree/536a9f241cb3f02a9c5995a1e708c784bd274859) | [CLS pooling](https://huggingface.co/ibm-granite/granite-embedding-97m-multilingual-r2) |
| e5 | [Multilingual E5](https://huggingface.co/Xenova/multilingual-e5-small/tree/761b726dd34fb83930e26aab4e9ac3899aa1fa78) | [Query and passage prefixes](https://huggingface.co/intfloat/multilingual-e5-small), mean |
| minilm-multi | [Multilingual MiniLM](https://huggingface.co/Xenova/paraphrase-multilingual-MiniLM-L12-v2/tree/2c4055b12046f11709e9df2c122e59ffbdc2f900) | Mean, 128 tokens |
| static | [Bekko Static](https://huggingface.co/hotchpotch/bekko-static-embedding-v1/tree/c18167b8f244c1bc6de21ce9b710bac8a29c4615) | `onnx/model_int8_dim{64,128,256}.onnx`, no special tokens, graph returns pooled sentence |
| bge-zh | [BGE small zh](https://huggingface.co/Xenova/bge-small-zh-v1.5/tree/75c43b069aac4d136ba6bc1122f995fedcfd2781) | [Chinese retrieval instruction on queries](https://huggingface.co/BAAI/bge-small-zh-v1.5), CLS |
| minilm-en | [English MiniLM](https://huggingface.co/Xenova/all-MiniLM-L6-v2/tree/751bff37182d3f1213fa05d7196b954e230abad9) | Mean, 256 tokens |

## Decision

Use block 32 for the release default. It removes 31.0%
of the download and 37.89 MB unpacked while preserving the encoder
interface. Block 128 saves a further 8.37 MB of download at a measurable
cost on SciFact. Its total savings are 37.5% and 47.10 MB unpacked.
Keeping the other platforms’ compressed components unchanged and budgeting
66.45 MB for the compressed block-32 model gives roughly 85–92 MB per
archive. Block 128 at 58.08 MB compressed projects to 77–84 MB per archive
across the six platforms. This projection assumes similar compression.
Only Linux ARM64 inference and repacking were exercised.

Before shipping, run native offline checks on all supported targets,
measure latency and memory, and expand cross-language and identifier
queries. Give a derived artifact its own pin and digest, distinguish it
in the index configuration and rebuild old vectors. Mixing original
document vectors with quantized queries would invalidate this comparison.

Granite is the most promising replacement on this small sample. It needs
a CLS adapter and lost two Chinese hits. The 128d static model is worth
considering if the target falls below 50 MB. Its 16/25 fixed hits include
only 6/9 Chinese queries, with no contextual transformer.

## Validation of the packaged build

A local Linux ARM64 release build with the new CLI produced an 88,425,579-byte
archive (−30.89% against published v0.3.2), 172.28 MB unpacked. The executable
accounts for most of the 0.09 MB difference from the controlled repack.
With an empty user store and networking disabled, all 300 SciFact rankings
and both sets of 25 project rankings matched the block-32 experiment.
A v0.3.2 index rebuilt on the first search, retained its chunk settings
and reused the new vectors across a worker restart. Rolling back to v0.3.2
reproduced the original vectors.

Five alternating runs per binary on the same ARM64 Linux host used the
[370-file benchmark](RELEASE_SIZE.md#check-for-tradeoffs) with automatic
thread selection and networking disabled. Medians follow.

| Measurement | Published v0.3.2 | Local INT4 |
| --- | ---: | ---: |
| Peak worker RSS (MiB) | 498.80 | 405.92 |
| Worker ready (ms) | 1123.80 | 1021.25 |
| First search with ready worker (ms) | 767.94 | 775.62 |
| Unchanged search (ms) | 11.35 | 12.65 |
| Search after one edit (ms) | 38.10 | 42.60 |

Warm searches were slightly slower in this sample. The small run count
and differences between local and release toolchains limit attribution.

## Reproduce the INT4 conversion and fixed passage screen

Use Python 3.12 with `onnx==1.24.0`, `numpy==2.5.5`, `onnxruntime==1.22.0`
and `tokenizers==0.22.2`. Only conversion needs the [packaging dependencies](../scripts/quantization-requirements.txt).
The direct screen also uses ONNX Runtime and tokenizers.
Start with the unpacked v0.3.2 release and run from the repository root.

```sh
set -- target/size-v0.3.2/native/den-assets-*
assets=$1
python3 scripts/bekko_quantize.py "$assets/model.onnx" target/bekko-32.onnx --block 32
python3 -B tests/embedding_screen.py bekko target/bekko-32.onnx "$assets/tokenizer.json"
```

The converter checks the original digest and requires a new output file.
The block-32 SHA-256 is
`732ea2a9df3ab53fb3b5b4b334f476ea198188c57c2cebb348c640edbb2af80e`.
For another encoder, pass its screen name, ONNX path and tokenizer path.
