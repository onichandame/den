# Offline release size benchmark

The baseline is the six published [v0.3.2 archives](https://github.com/onichandame/den/releases/tag/v0.3.2)
at commit `b679f1f3996a55479fed086389fec7661498528c`. Each archive's
length and SHA-256 matched GitHub's release metadata. The
[fixture](../tests/fixtures/release_size_v0.3.2.json) records bytes and digests.
Keep this reference fixed for future experiments.

Compare **download bytes per target** first, then unpacked file bytes.
A negative delta saves space. For a single cross-platform number, use the
largest complete download. Here that is 131,618,833 bytes on Intel macOS.
No size threshold is enforced. All sizes below use decimal MB.

| Target | Download | Unpacked | Model in archive | Tokenizer | Runtime | CLI |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Linux ARM64 | 127.94 | 209.97 | 106.05 | 5.47 | 6.69 | 9.70 |
| Linux x86_64 | 128.85 | 213.93 | 106.04 | 5.47 | 7.64 | 9.67 |
| macOS ARM64 | 130.14 | 223.48 | 106.27 | 5.46 | 9.34 | 9.04 |
| macOS x86_64 | 131.62 | 227.79 | 106.27 | 5.46 | 10.59 | 9.27 |
| Windows ARM64 | 124.79 | 199.77 | 105.76 | 5.52 | 4.75 | 8.70 |
| Windows x86_64 | 125.25 | 200.99 | 105.76 | 5.52 | 4.85 | 9.07 |

The four component columns are compressed. Totals include notices and
container overhead. Unpacked size sums regular file lengths and excludes
filesystem allocation, user caches, indexes and temporary installation space.
ZIP entries report compressed lengths directly. For tar.gz the script
replays the gzip stream, recording compressed input consumed at the start
and end of each file's data. Attribution is approximate near boundaries
because DEFLATE shares history and buffers bits. Archive totals are exact.

## Single-file builds

A release with only a root-level `den` or `den.exe` reports all weight,
tokenizer, and inference bytes under `cli`. Compare archive totals to the
historical baseline. An installation and offline search test establish that
the executable actually contains a usable encoder. The size tool never
executes an archive.

## Run a comparison

Use Python 3.11+ from the repository root. The script reads local archives
without extracting or executing them. No third-party packages are needed.
Pass one candidate per target using the release filename convention.

```sh
python3 -B tests/test_release_size.py
python3 tests/release_size.py target/den-candidate-linux-aarch64.tar.gz
python3 tests/release_size.py --json target/den-candidate-linux-aarch64.tar.gz
```

To reproduce the full baseline, put all six original assets in
`target/size-v0.3.2/` and run the following command. Use `--verify` only
for published originals. A local rebuild can have a different digest.

```sh
python3 tests/release_size.py --verify target/size-v0.3.2/*.tar.gz target/size-v0.3.2/*.zip
```

For local experiments, build a control and a candidate on the same runner
with the same Rust toolchain, target, features and archiver. Use the
[release staging process](MODEL_STORAGE.md#offline-releases) and native
[tar](../.github/workflows/release.yml) or [ZIP](../.github/workflows/windows.yml)
recipe. Change one factor per comparison. Record both deltas against the
published target and compare the two local builds to isolate the change.
The script checks the five component categories. A new bundle layout may
need new classification rules. Always run the native installer and offline
search tests as well.

## Where the bytes go

The pinned Bekko model (`c721113d59a1d91b447450324f51c4b3332c924a`)
accounts for 80.7–84.8% of the download. Its 130,099,079 bytes include
98,304,000 bytes for one **INT8** token embedding table (256,000 × 384),
31,708,672 bytes of FLOAT initializers and 86,407 remaining bytes.
On Linux ARM64 the table alone accounts for about 91.27 MB compressed,
or 71.3% of the full download. Only about 14.78 MB of compressed model
data lies outside this table. Quantizing the FLOAT tensors alone cannot
bring the current package under 100 MB with everything else held fixed.

Reproduce the table measurement with optional Python package `onnx==1.24.0`.
The size benchmark itself has no ONNX dependency.

```sh
PYTHONPATH=tests python3 -B - <<'PY'
from pathlib import Path
import tarfile
import onnx
from release_size import gzip_spans

path = Path("target/size-v0.3.2/den-v0.3.2-linux-aarch64.tar.gz")
with tarfile.open(path, "r:gz") as archive:
    model = next(m for m in archive if m.name.endswith("/model.onnx"))
    data = archive.extractfile(model).read()
tensors = onnx.load_model_from_string(data).graph.initializer
table = max(tensors, key=lambda t: len(t.raw_data))
print(table.name, onnx.TensorProto.DataType.Name(table.data_type), list(table.dims))
print("FLOAT bytes", sum(len(t.raw_data) for t in tensors if t.data_type == onnx.TensorProto.FLOAT))
start = model.offset_data + data.index(table.raw_data)
print(list(gzip_spans(path, [(table.name, start, len(table.raw_data))])))
PY
```

## Check for tradeoffs

On an eight-core Apple M1 Mac mini running ARM64 Linux, the published
Linux ARM64 binary ran with networking disabled and an empty user store.
Five fresh workers indexed 370 synthetic Markdown files using automatic
thread selection. Medians from [the throughput test](DAEMON.md#throughput-benchmark)
were 1,129 ms from process launch to a successful status probe, 767 ms
for the first search with a ready worker, 11.75 ms unchanged, 40.40 ms
after one edit and 500.09 MiB peak worker RSS. Readiness polling adds
up to one 50 ms polling interval plus probe overhead. OS disk caches were
not flushed. These timings are machine-specific observations.

```sh
python3 tests/index_throughput.py /path/to/unpacked/den --threads auto --runs 5
```

Compare timings and RSS on the same machine. The synthetic workload
measures speed only. If an experiment changes model weights, tokenizer
or inference behavior, also run the [retrieval quality benchmark](RETRIEVAL_QUALITY.md)
on the candidate package and inspect per-query changes.

See the [embedding candidate survey](EMBEDDING_CANDIDATES.md) for measured
repack sizes and retrieval scores of smaller offline alternatives.
